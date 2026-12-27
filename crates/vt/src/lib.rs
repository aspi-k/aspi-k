// SPDX-License-Identifier: AGPL-3.0-or-later

//! Headless terminal emulation core.
//!
//! This crate is deliberately **UI-free**: it must never depend on GPUI, and it must
//! stay usable without a display. The contract is narrow:
//!
//! ```text
//! bytes from the pty  ->  parser  ->  Terminal  ->  lines / cells / cursor
//! ```
//!
//! Keeping this headless is what makes the hardest part of the project testable:
//! snapshot tests feed real captured byte streams in and diff the grid, `cargo fuzz`
//! can exercise the parser, and benchmarks run in CI without a GPU.
//! See `ARCHITECTURE.md` §3 (rules R1, R2), §5.2 and §6 (invariant I4).
//!
//! # Engine
//!
//! The grid and VT state machine come from [`alacritty_terminal`] — the same library
//! Zed, Alacritty and several other terminals rely on. We do not reimplement VT
//! parsing; we own the *policy*: scrollback size, resize semantics, what a "line"
//! is for rendering, and the damage tracking that drives repaints.
//!
//! # Status
//!
//! Milestone M1, first slice: feeding bytes and reading the visible grid back as
//! text. Styled cells, damage tracking, and selection arrive next.

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Osc52, Term, TermDamage};
use alacritty_terminal::vte::ansi::CursorShape as AnsiCursorShape;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor, Rgb as AnsiRgb};

/// Default scrollback, in lines. 10k is the usual "you will never miss it, and it
/// costs `10k * cols * sizeof(Cell)`" tradeoff — roughly 16 MB at 200 columns.
pub const DEFAULT_SCROLLBACK: usize = 10_000;

/// Maximum decoded OSC 52 clipboard payload, in bytes.
pub const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;

/// Maximum raw OSC payload we will buffer (base64 expands 1 MiB to ~1.4 MiB).
const MAX_NOTIFICATION_EVENTS: usize = 64;
const MAX_OSC_BYTES: usize = 1_500_000;

/// Maximum queued clipboard events per terminal between app polls.
const MAX_CLIPBOARD_EVENTS: usize = 64;

/// Maximum retained OSC 133 command records.
const MAX_COMMAND_BLOCKS: usize = 1024;

/// Maximum in-progress OSC 99 notification fragments (ids) retained.
const MAX_NOTIFICATION_PARTS: usize = 16;
/// Maximum title characters kept per notification.
const MAX_NOTIFICATION_TITLE_CHARS: usize = 256;
/// Maximum body characters kept per notification.
const MAX_NOTIFICATION_BODY_CHARS: usize = 4096;
/// Maximum OSC 8 URI bytes retained; longer links are ignored.
const MAX_LINK_URI_BYTES: usize = 2048;
/// Maximum OSC 7 cwd bytes retained; longer paths are ignored.
const MAX_CWD_BYTES: usize = 4096;
/// Maximum characters retained for an OSC 133 command record.
const MAX_COMMAND_CHARS: usize = 4096;

/// Receives the emulator's out-of-band events.
///
/// `VoidListener` dropped all of them, which meant:
/// - the window title (OSC 0/2) never reached us, and
/// - `PtyWrite` replies were lost, so a program asking the terminal a question
///   (`CSI 6 n` for the cursor position, `CSI c` for device attributes) waited
///   forever for an answer that was never sent.
type ColorFormatter = Arc<dyn Fn(AnsiRgb) -> String + Send + Sync + 'static>;
type SizeFormatter = Arc<dyn Fn(WindowSize) -> String + Send + Sync + 'static>;

#[derive(Clone, Default)]
struct Listener {
    title: Arc<Mutex<Option<String>>>,
    replies: Arc<Mutex<Vec<String>>>,
    bells: Arc<Mutex<u32>>,
    color_requests: Arc<Mutex<Vec<(usize, ColorFormatter)>>>,
    size_requests: Arc<Mutex<Vec<SizeFormatter>>>,
    /// Count of pending XTWINOPS CSI 16 t cell-size requests.
    cell_size_requests: Arc<Mutex<u32>>,
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listener").finish_non_exhaustive()
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::Title(title) => {
                if let Ok(mut guard) = self.title.lock() {
                    *guard = Some(title);
                }
            }
            Event::ResetTitle => {
                if let Ok(mut guard) = self.title.lock() {
                    *guard = None;
                }
            }
            // The emulator wants bytes sent back to the child.
            Event::PtyWrite(text) => {
                if let Ok(mut guard) = self.replies.lock() {
                    guard.push(text);
                }
            }
            Event::Bell => {
                if let Ok(mut guard) = self.bells.lock() {
                    *guard = guard.saturating_add(1);
                }
            }
            Event::ColorRequest(index, formatter) => {
                if let Ok(mut guard) = self.color_requests.lock() {
                    guard.push((index, formatter));
                    if guard.len() > 64 {
                        guard.remove(0);
                    }
                }
            }
            Event::TextAreaSizeRequest(formatter) => {
                if let Ok(mut guard) = self.size_requests.lock() {
                    guard.push(formatter);
                    if guard.len() > 16 {
                        guard.remove(0);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Grid dimensions, as the emulator sees them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

// ---------------------------------------------------------------------------
// Styled output
// ---------------------------------------------------------------------------

/// A concrete 8-bit-per-channel colour.
///
/// We define our own instead of re-exporting the emulator's, so that changing or
/// dropping `alacritty_terminal` later does not ripple into the renderer
/// (rule R1: `vt` owns the boundary).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Pack as `0x00RRGGBB`, which is what the renderer wants.
    #[must_use]
    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }
}

/// The terminal's colour scheme: 16 ANSI slots plus the four specials.
///
/// This is what a theme file becomes. OSC 4/10/11/12 overrides coming from the
/// application are applied on top, per cell, in [`Terminal::for_each_cell`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// ANSI 0-15: normal black..white, then bright black..white.
    pub ansi: [Rgb; 16],
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    /// Background of a selection, painted behind the cell.
    pub selection: Rgb,
}

impl Palette {
    /// "One Dark"-ish. The default until M3 brings real themes.
    #[must_use]
    pub const fn one_dark() -> Self {
        Self {
            ansi: [
                Rgb::new(0x3f, 0x44, 0x51),
                Rgb::new(0xe0, 0x6c, 0x75),
                Rgb::new(0x98, 0xc3, 0x79),
                Rgb::new(0xe5, 0xc0, 0x7b),
                Rgb::new(0x61, 0xaf, 0xef),
                Rgb::new(0xc6, 0x78, 0xdd),
                Rgb::new(0x56, 0xb6, 0xc2),
                Rgb::new(0xab, 0xb2, 0xbf),
                Rgb::new(0x4f, 0x56, 0x66),
                Rgb::new(0xe0, 0x6c, 0x75),
                Rgb::new(0x98, 0xc3, 0x79),
                Rgb::new(0xe5, 0xc0, 0x7b),
                Rgb::new(0x61, 0xaf, 0xef),
                Rgb::new(0xc6, 0x78, 0xdd),
                Rgb::new(0x56, 0xb6, 0xc2),
                Rgb::new(0xff, 0xff, 0xff),
            ],
            foreground: Rgb::new(0xab, 0xb2, 0xbf),
            background: Rgb::new(0x28, 0x2c, 0x34),
            cursor: Rgb::new(0x52, 0x8b, 0xff),
            selection: Rgb::new(0x3e, 0x44, 0x51),
        }
    }
}

/// Resolved appearance of one cell.
///
/// `fg`/`bg` are already concrete: inverse has been applied, named colours
/// resolved through the palette, and 256-colour indices expanded. The renderer
/// needs no further decisions (except `dim`, which scales the foreground).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub dim: bool,
    /// Application asked for the glyph to be invisible (`SGR 8`).
    pub hidden: bool,
}

impl Style {
    /// The style of an untouched cell.
    #[must_use]
    pub const fn plain(palette: &Palette) -> Self {
        Self {
            fg: palette.foreground,
            bg: palette.background,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            dim: false,
            hidden: false,
        }
    }
}

/// One cell of the visible screen, already resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledCell {
    /// Base character of the cell.
    pub ch: char,
    /// Combining/zero-width characters attached to the base cell (e.g. U+0301,
    /// variation selectors). Written after `ch` when shaping/exporting.
    pub zero_width: Option<Arc<str>>,
    pub style: Style,
}

/// One occurrence of a search query in the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    /// Grid line: negative in scrollback, `0..rows` on screen.
    pub line: i32,
    pub col: usize,
    /// Length in cells.
    pub len: usize,
}

/// Cursor shape requested by the application (DECSCUSR).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Bar,
    HollowBlock,
    Hidden,
}

/// What the application has asked to be told about the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseReporting {
    /// Not requested: the mouse belongs to the terminal (selection, scrolling).
    #[default]
    Off,
    /// Report presses only.
    Click,
    /// Report presses and drags.
    Drag,
    /// Report every motion.
    Motion,
}

/// Mouse coordinate encoding requested by the application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseEncoding {
    /// Legacy X10 `ESC [ M Cb Cx Cy` (byte-limited coordinates).
    #[default]
    Default,
    /// DECSET 1005: UTF-8 encoded coordinates.
    Utf8,
    /// DECSET 1006: SGR `ESC [ < Cb ; Cx ; Cy M/m`.
    Sgr,
    /// DECSET 1015: urxvt `ESC [ Cb ; Cx ; Cy M`.
    Urxvt,
    /// DECSET 1016: SGR with pixel coordinates.
    SgrPixels,
}

/// A desktop notification requested by a program (OSC 99 / OSC 777 / OSC 9).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Notification {
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct NotificationBuilder {
    title: String,
    body: String,
}

/// Where the cursor sits, in cells from the top-left of the visible screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub shape: CursorShape,
    /// False when the application hid the cursor (DECTCEM) or asked for `Hidden`.
    pub visible: bool,
}

/// A scaled text block from OSC 66, resolved to viewport coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct SizedText {
    /// Viewport row/column of the block origin.
    pub row: usize,
    pub col: usize,
    /// Width in cells and height in rows (`s * w` by `s` conceptually).
    pub cols: usize,
    pub rows: usize,
    pub text: String,
    /// Effective scale (`s`, or `s * n / d` for fractional sizing).
    pub scale: f32,
    /// Vertical alignment 0=top, 1=bottom, 2=center.
    pub v_align: u8,
    /// Horizontal alignment 0=left, 1=right, 2=center.
    pub h_align: u8,
    pub style: Style,
}

/// A hyperlink resolved onto visible viewport cells: `row` (0 = top) and the
/// column range `start..end` (end exclusive).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSpan {
    pub row: usize,
    pub start: usize,
    pub end: usize,
}

/// A full copy of the visible screen. Convenient for tests; the renderer uses
/// [`Terminal::for_each_cell`] instead, to avoid allocating per frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub cols: usize,
    pub rows: usize,
    /// Selected range in viewport coordinates, `(start, end)` inclusive.
    pub selection: Option<((usize, usize), (usize, usize))>,
    /// Row-major, `rows * cols` cells.
    pub cells: Vec<StyledCell>,
    /// OSC 8 hyperlink spans visible in the viewport.
    pub links: Vec<LinkSpan>,
    /// OSC 66 scaled text blocks visible in the viewport.
    pub sized_text: Vec<SizedText>,
    /// Lines of scrollback above the viewport (0 = at the bottom).
    pub display_offset: usize,
    /// Total lines of scrollback available.
    pub history_size: usize,
    pub cursor: Option<Cursor>,
}

impl Snapshot {
    /// The cell at `(row, col)`, if in bounds.
    #[must_use]
    pub fn cell(&self, row: usize, col: usize) -> Option<&StyledCell> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        self.cells.get(row * self.cols + col)
    }

    /// Row `row` as a string, trailing blanks trimmed. For snapshot tests.
    #[must_use]
    pub fn row_text(&self, row: usize) -> String {
        let mut s = String::with_capacity(self.cols);
        for col in 0..self.cols {
            if let Some(cell) = self.cell(row, col) {
                s.push(cell.ch);
                if let Some(zero_width) = &cell.zero_width {
                    s.push_str(zero_width);
                }
            } else {
                s.push(' ');
            }
        }
        let trimmed = s.trim_end_matches(' ').len();
        s.truncate(trimmed);
        s
    }
}

/// An OSC 8 hyperlink: a URI and the grid span (start inclusive, end exclusive)
/// it was open over.
///
/// Lines are **anchor** lines: the grid line at capture plus the scrollback
/// history size then. Grid lines shift as history grows; anchors do not. Resolve
/// to visible cells with [`Terminal::hyperlink_at`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hyperlink {
    pub uri: String,
    pub start: (i32, usize),
    pub end: (i32, usize),
}

#[derive(Debug, Clone)]
struct SizedBlock {
    /// Anchored grid line (grid line + history at capture).
    anchor_line: i32,
    col: usize,
    cols: usize,
    rows: usize,
    text: String,
    scale: f32,
    v_align: u8,
    h_align: u8,
}

/// One damaged viewport row, with the inclusive column range that changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRow {
    /// Viewport row (0 = top of the visible screen).
    pub row: usize,
    /// Leftmost changed column (inclusive).
    pub left: usize,
    /// Rightmost changed column (inclusive).
    pub right: usize,
}

/// Changes collected from the emulator since the last [`Terminal::take_damage`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Damage {
    /// Everything changed (resize, scroll, alternate screen, full repaint...).
    pub full: bool,
    /// Damaged viewport rows when `full` is false.
    pub rows: Vec<DirtyRow>,
}

impl Damage {
    /// True when nothing changed and no rows need repainting.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.full && self.rows.is_empty()
    }

    /// True when `row` was touched by this damage.
    #[must_use]
    pub fn touches_row(&self, row: usize) -> bool {
        self.full || self.rows.iter().any(|dirty| dirty.row == row)
    }
}

/// A terminal: a grid, a parser, and the modes an application has switched on.
///
/// Feed it bytes with [`Terminal::feed`]; read the visible screen with
/// [`Terminal::lines`]. All methods are `&mut self` or `&self` on plain fields — no
/// interior mutability, no threads (rule R2).
pub struct Terminal {
    term: Term<Listener>,
    /// Shared with the listener, so replies can be drained without an event loop.
    listener: Listener,
    processor: Processor,
    cols: usize,
    rows: usize,
    osc_state: OscState,
    osc_buf: Vec<u8>,
    dec_state: DecState,
    dec_buf: Vec<u8>,
    dcs_state: DcsState,
    dcs_buf: Vec<u8>,
    urxvt_mouse: bool,
    sgr_pixels: bool,
    synchronized_output: bool,
    pointer_shape: Option<String>,
    /// OSC 66 scaled text blocks (anchored grid lines).
    sized_blocks: Vec<SizedBlock>,
    /// DECSET 2027 grapheme clustering mode.
    grapheme_clustering: bool,
    /// Buffered incomplete UTF-8 bytes for grapheme-aware text feeding.
    grapheme_bytes: Vec<u8>,
    /// Trailing grapheme held across chunks (ZWJ / odd regional indicator).
    grapheme_hold: String,
    /// Minimum WCAG contrast ratio between cell foreground/background (1.0 = off).
    min_contrast: f32,
    /// DECSTBM top/bottom scroll margins (zero-based, inclusive), tracked for
    /// cursor-movement clamping (vte/alacritty only clamps under origin mode).
    margin_top: i32,
    margin_bottom: i32,
    /// Cursor at the start of the current CSI sequence, for margin-aware moves.
    csi_start: Option<(i32, usize)>,
    palette: Palette,
    notifications: Vec<Notification>,
    notification_parts: std::collections::BTreeMap<i64, NotificationBuilder>,
    open_link: Option<(String, (i32, usize))>,
    links: Vec<Hyperlink>,
    prompts: Vec<i32>,
    last_exit: Option<i32>,
    cwd: Option<String>,
    progress: Option<Progress>,
    /// iTerm2 OSC 1337 user variables (`SetUserVar`).
    user_vars: std::collections::BTreeMap<String, String>,
    /// iTerm2 OSC 1337 badge format (`SetBadgeFormat`).
    badge: Option<String>,
    /// Pending OSC 1337 `RequestAttention` request.
    attention_requested: bool,
    clipboard_stores: Vec<String>,
    clipboard_loads: Vec<u8>,
    commands: Vec<CommandBlock>,
    command_start: Option<(i32, usize)>,
}

/// OSC 9;4 terminal progress: `state` 1 = normal, 2 = error, 3 = indeterminate,
/// 4 = paused; `value` is 0..=100 when the program sent one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub state: u8,
    pub value: Option<u8>,
}

/// One shell command delimited by OSC 133 semantic prompt marks.
///
/// Lines are **anchored** grid lines (`grid line + history_size` at capture);
/// subtract the current [`Terminal::history_size`] to get a live grid line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBlock {
    /// Text between OSC 133;B (prompt end / command start) and OSC 133;C
    /// (command executed), trimmed. Empty when the shell emitted no B mark.
    pub command: String,
    /// Anchored line of the nearest preceding OSC 133;A prompt mark, if any.
    pub prompt_line: Option<i32>,
    /// Anchored line at OSC 133;C (start of command output).
    pub output_start: i32,
    /// Column at OSC 133;C.
    pub output_start_col: usize,
    /// Anchored line at OSC 133;D (command finished), once seen.
    pub output_end: Option<i32>,
    /// Column at OSC 133;D, once seen.
    pub output_end_col: Option<usize>,
    /// Exit status from OSC 133;D, if the shell reported one.
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OscState {
    Ground,
    Esc,
    Osc,
    OscEsc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecState {
    Ground,
    Esc,
    EscHash,
    Csi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DcsState {
    Ground,
    Esc,
    Body,
    EscEnd,
}

impl std::fmt::Debug for Terminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terminal")
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("cursor", &self.cursor())
            .finish_non_exhaustive()
    }
}

impl Terminal {
    /// Create an empty terminal of `cols` × `rows` cells.
    ///
    /// Sizes are clamped to at least 1×1: a pty can legitimately report 0×0 while a
    /// window is minimised, and a zero-sized grid panics inside the emulator.
    #[must_use]
    pub fn new(cols: u16, rows: u16, scrollback: usize) -> Self {
        let cols = usize::from(cols.max(1));
        let rows = usize::from(rows.max(1));
        let config = Config {
            scrolling_history: scrollback,
            kitty_keyboard: true,
            // We handle OSC 52 in our own OSC tap so payloads are not limited to
            // vte's 1 KiB raw OSC buffer; the app gates clipboard reads.
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        let size = Size { cols, rows };
        let listener = Listener::default();
        let term = Term::new(config, &size, listener.clone());

        Self {
            term,
            listener,
            processor: Processor::new(),
            cols,
            rows,
            osc_state: OscState::Ground,
            osc_buf: Vec::new(),
            dec_state: DecState::Ground,
            dec_buf: Vec::new(),
            dcs_state: DcsState::Ground,
            dcs_buf: Vec::new(),
            urxvt_mouse: false,
            sgr_pixels: false,
            synchronized_output: false,
            pointer_shape: None,
            sized_blocks: Vec::new(),
            grapheme_clustering: false,
            grapheme_bytes: Vec::new(),
            grapheme_hold: String::new(),
            min_contrast: 1.0,
            margin_top: 0,
            margin_bottom: rows.saturating_sub(1) as i32,
            csi_start: None,
            palette: Palette::one_dark(),
            notifications: Vec::new(),
            notification_parts: std::collections::BTreeMap::new(),
            open_link: None,
            links: Vec::new(),
            prompts: Vec::new(),
            last_exit: None,
            cwd: None,
            progress: None,
            user_vars: std::collections::BTreeMap::new(),
            badge: None,
            attention_requested: false,
            clipboard_stores: Vec::new(),
            clipboard_loads: Vec::new(),
            commands: Vec::new(),
            command_start: None,
        }
    }

    /// Grid width in cells.
    #[must_use]
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Grid height in cells.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Feed raw bytes from the pty through the VT parser.
    ///
    /// The whole slice is consumed in one call; callers should hand over whatever the
    /// pty produced rather than byte-at-a-time, because the parser handles partial
    /// escape sequences across calls correctly.
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i < bytes.len() {
            if self.osc_state == OscState::Ground
                && self.dec_state == DecState::Ground
                && self.dcs_state == DcsState::Ground
            {
                let start = i;
                while i < bytes.len() && bytes[i] != 0x1b {
                    i += 1;
                }
                if i > start {
                    if self.grapheme_clustering {
                        self.feed_grapheme_bytes(&bytes[start..i]);
                    } else {
                        self.processor.advance(&mut self.term, &bytes[start..i]);
                    }
                }
                if i < bytes.len() {
                    if self.grapheme_clustering {
                        self.flush_grapheme_state();
                    }
                    self.processor.advance(&mut self.term, &bytes[i..i + 1]);
                    self.osc_state = OscState::Esc;
                    self.dec_state = DecState::Esc;
                    self.dec_buf.clear();
                    self.dcs_state = DcsState::Esc;
                    self.dcs_buf.clear();
                    i += 1;
                }
            } else {
                let b = bytes[i];
                self.processor.advance(&mut self.term, &[b]);
                self.scan_osc_byte(b);
                if matches!(self.osc_state, OscState::Ground | OscState::Esc) {
                    self.scan_dec_byte(b);
                }
                if matches!(self.osc_state, OscState::Ground | OscState::Esc) {
                    self.scan_dcs_byte(b);
                }
                i += 1;
            }
        }
    }

    fn scan_osc_byte(&mut self, b: u8) {
        match self.osc_state {
            OscState::Ground => {}
            OscState::Esc => {
                if b == b']' {
                    self.osc_buf.clear();
                    self.osc_state = OscState::Osc;
                    self.dec_state = DecState::Ground;
                    self.dec_buf.clear();
                    self.dcs_state = DcsState::Ground;
                    self.dcs_buf.clear();
                } else if b != 0x1b {
                    self.osc_state = OscState::Ground;
                }
            }
            OscState::Osc => {
                if b == 0x07 {
                    self.finish_osc();
                } else if b == 0x1b {
                    self.osc_state = OscState::OscEsc;
                } else if self.osc_buf.len() < MAX_OSC_BYTES {
                    self.osc_buf.push(b);
                } else {
                    self.osc_buf.clear();
                    self.osc_state = OscState::Ground;
                }
            }
            OscState::OscEsc => {
                if b == b'\\' {
                    self.finish_osc();
                } else if b != 0x1b {
                    if self.osc_buf.len() + 2 < MAX_OSC_BYTES {
                        self.osc_buf.push(0x1b);
                        self.osc_buf.push(b);
                    }
                    self.osc_state = OscState::Osc;
                }
            }
        }
    }

    fn scan_dec_byte(&mut self, b: u8) {
        match self.dec_state {
            DecState::Ground => {}
            DecState::Esc => {
                if b == b'[' {
                    self.dec_state = DecState::Csi;
                    self.dec_buf.clear();
                    let point = self.term.grid().cursor.point;
                    self.csi_start = Some((point.line.0, point.column.0));
                } else if b == b'#' {
                    self.dec_state = DecState::EscHash;
                    self.csi_start = None;
                } else {
                    if b == b'c' {
                        self.urxvt_mouse = false;
                        self.sgr_pixels = false;
                        self.synchronized_output = false;
                        self.pointer_shape = None;
                        self.margin_top = 0;
                        self.margin_bottom = self.rows.saturating_sub(1) as i32;
                        self.grapheme_clustering = false;
                        self.grapheme_bytes.clear();
                        self.grapheme_hold.clear();
                    }
                    if b != 0x1b {
                        self.dec_state = DecState::Ground;
                    }
                }
            }
            DecState::EscHash => {
                if b == b'8' {
                    self.apply_decaln();
                    self.dec_state = DecState::Ground;
                } else if b == 0x1b {
                    self.dec_state = DecState::Esc;
                } else {
                    self.dec_state = DecState::Ground;
                }
            }
            DecState::Csi => match b {
                0x1b => {
                    self.dec_state = DecState::Esc;
                    self.dec_buf.clear();
                    self.csi_start = None;
                }
                // Parameter bytes (0x30..=0x3f) and intermediate bytes
                // (0x20..=0x2f), e.g. `!p` (DECSTR), `$p` (DECRQM), `*y`
                // (DECRQCRA).
                b @ (b'0'..=b'9' | b';' | b':' | b'<'..=b'?' | b' '..=b'/')
                    if self.dec_buf.len() < 128 =>
                {
                    self.dec_buf.push(b);
                }
                b'0'..=b'9' | b';' | b':' | b'<'..=b'?' | b' '..=b'/' => {
                    self.dec_state = DecState::Ground;
                    self.dec_buf.clear();
                    self.csi_start = None;
                }
                final_byte @ b'@'..=b'~' => {
                    let seq = std::mem::take(&mut self.dec_buf);
                    self.dec_state = DecState::Ground;
                    self.finish_csi(final_byte, &seq);
                }
                _ => {
                    self.dec_state = DecState::Ground;
                    self.dec_buf.clear();
                    self.csi_start = None;
                }
            },
        }
    }

    fn finish_csi(&mut self, final_byte: u8, seq: &[u8]) {
        let csi_start = self.csi_start.take();
        match final_byte {
            b'h' | b'l' => self.apply_dec_modes(seq, final_byte == b'h'),
            b'p' if seq == b"!" => self.soft_reset(),
            b'r' if seq
                .iter()
                .all(|byte| byte.is_ascii_digit() || *byte == b';') =>
            {
                self.apply_decstbm(seq);
            }
            b'A' | b'B' | b'E' | b'F' => {
                if let Some(start) = csi_start {
                    self.apply_margin_move(final_byte, seq, start);
                }
            }
            b't' => {
                if seq == b"16" {
                    if let Ok(mut count) = self.listener.cell_size_requests.lock() {
                        *count = count.saturating_add(1).min(8);
                    }
                } else if seq == b"20" || seq == b"21" {
                    let title = self
                        .listener
                        .title
                        .lock()
                        .ok()
                        .and_then(|guard| guard.clone())
                        .unwrap_or_else(|| "aspi-k".to_string());
                    let reply = if seq == b"21" {
                        format!("\x1b]l{title}\x1b\\")
                    } else {
                        format!("\x1b]L{title}\x1b\\")
                    };
                    if let Ok(mut replies) = self.listener.replies.lock() {
                        replies.push(reply);
                    }
                }
            }
            b'y' if seq.ends_with(b"*") => {
                self.handle_decrqcra(&seq[..seq.len() - 1]);
            }
            _ => {}
        }
    }

    /// Feed printable ground-state bytes through a UTF-8 decoder and grapheme
    /// segmenter, writing whole clusters into cells when mode 2027 is active.
    fn feed_grapheme_bytes(&mut self, bytes: &[u8]) {
        let mut buffer = std::mem::take(&mut self.grapheme_bytes);
        buffer.extend_from_slice(bytes);
        let mut text = String::new();
        let mut index = 0;
        while index < buffer.len() {
            let byte = buffer[index];
            if byte < 0x20 || byte == 0x7f {
                if !text.is_empty() {
                    self.emit_graphemes(&text);
                    text.clear();
                }
                self.flush_grapheme_state();
                self.processor.advance(&mut self.term, &[byte]);
                index += 1;
                continue;
            }
            if byte < 0x80 {
                text.push(char::from(byte));
                index += 1;
                continue;
            }
            match std::str::from_utf8(&buffer[index..]) {
                Ok(rest) => {
                    text.push_str(rest);
                    index = buffer.len();
                }
                Err(err) => {
                    let valid = err.valid_up_to();
                    if valid > 0 {
                        if let Ok(rest) = std::str::from_utf8(&buffer[index..index + valid]) {
                            text.push_str(rest);
                        }
                        index += valid;
                    }
                    if let Some(invalid) = err.error_len() {
                        text.push('\u{FFFD}');
                        index += invalid;
                    } else {
                        self.grapheme_bytes = buffer[index..].to_vec();
                        break;
                    }
                }
            }
        }
        if !text.is_empty() {
            self.emit_graphemes(&text);
        }
    }

    fn emit_graphemes(&mut self, text: &str) {
        use unicode_segmentation::UnicodeSegmentation;
        let mut graphemes = text.graphemes(true).peekable();
        while let Some(grapheme) = graphemes.next() {
            let mut cluster = std::mem::take(&mut self.grapheme_hold);
            cluster.push_str(grapheme);
            let should_hold = graphemes.peek().is_none() && grapheme_should_hold(&cluster);
            if should_hold {
                self.grapheme_hold = cluster;
            } else {
                self.write_grapheme_cluster(&cluster);
            }
        }
    }

    /// Flush any held grapheme / incomplete UTF-8 before a control byte or ESC.
    fn flush_grapheme_state(&mut self) {
        if !self.grapheme_hold.is_empty() {
            let cluster = std::mem::take(&mut self.grapheme_hold);
            self.write_grapheme_cluster(&cluster);
        }
        if !self.grapheme_bytes.is_empty() {
            let bytes = std::mem::take(&mut self.grapheme_bytes);
            let text = String::from_utf8_lossy(&bytes).into_owned();
            if !text.is_empty() {
                self.emit_graphemes(&text);
            }
            if !self.grapheme_hold.is_empty() {
                let cluster = std::mem::take(&mut self.grapheme_hold);
                self.write_grapheme_cluster(&cluster);
            }
        }
    }

    fn write_grapheme_cluster(&mut self, cluster: &str) {
        use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
        let Some(base) = cluster.chars().next() else {
            return;
        };
        let mut width = UnicodeWidthStr::width(cluster).min(2);
        let mut chars = cluster.chars();
        chars.next();
        let rest: Vec<char> = chars.collect();
        let base_width = UnicodeWidthChar::width(base).unwrap_or(1).min(2);
        if width == 0 || base_width == 0 {
            self.attach_zerowidth_cluster(cluster);
            return;
        }
        if width == 0 {
            width = 1;
        }
        let start_wrap = self.term.grid().cursor.input_needs_wrap;
        let start = self.term.grid().cursor.point;
        let start_col = start.column.0;
        let mut target_line = start.line;
        let mut target_col = start_col;
        if start_wrap && self.term.mode().contains(TermMode::LINE_WRAP) {
            target_line = Line((start.line.0 + 1).min(self.rows as i32 - 1));
            target_col = 0;
        }
        let mut utf8 = [0_u8; 4];
        self.processor
            .advance(&mut self.term, base.encode_utf8(&mut utf8).as_bytes());
        let line = target_line;
        let col = target_col.min(self.cols.saturating_sub(1));
        {
            let grid = self.term.grid_mut();
            let cell = &mut grid[line][Column(col)];
            for ch in &rest {
                cell.push_zerowidth(*ch);
            }
        }
        let actual_base_width = base_width.min(2);
        if width > actual_base_width && width == 2 && actual_base_width == 1 {
            let grid = self.term.grid_mut();
            let base_cell = grid[line][Column(col)].clone();
            base_cell_check_wide(&mut grid[line][Column(col)]);
            if col + 1 < self.cols {
                let mut spacer = base_cell;
                spacer.c = ' ';
                spacer.flags.remove(Flags::WIDE_CHAR);
                spacer.flags.insert(Flags::WIDE_CHAR_SPACER);
                spacer.extra = None;
                grid[line][Column(col + 1)] = spacer;
            }
            let cursor = &mut grid.cursor;
            if cursor.point.line == line
                && cursor.point.column.0 >= col
                && let Some(next) = col.checked_add(2)
                && next < self.cols
            {
                cursor.point.column = Column(next);
                cursor.input_needs_wrap = false;
            }
        }
        let _ = width;
    }

    fn attach_zerowidth_cluster(&mut self, cluster: &str) {
        let point = self.term.grid().cursor.point;
        let input_needs_wrap = self.term.grid().cursor.input_needs_wrap;
        let mut column = point.column.0;
        if !input_needs_wrap {
            column = column.saturating_sub(1);
        }
        let line = point.line;
        let grid = self.term.grid_mut();
        if grid[line][Column(column)]
            .flags
            .contains(Flags::WIDE_CHAR_SPACER)
        {
            column = column.saturating_sub(1);
        }
        let cell = &mut grid[line][Column(column.min(self.cols.saturating_sub(1)))];
        for ch in cluster.chars() {
            cell.push_zerowidth(ch);
        }
    }

    /// OSC 66 text sizing: parse metadata, reserve cells in the grid, hide the
    /// base-size text, and record a scaled overlay block for the renderer.
    fn apply_text_sizing(&mut self, meta: &str, raw_text: &str) {
        let mut scale_s = 1_u8;
        let mut width_w = 0_u8;
        let mut numerator = 0_u8;
        let mut denominator = 0_u8;
        let mut v_align = 0_u8;
        let mut h_align = 0_u8;
        let mut invalid = false;
        for part in meta.split(':') {
            let Some((key, value)) = part.split_once('=') else {
                invalid = true;
                break;
            };
            let parsed = value.trim().parse::<u8>().ok();
            match key.trim() {
                "s" => match parsed.filter(|v| (1..=7).contains(v)) {
                    Some(v) => scale_s = v,
                    None => invalid = true,
                },
                "w" => match parsed.filter(|v| *v <= 7) {
                    Some(v) => width_w = v,
                    None => invalid = true,
                },
                "n" => match parsed.filter(|v| *v <= 15) {
                    Some(v) => numerator = v,
                    None => invalid = true,
                },
                "d" => match parsed.filter(|v| *v <= 15) {
                    Some(v) => denominator = v,
                    None => invalid = true,
                },
                "v" => match parsed.filter(|v| *v <= 2) {
                    Some(v) => v_align = v,
                    None => invalid = true,
                },
                "h" => match parsed.filter(|v| *v <= 2) {
                    Some(v) => h_align = v,
                    None => invalid = true,
                },
                _ => {}
            }
        }
        if invalid || (denominator > 0 && numerator >= denominator) {
            return;
        }
        let text: String = raw_text.chars().filter(|ch| !ch.is_control()).collect();
        if text.is_empty() || text.len() > 4096 {
            return;
        }
        let fraction = if denominator > 0 && numerator > 0 && numerator < denominator {
            f32::from(numerator) / f32::from(denominator)
        } else {
            1.0
        };
        let scale = f32::from(scale_s) * fraction;
        let base_cols = unicode_width::UnicodeWidthStr::width(text.as_str()).max(1);
        let total_cols = if width_w > 0 {
            usize::from(scale_s) * usize::from(width_w)
        } else {
            base_cols * usize::from(scale_s)
        };
        if total_cols == 0 {
            return;
        }
        let rows = usize::from(scale_s);
        let start = self.term.grid().cursor.point;
        let history = self.term.history_size() as i32;
        let anchor_line = start.line.0 + history;
        let start_col = start.column.0.min(self.cols.saturating_sub(1));
        let available = self.cols.saturating_sub(start_col);
        let reserve = total_cols.min(available.max(1));
        let write_base = base_cols <= reserve && base_cols <= total_cols;
        let payload = if write_base {
            format!("{text}{}", " ".repeat(total_cols.saturating_sub(base_cols)))
        } else {
            " ".repeat(reserve)
        };
        self.processor.advance(&mut self.term, payload.as_bytes());
        if write_base {
            let grid = self.term.grid_mut();
            let line = &mut grid[Line(start.line.0)];
            for offset in 0..base_cols.min(self.cols.saturating_sub(start_col)) {
                let column = Column((start_col + offset).min(self.cols - 1));
                line[column].flags.insert(Flags::HIDDEN);
            }
        }
        self.sized_blocks.push(SizedBlock {
            anchor_line,
            col: start_col,
            cols: reserve,
            rows,
            text,
            scale,
            v_align,
            h_align,
        });
        if self.sized_blocks.len() > 256 {
            self.sized_blocks.remove(0);
        }
    }

    /// Resolve OSC 66 scaled blocks into viewport coordinates.
    fn visible_sized_text(&self, palette: &Palette) -> Vec<SizedText> {
        if self.sized_blocks.is_empty() {
            return Vec::new();
        }
        let history = self.term.history_size() as i32;
        let offset = self.term.grid().display_offset() as i32;
        let rows = self.rows as i32;
        let mut out = Vec::new();
        for block in &self.sized_blocks {
            let row = block.anchor_line - history + offset;
            if row < 0 || row >= rows || block.col >= self.cols {
                continue;
            }
            let grid_line = Line(row - offset);
            let cell = &self.term.grid()[grid_line][Column(block.col)];
            let style = self.styled(cell, palette).style;
            out.push(SizedText {
                row: row as usize,
                col: block.col,
                cols: block.cols.min(self.cols - block.col),
                rows: block.rows,
                text: block.text.clone(),
                scale: block.scale,
                v_align: block.v_align,
                h_align: block.h_align,
                style,
            });
        }
        out
    }

    /// DECALN (`ESC # 8`): vte already fills the screen with `E`; xterm also
    /// moves the cursor home and clears scroll margins/origin mode.
    fn apply_decaln(&mut self) {
        self.processor.advance(&mut self.term, b"\x1b[?6l\x1b[r");
        self.margin_top = 0;
        self.margin_bottom = self.rows.saturating_sub(1) as i32;
        let grid = self.term.grid_mut();
        grid.cursor.point.line = Line(0);
        grid.cursor.point.column = Column(0);
        grid.cursor.input_needs_wrap = false;
    }

    /// Track DECSTBM (`CSI Pt ; Pb r`) margins for cursor movement clamping.
    fn apply_decstbm(&mut self, seq: &[u8]) {
        let text = std::str::from_utf8(seq).unwrap_or("");
        let mut parts = text.split(';');
        let parse = |part: Option<&str>| -> Option<usize> {
            part.and_then(|value| value.trim().parse::<usize>().ok())
                .filter(|value| *value > 0)
        };
        let top = parse(parts.next()).unwrap_or(1).clamp(1, self.rows.max(1));
        let bottom = parse(parts.next())
            .unwrap_or(self.rows)
            .clamp(1, self.rows.max(1));
        if top >= bottom {
            return;
        }
        self.margin_top = (top - 1) as i32;
        self.margin_bottom = (bottom - 1) as i32;
    }

    /// Re-apply CUU/CUD/CNL/CPL after the emulator's handler moved the cursor,
    /// clamping inside the DECSTBM margins when the cursor started inside them
    /// and to the screen edges otherwise.
    fn apply_margin_move(&mut self, final_byte: u8, seq: &[u8], start: (i32, usize)) {
        let text = std::str::from_utf8(seq).unwrap_or("");
        let amount = text
            .split(';')
            .next()
            .and_then(|value| value.trim().parse::<i32>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(1);
        let last_row = self.rows.saturating_sub(1) as i32;
        let (start_line, start_col) = (start.0.clamp(0, last_row), start.1);
        let top = self.margin_top.clamp(0, last_row);
        let bottom = self.margin_bottom.clamp(top, last_row);
        let inside = start_line >= top && start_line <= bottom;
        let (low, high) = if inside { (top, bottom) } else { (0, last_row) };
        let (line, col) = match final_byte {
            b'A' => ((start_line - amount).max(low), start_col),
            b'B' => ((start_line + amount).min(high), start_col),
            b'E' => ((start_line + amount).min(high), 0),
            b'F' => ((start_line - amount).max(low), 0),
            _ => return,
        };
        let grid = self.term.grid_mut();
        grid.cursor.point.line = Line(line);
        grid.cursor.point.column = Column(col.min(self.cols.saturating_sub(1)));
        grid.cursor.input_needs_wrap = false;
    }

    /// Soft terminal reset (`CSI ! p`): reset modes, margins, SGR and charset
    /// without clearing the screen or scrollback. vte does not dispatch
    /// DECSTR to the handler, so we replay the equivalent standard sequences.
    fn soft_reset(&mut self) {
        const SOFT_RESET: &[u8] =
            b"\x1b[?1l\x1b[?6l\x1b[?7h\x1b[?25h\x1b[4l\x1b[20l\x1b[r\x1b[0m\x1b(B\x1b>";
        self.processor.advance(&mut self.term, SOFT_RESET);
        self.urxvt_mouse = false;
        self.sgr_pixels = false;
        self.synchronized_output = false;
        self.pointer_shape = None;
        self.margin_top = 0;
        self.margin_bottom = self.rows.saturating_sub(1) as i32;
        self.grapheme_clustering = false;
        self.grapheme_bytes.clear();
        self.grapheme_hold.clear();
    }

    /// XTerm `DECRQCRA` (rectangle checksum): reply with a 16-bit negated sum
    /// of the character ordinals in the requested cell rectangle.
    fn handle_decrqcra(&mut self, params: &[u8]) {
        let Ok(text) = std::str::from_utf8(params) else {
            return;
        };
        let mut values = text
            .split(';')
            .map(|part| part.trim().parse::<usize>().ok().filter(|value| *value > 0));
        let Some(pid) = values.next().flatten() else {
            return;
        };
        // Page parameter (ignored; the active page is always returned).
        let _page = values.next();
        let top = values.next().flatten().unwrap_or(1);
        let left = values.next().flatten().unwrap_or(1);
        let bottom = values.next().flatten().unwrap_or(self.rows);
        let right = values.next().flatten().unwrap_or(self.cols);
        let top = top.clamp(1, self.rows) - 1;
        let bottom = bottom.clamp(1, self.rows) - 1;
        let left = left.clamp(1, self.cols) - 1;
        let right = right.clamp(1, self.cols) - 1;
        let (top, bottom) = if top <= bottom {
            (top, bottom)
        } else {
            (bottom, top)
        };
        let (left, right) = if left <= right {
            (left, right)
        } else {
            (right, left)
        };
        let grid = self.term.grid();
        let mut sum = 0_u16;
        for row in top..=bottom {
            let line = &grid[Line(row as i32)];
            for col in left..=right {
                let cell = &line[Column(col)];
                sum = sum.wrapping_add(cell.c as u32 as u16);
            }
        }
        let checksum = 0_u16.wrapping_sub(sum);
        let reply = format!("\x1bP{pid}!~{checksum:04X}\x1b\\");
        if let Ok(mut replies) = self.listener.replies.lock() {
            replies.push(reply);
        }
    }

    fn apply_dec_modes(&mut self, seq: &[u8], enable: bool) {
        let Some(rest) = seq.strip_prefix(b"?") else {
            return;
        };
        for param in rest.split(|byte| *byte == b';') {
            let Ok(text) = std::str::from_utf8(param) else {
                continue;
            };
            match text.trim().parse::<u16>() {
                Ok(1015) => self.urxvt_mouse = enable,
                Ok(1016) => self.sgr_pixels = enable,
                Ok(2026) => self.synchronized_output = enable,
                Ok(2027) => {
                    if !enable && self.grapheme_clustering {
                        self.flush_grapheme_state();
                    }
                    self.grapheme_clustering = enable;
                }
                _ => {}
            }
        }
    }

    fn scan_dcs_byte(&mut self, b: u8) {
        match self.dcs_state {
            DcsState::Ground => {}
            DcsState::Esc => {
                if b == b'P' {
                    self.dcs_state = DcsState::Body;
                    self.dcs_buf.clear();
                } else if b != 0x1b {
                    self.dcs_state = DcsState::Ground;
                }
            }
            DcsState::Body => {
                if b == 0x1b {
                    self.dcs_state = DcsState::EscEnd;
                } else if b == 0x07 {
                    self.finish_dcs();
                } else if self.dcs_buf.len() < 4096 {
                    self.dcs_buf.push(b);
                } else {
                    self.dcs_buf.clear();
                    self.dcs_state = DcsState::Ground;
                }
            }
            DcsState::EscEnd => {
                if b == b'\\' {
                    self.finish_dcs();
                } else if b != 0x1b {
                    if self.dcs_buf.len() + 2 < 4096 {
                        self.dcs_buf.push(0x1b);
                        self.dcs_buf.push(b);
                    }
                    self.dcs_state = DcsState::Body;
                }
            }
        }
    }

    fn finish_dcs(&mut self) {
        self.dcs_state = DcsState::Ground;
        let payload = String::from_utf8_lossy(&self.dcs_buf).into_owned();
        self.dcs_buf.clear();
        if let Some(rest) = payload.strip_prefix("+q") {
            for token in rest.split(';') {
                let name = token.trim();
                if name.is_empty() {
                    continue;
                }
                let key = hex_decode(name).unwrap_or_default();
                let value = xtgettcap_value(&key);
                let response = match value {
                    Some(value) => format!(
                        "\x1bP1+r{}={}\x1b\\",
                        hex_encode_for_dcs(&key),
                        hex_encode_for_dcs(value.as_bytes())
                    ),
                    None => format!("\x1bP0+r{}\x1b\\", hex_encode_for_dcs(&key)),
                };
                if let Ok(mut replies) = self.listener.replies.lock() {
                    replies.push(response);
                }
            }
        } else if let Some(request) = payload.strip_prefix("$q") {
            let value = match request {
                "m" => Some("0m".to_string()),
                " q" => Some(format!("{} q", cursor_style_param(self.cursor_shape()))),
                _ => None,
            };
            let response = match value {
                Some(value) => format!("\x1bP1$r{value}\x1b\\"),
                None => format!("\x1bP0$r{request}\x1b\\"),
            };
            if let Ok(mut replies) = self.listener.replies.lock() {
                replies.push(response);
            }
        }
    }

    fn finish_osc(&mut self) {
        self.osc_state = OscState::Ground;
        let payload = String::from_utf8_lossy(&self.osc_buf).into_owned();
        self.osc_buf.clear();
        let point = self.term.grid().cursor.point;
        // Anchor the line against history growth so scrolling cannot drift it.
        let history = self.term.history_size() as i32;
        let cursor = (point.line.0 + history, point.column.0);

        if let Some(rest) = payload.strip_prefix("8;") {
            let uri = rest.split_once(';').map_or("", |(_, uri)| uri);
            if let Some((link_uri, start)) = self.open_link.take() {
                self.links.push(Hyperlink {
                    uri: link_uri,
                    start,
                    end: cursor,
                });
                if self.links.len() > 4096 {
                    self.links.remove(0);
                }
            }
            if !uri.is_empty() && uri.len() <= MAX_LINK_URI_BYTES {
                self.open_link = Some((uri.to_string(), cursor));
            }
        } else if payload.starts_with("7;") {
            if let Some(path) = decode_osc7(&payload)
                && path.len() <= MAX_CWD_BYTES
            {
                self.cwd = Some(path);
            }
        } else if let Some(rest) = payload.strip_prefix("9;4;") {
            let mut parts = rest.split(';');
            let state = parts.next().and_then(|v| v.trim().parse::<u8>().ok());
            let value = parts.next().and_then(|v| v.trim().parse::<u8>().ok());
            self.progress = match state {
                Some(0) | None => None,
                Some(state) => Some(Progress {
                    state,
                    value: value.map(|v| v.min(100)),
                }),
            };
        } else if let Some(rest) = payload.strip_prefix("22;") {
            let shape = rest.trim().to_ascii_lowercase();
            if shape.is_empty() || shape == "default" {
                self.pointer_shape = None;
            } else if shape.len() <= 32
                && shape
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                self.pointer_shape = Some(shape);
            }
        } else if let Some(rest) = payload.strip_prefix("99;") {
            let (meta, data) = rest.split_once(';').unwrap_or((rest, ""));
            let mut id = 0_i64;
            let mut done = true;
            let mut body = false;
            let mut encoded = false;
            for part in meta.split(':') {
                if let Some((key, value)) = part.split_once('=') {
                    match key.trim() {
                        "i" => id = value.trim().parse().unwrap_or(0),
                        "d" => done = value.trim() != "0",
                        "p" => body = value.trim().eq_ignore_ascii_case("body"),
                        "e" => encoded = value.trim() == "1",
                        _ => {}
                    }
                }
            }
            let text = if encoded {
                base64_decode(data)
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default()
            } else {
                data.to_string()
            };
            if !self.notification_parts.contains_key(&id)
                && self.notification_parts.len() >= MAX_NOTIFICATION_PARTS
            {
                // Evict the oldest in-progress notification rather than letting
                // unterminated fragments grow without bound.
                if let Some(oldest) = self.notification_parts.keys().next().copied() {
                    self.notification_parts.remove(&oldest);
                }
            }
            let entry = self.notification_parts.entry(id).or_default();
            if body {
                append_bounded(&mut entry.body, &text, MAX_NOTIFICATION_BODY_CHARS);
            } else {
                append_bounded(&mut entry.title, &text, MAX_NOTIFICATION_TITLE_CHARS);
            }
            if done
                && let Some(entry) = self.notification_parts.remove(&id)
                && (!entry.title.is_empty() || !entry.body.is_empty())
            {
                self.notifications.push(Notification {
                    title: entry.title,
                    body: entry.body,
                });
                if self.notifications.len() > MAX_NOTIFICATION_EVENTS {
                    self.notifications.remove(0);
                }
            }
        } else if let Some(rest) = payload.strip_prefix("777;") {
            if let Some(rest) = rest.strip_prefix("notify;") {
                let (title, body) = rest.split_once(';').unwrap_or((rest, ""));
                self.push_notification(title.to_string(), body.to_string());
            }
        } else if let Some(rest) = payload.strip_prefix("9;") {
            self.push_notification("aspi-k".to_string(), rest.to_string());
        } else if let Some(rest) = payload.strip_prefix("52;") {
            if let Some((targets, data)) = rest.split_once(';') {
                let target = targets
                    .split(',')
                    .next()
                    .and_then(|t| t.trim().bytes().next())
                    .unwrap_or(b'c');
                if matches!(target, b'c' | b'p' | b's') {
                    let data = data.trim();
                    if data == "?" {
                        self.clipboard_loads.push(target);
                        if self.clipboard_loads.len() > MAX_CLIPBOARD_EVENTS {
                            self.clipboard_loads.remove(0);
                        }
                    } else if let Some(bytes) = base64_decode(data)
                        && bytes.len() <= MAX_CLIPBOARD_BYTES
                    {
                        self.clipboard_stores
                            .push(String::from_utf8_lossy(&bytes).into_owned());
                        if self.clipboard_stores.len() > MAX_CLIPBOARD_EVENTS {
                            self.clipboard_stores.remove(0);
                        }
                    }
                }
            }
        } else if let Some(rest) = payload.strip_prefix("66;") {
            if let Some((meta, text)) = rest.split_once(';') {
                self.apply_text_sizing(meta, text);
            }
        } else if let Some(rest) = payload.strip_prefix("1337;") {
            if let Some(rest) = rest.strip_prefix("SetUserVar=")
                && let Some((name, encoded)) = rest.split_once('=')
            {
                let name = name.trim();
                if !name.is_empty()
                    && name.len() <= 64
                    && let Some(bytes) = base64_decode(encoded.trim())
                {
                    if !self.user_vars.contains_key(name)
                        && self.user_vars.len() >= 64
                        && let Some(oldest) = self.user_vars.keys().next().cloned()
                    {
                        self.user_vars.remove(&oldest);
                    }
                    let value = String::from_utf8_lossy(&bytes).into_owned();
                    self.user_vars
                        .insert(name.to_string(), truncate_chars(&value, 1024));
                }
            } else if let Some(encoded) = rest.strip_prefix("SetBadgeFormat=") {
                if let Some(bytes) = base64_decode(encoded.trim()) {
                    let text = truncate_chars(&String::from_utf8_lossy(&bytes), 256);
                    self.badge = (!text.is_empty()).then_some(text);
                }
            } else if let Some(path) = rest.strip_prefix("CurrentDir=") {
                let path = path.trim();
                if !path.is_empty() && path.len() <= MAX_CWD_BYTES {
                    self.cwd = Some(path.to_string());
                }
            } else if let Some(mode) = rest.strip_prefix("RequestAttention=")
                && matches!(mode.trim(), "yes" | "once")
            {
                self.attention_requested = true;
            }
        } else if let Some(rest) = payload.strip_prefix("133;") {
            if rest.starts_with('A') {
                self.prompts.push(cursor.0);
                if self.prompts.len() > 4096 {
                    self.prompts.remove(0);
                }
            } else if rest.starts_with('B') {
                self.command_start = Some(cursor);
            } else if rest.starts_with('C') {
                let command = self
                    .command_start
                    .take()
                    .map(|start| self.grid_slice_text(start, cursor))
                    .unwrap_or_default();
                let prompt_line = self.prompts.last().copied();
                let command = command.chars().take(MAX_COMMAND_CHARS).collect();
                self.commands.push(CommandBlock {
                    command,
                    prompt_line,
                    output_start: cursor.0,
                    output_start_col: cursor.1,
                    output_end: None,
                    output_end_col: None,
                    exit_code: None,
                });
                if self.commands.len() > MAX_COMMAND_BLOCKS {
                    self.commands.remove(0);
                }
            } else if let Some(code) = rest.strip_prefix("D;") {
                let code = code.split(';').next().and_then(|v| v.trim().parse().ok());
                self.last_exit = code;
                if let Some(command) = self
                    .commands
                    .iter_mut()
                    .rev()
                    .find(|c| c.output_end.is_none())
                {
                    command.output_end = Some(cursor.0);
                    command.output_end_col = Some(cursor.1);
                    command.exit_code = code;
                }
            } else if rest == "D" {
                self.last_exit = None;
                if let Some(command) = self
                    .commands
                    .iter_mut()
                    .rev()
                    .find(|c| c.output_end.is_none())
                {
                    command.output_end = Some(cursor.0);
                    command.output_end_col = Some(cursor.1);
                    command.exit_code = None;
                }
            }
        }
    }

    /// Text between two anchored cursor positions, one grid row per line, trailing
    /// blanks trimmed. Used to recover the typed command between OSC 133 B and C.
    fn grid_slice_text(&self, start: (i32, usize), end: (i32, usize)) -> String {
        if end.0 < start.0 {
            return String::new();
        }
        let history = self.term.history_size() as i32;
        let top = self.term.grid().topmost_line().0;
        let bottom = self.term.grid().bottommost_line().0;
        let mut lines = Vec::new();
        for anchor in start.0..=end.0 {
            let line = Line((anchor - history).clamp(top, bottom));
            let row = &self.term.grid()[line];
            let from = if anchor == start.0 { start.1 } else { 0 };
            let to = if anchor == end.0 { end.1 } else { self.cols };
            let mut text = String::new();
            for col in from..to.min(self.cols) {
                let cell = &row[Column(col)];
                text.push(cell.c);
                if let Some(chars) = cell.zerowidth() {
                    text.extend(chars);
                }
            }
            lines.push(text.trim_end().to_string());
        }
        lines.join("\n").trim().to_string()
    }

    /// OSC 8 hyperlinks seen so far, oldest first.
    #[must_use]
    pub fn hyperlinks(&self) -> &[Hyperlink] {
        &self.links
    }

    /// The URI of the hyperlink covering a visible cell (`row` 0 = top of the
    /// viewport), if any. Accounts for scrollback growth and display offset.
    #[must_use]
    pub fn hyperlink_at(&self, row: usize, col: usize) -> Option<&str> {
        let history = self.term.history_size() as i32;
        let offset = self.term.grid().display_offset() as i32;
        let anchor = row as i32 - offset + history;
        self.links.iter().rev().find_map(|link| {
            let (start_line, start_col) = link.start;
            let (end_line, end_col) = link.end;
            if anchor < start_line || anchor > end_line {
                return None;
            }
            let from = if anchor == start_line { start_col } else { 0 };
            let to = if anchor == end_line {
                end_col
            } else {
                usize::MAX
            };
            (col >= from && col < to).then_some(link.uri.as_str())
        })
    }

    /// Hyperlink spans resolved to visible viewport rows, clipped to the grid.
    #[must_use]
    pub fn visible_links(&self) -> Vec<LinkSpan> {
        let history = self.term.history_size() as i32;
        let offset = self.term.grid().display_offset() as i32;
        let rows = self.rows as i32;
        let cols = self.cols;
        let mut out = Vec::new();
        for link in &self.links {
            let start_line = link.start.0 - history + offset;
            let end_line = link.end.0 - history + offset;
            if end_line < 0 || start_line >= rows {
                continue;
            }
            for row in start_line..=end_line {
                if row < 0 || row >= rows {
                    continue;
                }
                let from = if row == start_line { link.start.1 } else { 0 };
                let to = if row == end_line { link.end.1 } else { cols };
                let to = to.min(cols);
                if from < to {
                    out.push(LinkSpan {
                        row: row as usize,
                        start: from,
                        end: to,
                    });
                }
            }
        }
        out
    }

    /// Anchor lines where a shell marked a prompt start (OSC 133;A); resolve with
    /// [`Terminal::jump_to_prompt`] or rebase by current history size.
    #[must_use]
    pub fn prompt_lines(&self) -> &[i32] {
        &self.prompts
    }

    /// iTerm2 user variables set via OSC 1337 `SetUserVar`.
    #[must_use]
    pub fn user_vars(&self) -> &std::collections::BTreeMap<String, String> {
        &self.user_vars
    }

    /// A single OSC 1337 user variable.
    #[must_use]
    pub fn user_var(&self, name: &str) -> Option<&str> {
        self.user_vars.get(name).map(String::as_str)
    }

    /// Current OSC 1337 badge text (with `\(session.userVar.NAME)` expanded).
    #[must_use]
    pub fn badge(&self) -> Option<String> {
        self.badge
            .as_ref()
            .map(|raw| expand_badge(raw, &self.user_vars))
    }

    /// True once if the application requested window attention via OSC 1337.
    pub fn take_attention_request(&mut self) -> bool {
        std::mem::take(&mut self.attention_requested)
    }

    /// Exit code from the last OSC 133;D report, if the shell emits one.
    #[must_use]
    pub fn last_exit_code(&self) -> Option<i32> {
        self.last_exit
    }

    /// Working directory reported by the shell via OSC 7 (percent-decoded).
    #[must_use]
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// Latest OSC 9;4 progress report, cleared by `9;4;0`.
    #[must_use]
    pub fn progress(&self) -> Option<Progress> {
        self.progress
    }

    /// OSC 52 clipboard write requests (decoded UTF-8 text), oldest first.
    ///
    /// Draining this is the app's job: `vt` has no clipboard access (rule R2).
    pub fn take_clipboard_stores(&mut self) -> Vec<String> {
        std::mem::take(&mut self.clipboard_stores)
    }

    /// True when the application asked to read the clipboard (`OSC 52;c;?`).
    #[must_use]
    pub fn clipboard_loads_pending(&self) -> bool {
        !self.clipboard_loads.is_empty()
    }

    /// Drain pending OSC 52 read requests, formatting replies for the child.
    ///
    /// Pass `None` when clipboard reads are disabled: the requests are discarded
    /// without touching the clipboard. Pass `Some(text)` to answer with that text.
    pub fn take_clipboard_loads(&mut self, clipboard: Option<&str>) -> Vec<String> {
        let targets = std::mem::take(&mut self.clipboard_loads);
        let Some(text) = clipboard else {
            return Vec::new();
        };
        let encoded = base64_encode(text.as_bytes());
        targets
            .into_iter()
            .map(|target| format!("\x1b]52;{};{encoded}\x1b\\", target as char))
            .collect()
    }

    fn push_notification(&mut self, title: String, body: String) {
        let title = truncate_chars(&title, MAX_NOTIFICATION_TITLE_CHARS);
        let body = truncate_chars(&body, MAX_NOTIFICATION_BODY_CHARS);
        if title.is_empty() && body.is_empty() {
            return;
        }
        self.notifications.push(Notification { title, body });
        if self.notifications.len() > MAX_NOTIFICATION_EVENTS {
            self.notifications.remove(0);
        }
    }

    /// Drain pending desktop notification requests from the application.
    pub fn take_notifications(&mut self) -> Vec<Notification> {
        std::mem::take(&mut self.notifications)
    }

    /// Active mouse coordinate encoding.
    #[must_use]
    pub fn mouse_encoding(&self) -> MouseEncoding {
        if self.sgr_pixels {
            MouseEncoding::SgrPixels
        } else {
            let mode = self.term.mode();
            if mode.contains(TermMode::SGR_MOUSE) {
                MouseEncoding::Sgr
            } else if self.urxvt_mouse {
                MouseEncoding::Urxvt
            } else if mode.contains(TermMode::UTF8_MOUSE) {
                MouseEncoding::Utf8
            } else {
                MouseEncoding::Default
            }
        }
    }

    /// Active kitty keyboard protocol flags (bits 1/2/4/8/16), 0 when disabled.
    #[must_use]
    pub fn kitty_keyboard_flags(&self) -> u8 {
        let mode = self.term.mode();
        let mut flags = 0_u8;
        if mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) {
            flags |= 1;
        }
        if mode.contains(TermMode::REPORT_EVENT_TYPES) {
            flags |= 2;
        }
        if mode.contains(TermMode::REPORT_ALTERNATE_KEYS) {
            flags |= 4;
        }
        if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
            flags |= 8;
        }
        if mode.contains(TermMode::REPORT_ASSOCIATED_TEXT) {
            flags |= 16;
        }
        flags
    }

    /// OSC 133 command blocks seen so far, oldest first.
    #[must_use]
    pub fn commands(&self) -> &[CommandBlock] {
        &self.commands
    }

    /// The most recent OSC 133 command block, if any.
    #[must_use]
    pub fn last_command(&self) -> Option<&CommandBlock> {
        self.commands.last()
    }

    /// Text output by an OSC 133 command block, extracted from the grid between
    /// the C (output start) and D (command finished) marks. If D was never seen,
    /// extracts up to the current cursor.
    #[must_use]
    pub fn command_output(&self, command: &CommandBlock) -> String {
        let history = self.term.history_size() as i32;
        let (end_line, end_col) = match command.output_end {
            Some(line) => (line, command.output_end_col.unwrap_or(self.cols)),
            None => {
                let point = self.term.grid().cursor.point;
                (point.line.0 + history, point.column.0)
            }
        };
        self.grid_slice_text(
            (command.output_start, command.output_start_col),
            (end_line, end_col),
        )
    }

    /// Full terminal reset (RIS): clears screen, scrollback, modes, palette
    /// overrides, selection, and all OSC-tap state (links/prompts/commands/cwd/
    /// progress/title/clipboard requests).
    pub fn reset(&mut self) {
        self.processor.advance(&mut self.term, b"\x1bc");
        self.osc_state = OscState::Ground;
        self.osc_buf.clear();
        self.dec_state = DecState::Ground;
        self.dec_buf.clear();
        self.dcs_state = DcsState::Ground;
        self.dcs_buf.clear();
        self.urxvt_mouse = false;
        self.sgr_pixels = false;
        self.synchronized_output = false;
        self.pointer_shape = None;
        self.margin_top = 0;
        self.margin_bottom = self.rows.saturating_sub(1) as i32;
        self.csi_start = None;
        self.notifications.clear();
        self.notification_parts.clear();
        self.open_link = None;
        self.links.clear();
        self.prompts.clear();
        self.last_exit = None;
        self.cwd = None;
        self.progress = None;
        self.user_vars.clear();
        self.badge = None;
        self.attention_requested = false;
        self.sized_blocks.clear();
        self.grapheme_clustering = false;
        self.grapheme_bytes.clear();
        self.grapheme_hold.clear();
        self.command_start = None;
        self.commands.clear();
        self.clipboard_stores.clear();
        self.clipboard_loads.clear();
        self.term.grid_mut().clear_history();
        self.term.reset_damage();
        if let Ok(mut title) = self.listener.title.lock() {
            *title = None;
        }
        if let Ok(mut bells) = self.listener.bells.lock() {
            *bells = 0;
        }
    }

    /// Discard scrollback history while keeping the visible screen. OSC 8/133
    /// anchors are rebased onto the new (history-free) coordinate space; entries
    /// that referred to lines now gone are dropped.
    pub fn clear_scrollback(&mut self) {
        let old_history = self.term.history_size() as i32;
        if old_history == 0 {
            return;
        }
        self.term.grid_mut().clear_history();
        self.links.retain_mut(|link| {
            link.start.0 -= old_history;
            link.end.0 -= old_history;
            link.end.0 >= 0
        });
        self.sized_blocks.retain_mut(|block| {
            block.anchor_line -= old_history;
            block.anchor_line + block.rows as i32 > 0
        });
        self.prompts.retain_mut(|anchor| {
            *anchor -= old_history;
            *anchor >= 0
        });
        self.commands.retain_mut(|command| {
            if command.output_start < old_history {
                return false;
            }
            command.output_start -= old_history;
            command.output_start_col = command.output_start_col.min(self.cols.saturating_sub(1));
            if let Some(start) = command.prompt_line.as_mut() {
                *start -= old_history;
                if *start < 0 {
                    command.prompt_line = None;
                }
            }
            if let Some(end) = command.output_end.as_mut() {
                *end -= old_history;
            }
            true
        });
        if let Some(link) = self.open_link.as_mut() {
            link.1.0 -= old_history;
            if link.1.0 < 0 {
                self.open_link = None;
            }
        }
        self.last_exit = self.last_exit.filter(|_| !self.commands.is_empty());
    }

    /// Drain queued BEL events (the app turns them into a visual bell).
    pub fn take_bells(&mut self) -> u32 {
        self.listener
            .bells
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or(0)
    }

    /// Drain the emulator's damage since the previous call.
    ///
    /// Exposes `alacritty_terminal`'s damage tracking so callers can rebuild only
    /// the changed snapshot rows; `full` requests a complete rebuild.
    pub fn take_damage(&mut self) -> Damage {
        let mut damage = Damage::default();
        match self.term.damage() {
            TermDamage::Full => damage.full = true,
            TermDamage::Partial(iter) => {
                for line in iter {
                    damage.rows.push(DirtyRow {
                        row: line.line,
                        left: line.left,
                        right: line.right,
                    });
                }
            }
        }
        self.term.reset_damage();
        damage
    }

    /// Update `snapshot` in place using `damage`.
    ///
    /// Only damaged viewport rows are re-resolved against the grid; cheap metadata
    /// (cursor, selection, links, scroll state) is always refreshed. Falls back to a
    /// complete rebuild when `damage.full`, when dimensions changed, or when the
    /// snapshot was built for a different grid size.
    pub fn update_snapshot(&self, palette: &Palette, snapshot: &mut Snapshot, damage: &Damage) {
        let offset = self.term.grid().display_offset();
        if damage.full
            || snapshot.cols != self.cols
            || snapshot.rows != self.rows
            || snapshot.cells.len() != self.cols * self.rows
        {
            *snapshot = self.snapshot(palette);
            return;
        }

        // If the viewport scrolled, every row's visible content moved even if the
        // emulator's damage list did not say so explicitly.
        if snapshot.display_offset != offset {
            *snapshot = self.snapshot(palette);
            return;
        }

        for dirty in &damage.rows {
            if dirty.row >= self.rows {
                continue;
            }
            let line = Line(dirty.row as i32 - offset as i32);
            let row = &self.term.grid()[line];
            let base = dirty.row * self.cols;
            for col in 0..self.cols {
                snapshot.cells[base + col] = self.styled(&row[Column(col)], palette);
            }
        }

        snapshot.selection = self.selection_bounds();
        snapshot.links = self.visible_links();
        snapshot.sized_text = self.visible_sized_text(palette);
        snapshot.display_offset = offset;
        snapshot.history_size = self.term.history_size();
        snapshot.cursor = Some(Cursor {
            row: self.cursor().0,
            col: self.cursor().1,
            shape: self.cursor_shape(),
            visible: self.cursor_visible(),
        });
    }

    /// Keep only printable text, tabs and complete SGR (`CSI ... m`) colour
    /// sequences. Other control/escape sequences are stripped, so a corrupted
    /// or hand-edited scrollback file cannot inject terminal actions.
    fn sanitize_scrollback_line(line: &str) -> String {
        let mut out = String::new();
        let mut chars = line.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                match chars.peek() {
                    Some('[') => {
                        chars.next();
                        let mut seq = String::from("\x1b[");
                        let mut ended = false;
                        let mut valid = true;
                        for next in chars.by_ref() {
                            if next.is_ascii_digit() || next == ';' {
                                if seq.len() >= 60 {
                                    valid = false;
                                    break;
                                }
                                seq.push(next);
                            } else if next == 'm' {
                                seq.push(next);
                                ended = true;
                                break;
                            } else {
                                valid = false;
                                break;
                            }
                        }
                        if valid && ended {
                            out.push_str(&seq);
                        }
                    }
                    Some(']') => {
                        // Drop an OSC payload (terminated by BEL or ST, bounded).
                        chars.next();
                        let mut skipped = 0;
                        while let Some(next) = chars.next() {
                            skipped += 1;
                            if next == '\x07' || skipped > 1024 {
                                break;
                            }
                            if next == '\x1b' && chars.peek() == Some(&'\\') {
                                chars.next();
                                break;
                            }
                        }
                    }
                    Some(_) => {
                        chars.next();
                    }
                    None => {}
                }
            } else if ch == '\t' || (!ch.is_control() && !('\u{80}'..='\u{9f}').contains(&ch)) {
                out.push(ch);
            }
        }
        out
    }

    /// Preload saved output into scrollback, leaving the visible screen clean
    /// for a fresh shell. Plain text and SGR colour sequences are supported.
    pub fn restore_scrollback(&mut self, text: &str, max_lines: usize) {
        if text.is_empty() || max_lines == 0 {
            return;
        }
        let lines: Vec<String> = text.lines().map(Self::sanitize_scrollback_line).collect();
        let mut end = lines.len();
        while end > 0 && lines[end - 1].is_empty() {
            end -= 1;
        }
        if end == 0 {
            return;
        }
        let start = end.saturating_sub(max_lines);
        for line in &lines[start..end] {
            self.feed(line.as_bytes());
            self.feed(b"\r\n");
        }
        // Clear the visible screen and home the cursor without clearing history.
        self.feed(b"\x1b[2J\x1b[H");
        let _ = self.take_damage();
    }

    /// Resize the grid. Content reflows; the scrollback is preserved.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = usize::from(cols.max(1));
        let rows = usize::from(rows.max(1));
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.term.resize(Size { cols, rows });
        self.cols = cols;
        self.rows = rows;
        self.margin_top = 0;
        self.margin_bottom = rows.saturating_sub(1) as i32;
        self.csi_start = None;
    }

    /// Cursor position as `(row, column)`, both zero-based from the top-left of the
    /// visible screen.
    #[must_use]
    pub fn cursor(&self) -> (usize, usize) {
        let point = self.term.grid().cursor.point;
        (point.line.0.max(0) as usize, point.column.0)
    }

    /// The visible screen, one `String` per row, trailing blanks trimmed.
    ///
    /// This is the text the renderer would draw. It is the primary snapshot fixture
    /// for emulation tests: feed bytes, compare lines.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::with_capacity(self.rows);
        let mut current: Option<Line> = None;

        for indexed in self.term.renderable_content().display_iter {
            let point: Point = indexed.point;
            if Some(point.line) != current {
                if current.is_some() {
                    push_trimmed(&mut lines);
                }
                lines.push(String::with_capacity(self.cols));
                current = Some(point.line);
            }
            let line = lines.last_mut().expect("line exists");
            line.push(indexed.cell.c);
            if let Some(chars) = indexed.cell.zerowidth() {
                line.extend(chars);
            }
        }
        push_trimmed(&mut lines);

        lines
    }

    /// The visible screen as one newline-joined string, rows right-trimmed.
    #[must_use]
    pub fn text(&self) -> String {
        self.lines().join("\n")
    }

    /// Walk the visible screen cell by cell, with colours already resolved.
    ///
    /// This is the renderer's entry point: it does not allocate, so it can be called
    /// every frame (`ARCHITECTURE.md` rule R5). Use [`Terminal::snapshot`] in tests.
    ///
    /// A cell covered by the right half of a wide glyph is reported as a space with
    /// its own style; the renderer draws the wide glyph in the left cell.
    pub fn for_each_cell(&self, palette: &Palette, mut f: impl FnMut(usize, usize, StyledCell)) {
        let mut row = 0_usize;
        let mut col = 0_usize;
        let mut current_line: Option<Line> = None;

        for indexed in self.term.renderable_content().display_iter {
            let point: Point = indexed.point;
            if Some(point.line) != current_line {
                if current_line.is_some() {
                    row += 1;
                    col = 0;
                }
                current_line = Some(point.line);
            }

            f(row, col, self.styled(indexed.cell, palette));
            col += 1;
        }
    }

    /// A full copy of the visible screen. Allocates; intended for tests and for
    /// occasional work (selection, search), not for the paint path.
    #[must_use]
    pub fn snapshot(&self, palette: &Palette) -> Snapshot {
        let mut cells = Vec::with_capacity(self.rows * self.cols);
        self.for_each_cell(palette, |_row, _col, cell| cells.push(cell));
        cells.resize(
            self.rows * self.cols,
            StyledCell {
                ch: ' ',
                zero_width: None,
                style: Style::plain(palette),
            },
        );

        Snapshot {
            cols: self.cols,
            rows: self.rows,
            selection: self.selection_bounds(),
            cells,
            links: self.visible_links(),
            sized_text: self.visible_sized_text(palette),
            display_offset: self.term.grid().display_offset(),
            history_size: self.term.history_size(),
            cursor: Some(Cursor {
                row: self.cursor().0,
                col: self.cursor().1,
                shape: self.cursor_shape(),
                visible: self.cursor_visible(),
            }),
        }
    }

    /// Resolve one emulator cell against the palette.
    fn styled(&self, cell: &alacritty_terminal::term::cell::Cell, palette: &Palette) -> StyledCell {
        let flags = cell.flags;
        let mut fg = self.resolve(cell.fg, palette);
        let mut bg = self.resolve(cell.bg, palette);
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        let fg = ensure_contrast(fg, bg, self.min_contrast);

        let hidden = flags.contains(Flags::HIDDEN) || flags.contains(Flags::WIDE_CHAR_SPACER);
        let ch = if hidden { ' ' } else { cell.c };
        let zero_width = if hidden {
            None
        } else {
            cell.zerowidth()
                .filter(|chars| !chars.is_empty())
                .map(|chars| Arc::<str>::from(chars.iter().collect::<String>()))
        };

        StyledCell {
            ch,
            zero_width,
            style: Style {
                fg,
                bg,
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                underline: flags.intersects(Flags::ALL_UNDERLINES),
                strikethrough: flags.contains(Flags::STRIKEOUT),
                dim: flags.contains(Flags::DIM),
                hidden: flags.contains(Flags::HIDDEN),
            },
        }
    }

    /// Resolve an emulator colour, honouring OSC 4/10/11/12 overrides the
    /// application has set on this terminal.
    fn resolve(&self, color: Color, palette: &Palette) -> Rgb {
        match color {
            Color::Spec(rgb) => Rgb::new(rgb.r, rgb.g, rgb.b),
            Color::Indexed(index) => indexed_color(index, palette),
            Color::Named(named) => self.named_color(named, palette),
        }
    }

    fn named_color(&self, named: NamedColor, palette: &Palette) -> Rgb {
        if let Some(over) = self.term.colors()[named] {
            return Rgb::new(over.r, over.g, over.b);
        }
        match named as usize {
            i @ 0..=15 => palette.ansi[i],
            // Dim* slots map to the base ANSI colour; `Style::dim` carries the rest.
            i @ 259..=266 => palette.ansi[i - 259],
            _ => match named {
                NamedColor::Background => palette.background,
                NamedColor::Cursor => palette.cursor,
                _ => palette.foreground,
            },
        }
    }

    /// Scroll the viewport by `lines` (positive = towards older output).
    ///
    /// The emulator clamps to the available scrollback and to the bottom, so callers
    /// can pass raw wheel deltas.
    /// Scroll so `offset` lines of history sit above the viewport (0 = bottom).
    pub fn scroll_to_offset(&mut self, offset: usize) {
        let history = self.term.history_size() as i32;
        let target = (offset as i32).clamp(0, history);
        let current = self.term.grid().display_offset() as i32;
        let delta = target - current;
        if delta != 0 {
            self.term.scroll_display(Scroll::Delta(delta));
        }
    }

    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    /// Scroll one page up (`true`) or down (`false`).
    pub fn scroll_page(&mut self, up: bool) {
        self.term
            .scroll_display(if up { Scroll::PageUp } else { Scroll::PageDown });
    }

    /// Jump to the bottom of the scrollback.
    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// How far the viewport is scrolled into the scrollback, in lines.
    #[must_use]
    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    /// Begin a selection at a viewport cell.
    pub fn selection_start(&mut self, row: usize, col: usize) {
        let point = self.viewport_point(row, col);
        self.term.selection = Some(Selection::new(SelectionType::Simple, point, Side::Left));
    }

    /// Extend the current selection to a viewport cell.
    pub fn selection_update(&mut self, row: usize, col: usize) {
        let point = self.viewport_point(row, col);
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(point, Side::Right);
        }
    }

    /// Select an inclusive viewport range between two cells (order-insensitive).
    pub fn select_range(&mut self, start: (usize, usize), end: (usize, usize)) {
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        let start_point = self.viewport_point(start.0, start.1);
        let end_point = self.viewport_point(end.0, end.1);
        let mut selection = Selection::new(SelectionType::Simple, start_point, Side::Left);
        selection.update(end_point, Side::Right);
        self.term.selection = Some(selection);
    }

    /// Select the entire buffer, scrollback included.
    pub fn select_all(&mut self) {
        let history = self.term.history_size() as i32;
        let start = Point::new(Line(-history), Column(0));
        let end = Point::new(
            Line(self.rows as i32 - 1),
            Column(self.cols.saturating_sub(1)),
        );
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        self.term.selection = Some(selection);
    }

    /// Drop the selection.
    pub fn selection_clear(&mut self) {
        self.term.selection = None;
    }

    /// The selected text, if anything is selected.
    #[must_use]
    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    /// Selection bounds in **viewport** coordinates: `(start, end)` inclusive,
    /// `(row, col)` each.
    ///
    /// The renderer needs viewport coordinates, while the emulator stores selection in
    /// grid coordinates that can be negative when the viewport is scrolled back.
    #[must_use]
    pub fn selection_bounds(&self) -> Option<((usize, usize), (usize, usize))> {
        let range = self.term.selection.as_ref()?.to_range(&self.term)?;
        let offset = self.term.grid().display_offset() as i32;

        let to_viewport =
            |point: Point| -> (i32, usize) { (point.line.0 + offset, point.column.0) };
        let (start_line, start_col) = to_viewport(range.start);
        let (end_line, end_col) = to_viewport(range.end);

        // Clamp to the visible screen: a selection can extend into scrollback.
        let rows = self.rows as i32;
        let start_line = start_line.clamp(0, rows - 1) as usize;
        let end_line = end_line.clamp(0, rows - 1) as usize;

        Some(((start_line, start_col), (end_line, end_col)))
    }

    /// Convert a viewport cell to an emulator point (grid coordinates).
    fn viewport_point(&self, row: usize, col: usize) -> Point {
        let offset = self.term.grid().display_offset() as i32;
        Point::new(
            Line(row as i32 - offset),
            Column(col.min(self.cols.saturating_sub(1))),
        )
    }

    /// Cursor shape requested by the application (DECSCUSR, `CSI Ps SP q`).
    #[must_use]
    pub fn cursor_shape(&self) -> CursorShape {
        match self.term.renderable_content().cursor.shape {
            AnsiCursorShape::Block => CursorShape::Block,
            AnsiCursorShape::Underline => CursorShape::Underline,
            AnsiCursorShape::Beam => CursorShape::Bar,
            AnsiCursorShape::HollowBlock => CursorShape::HollowBlock,
            AnsiCursorShape::Hidden => CursorShape::Hidden,
        }
    }

    /// False when the application hid the cursor with DECTCEM (`CSI ?25l`).
    #[must_use]
    pub fn cursor_visible(&self) -> bool {
        self.term.mode().contains(TermMode::SHOW_CURSOR)
    }

    /// Whether the application wants pastes wrapped in `CSI 200 ~` / `CSI 201 ~`
    /// (bracketed paste mode, `CSI ?2004h`). Without this, pasting a multi-line
    /// command into a shell executes each line as it arrives.
    #[must_use]
    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// Wrap `text` for the pty according to the terminal's bracketed-paste mode.
    #[must_use]
    pub fn prepare_paste(&self, text: &str) -> String {
        if self.bracketed_paste() {
            format!("\x1b[200~{text}\x1b[201~")
        } else {
            text.to_owned()
        }
    }

    /// What the application asked to be told about the mouse.
    #[must_use]
    pub fn mouse_reporting(&self) -> MouseReporting {
        let mode = self.term.mode();
        if mode.contains(TermMode::MOUSE_MOTION) {
            MouseReporting::Motion
        } else if mode.contains(TermMode::MOUSE_DRAG) {
            MouseReporting::Drag
        } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
            MouseReporting::Click
        } else {
            MouseReporting::Off
        }
    }

    /// True when the application expects SGR (1006) mouse encoding.
    #[must_use]
    pub fn sgr_mouse(&self) -> bool {
        self.term.mode().contains(TermMode::SGR_MOUSE)
    }

    /// DECSET 1004 (`CSI ?1004h`): report focus in/out events to the child.
    #[must_use]
    pub fn focus_reporting(&self) -> bool {
        self.term.mode().contains(TermMode::FOCUS_IN_OUT)
    }

    /// DECCKM (`CSI ?1h`): cursor keys should send SS3 (`ESC O A`) instead of
    /// CSI (`ESC [ A`).
    #[must_use]
    pub fn application_cursor_keys(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    /// True while the alternate screen is active (`vim`, `htop`, `less`).
    #[must_use]
    pub fn alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// The title the application last set with OSC 0/2, if any.
    #[must_use]
    pub fn title(&self) -> Option<String> {
        self.listener
            .title
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Replies the emulator wants sent back to the child process.
    ///
    /// The terminal is asked questions over the same byte stream it writes to
    /// (cursor position, device attributes). The emulator queues the answer as an
    /// event; we hand it back here and the app writes it to the pty. Draining this
    /// is what makes `CSI 6 n` terminate instead of hanging.
    pub fn take_replies(&mut self) -> Vec<String> {
        let mut replies = self
            .listener
            .replies
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        let requests = self
            .listener
            .color_requests
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        for (index, formatter) in requests {
            if let Some(color) = self.query_color(index) {
                replies.push(formatter(AnsiRgb {
                    r: color.r,
                    g: color.g,
                    b: color.b,
                }));
            }
        }
        replies
    }

    /// Enforce a minimum WCAG contrast ratio between resolved foreground and
    /// background colours (1.0 disables; values clamp to 1.0..=21.0).
    pub fn set_min_contrast(&mut self, minimum: f32) {
        self.min_contrast = if minimum.is_finite() {
            minimum.clamp(1.0, 21.0)
        } else {
            1.0
        };
    }

    /// Update the palette used to answer OSC 4/10/11/12 colour queries when the
    /// application has not overridden a slot itself.
    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette;
    }

    /// OSC 22 mouse pointer shape requested by the application (if any).
    #[must_use]
    pub fn mouse_pointer(&self) -> Option<&str> {
        self.pointer_shape.as_deref()
    }

    /// True while the application enabled synchronized output (DECSET 2026).
    #[must_use]
    pub fn synchronized_output(&self) -> bool {
        self.synchronized_output
    }

    /// True while DECSET 2027 grapheme clustering mode is active.
    #[must_use]
    pub fn grapheme_clustering(&self) -> bool {
        self.grapheme_clustering
    }

    /// Format replies for pending XTWINOPS text-area size queries (`CSI 14/18 t`).
    /// Returns nothing (and keeps requests pending) until cell metrics are known.
    pub fn take_size_request_replies(&mut self, cell_width: u16, cell_height: u16) -> Vec<String> {
        if cell_width == 0 || cell_height == 0 {
            return Vec::new();
        }
        let requests = self
            .listener
            .size_requests
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        let window_size = WindowSize {
            num_lines: self.rows as u16,
            num_cols: self.cols as u16,
            cell_width,
            cell_height,
        };
        requests
            .into_iter()
            .map(|formatter| formatter(window_size))
            .collect()
    }

    /// Format replies for pending XTWINOPS CSI 16 t cell-size queries.
    pub fn take_cell_size_request_replies(
        &mut self,
        cell_width: u16,
        cell_height: u16,
    ) -> Vec<String> {
        if cell_width == 0 || cell_height == 0 {
            return Vec::new();
        }
        let count = self
            .listener
            .cell_size_requests
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or(0);
        (0..count)
            .map(|_| format!("\x1b[6;{cell_height};{cell_width}t"))
            .collect()
    }

    fn query_color(&self, index: usize) -> Option<Rgb> {
        if index < 256 {
            if let Some(over) = self.term.colors()[index] {
                return Some(Rgb::new(over.r, over.g, over.b));
            }
            return Some(indexed_color(index as u8, &self.palette));
        }
        let named = match index {
            256 => NamedColor::Foreground,
            257 => NamedColor::Background,
            258 => NamedColor::Cursor,
            259 => NamedColor::DimBlack,
            260 => NamedColor::DimRed,
            261 => NamedColor::DimGreen,
            262 => NamedColor::DimYellow,
            263 => NamedColor::DimBlue,
            264 => NamedColor::DimMagenta,
            265 => NamedColor::DimCyan,
            266 => NamedColor::DimWhite,
            267 => NamedColor::BrightForeground,
            268 => NamedColor::DimForeground,
            _ => return None,
        };
        Some(self.named_color(named, &self.palette))
    }

    /// Full terminal buffer text (scrollback + visible screen), trailing blanks
    /// trimmed per line and trailing empty lines removed.
    #[must_use]
    pub fn scrollback_text(&self) -> String {
        let history = self.term.history_size() as i32;
        let top = self.term.grid().topmost_line().0;
        let bottom = self.term.grid().bottommost_line().0;
        let mut lines = Vec::new();
        for line in top..=bottom {
            let row = &self.term.grid()[Line(line)];
            let mut text = String::new();
            for col in 0..self.cols {
                let cell = &row[Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                text.push(cell.c);
                if let Some(chars) = cell.zerowidth() {
                    text.extend(chars);
                }
            }
            lines.push(text.trim_end_matches(' ').to_string());
        }
        let _ = history;
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        let joined = lines.join("\n");
        if joined.is_empty() {
            joined
        } else {
            format!("{joined}\n")
        }
    }

    /// Full buffer text with safe SGR colour/style sequences preserved, for
    /// restoring scrollback with its original appearance. Plain cells emit no
    /// escape codes, so restored default text follows the current theme.
    #[must_use]
    pub fn scrollback_styled_text(&self, palette: &Palette) -> String {
        let plain = Style::plain(palette);
        let sgr = |style: &Style| -> String {
            if *style == plain {
                return "\x1b[0m".to_string();
            }
            let mut params: Vec<String> = vec!["0".to_string()];
            if style.bold {
                params.push("1".to_string());
            }
            if style.dim {
                params.push("2".to_string());
            }
            if style.italic {
                params.push("3".to_string());
            }
            if style.underline {
                params.push("4".to_string());
            }
            if style.hidden {
                params.push("8".to_string());
            }
            if style.strikethrough {
                params.push("9".to_string());
            }
            if style.fg != plain.fg {
                params.push(format!("38;2;{};{};{}", style.fg.r, style.fg.g, style.fg.b));
            }
            if style.bg != plain.bg {
                params.push(format!("48;2;{};{};{}", style.bg.r, style.bg.g, style.bg.b));
            }
            format!("\x1b[{}m", params.join(";"))
        };

        let top = self.term.grid().topmost_line().0;
        let bottom = self.term.grid().bottommost_line().0;
        let mut lines = Vec::new();
        for line in top..=bottom {
            let row = &self.term.grid()[Line(line)];
            let mut cells: Vec<(char, Option<Arc<str>>, Style)> = Vec::new();
            for col in 0..self.cols {
                let cell = &row[Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let styled = self.styled(cell, palette);
                cells.push((styled.ch, styled.zero_width, styled.style));
            }
            while cells
                .last()
                .is_some_and(|(ch, zero_width, _)| *ch == ' ' && zero_width.is_none())
            {
                cells.pop();
            }
            if cells.is_empty() {
                lines.push(String::new());
                continue;
            }
            let mut out = String::new();
            let mut current = plain;
            for (ch, zero_width, style) in cells {
                if style != current {
                    out.push_str(&sgr(&style));
                    current = style;
                }
                out.push(ch);
                if let Some(zero_width) = zero_width {
                    out.push_str(&zero_width);
                }
            }
            if current != plain {
                out.push_str("\x1b[0m");
            }
            lines.push(out);
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        let joined = lines.join("\n");
        if joined.is_empty() {
            joined
        } else {
            format!("{joined}\n")
        }
    }

    /// Find every occurrence of `query` in the buffer, scrollback included.
    ///
    /// Case-insensitive substring match against each line's text with trailing
    /// blanks trimmed. Matches do not span line breaks — that would need reflow-aware
    /// search and is not what a terminal user expects from `Ctrl+F` on a command.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<SearchMatch> {
        self.search_with_case(query, false)
    }

    /// Search the buffer, optionally case-sensitively.
    #[must_use]
    pub fn search_with_case(&self, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
        self.search_with_options(query, case_sensitive, false)
    }

    /// Search the buffer with case-sensitivity and whole-word options.
    #[must_use]
    pub fn search_with_options(
        &self,
        query: &str,
        case_sensitive: bool,
        whole_word: bool,
    ) -> Vec<SearchMatch> {
        self.search_with_regex_options(query, case_sensitive, whole_word, false)
    }

    /// Search with optional regular-expression mode (Rust `regex` syntax).
    /// Invalid regexes return no matches; zero-width matches are skipped.
    #[must_use]
    pub fn search_with_regex_options(
        &self,
        query: &str,
        case_sensitive: bool,
        whole_word: bool,
        regex_mode: bool,
    ) -> Vec<SearchMatch> {
        if query.is_empty() {
            return Vec::new();
        }
        if regex_mode {
            let pattern = if whole_word {
                format!(r"\b(?:{query})\b")
            } else {
                query.to_string()
            };
            let Ok(re) = regex::RegexBuilder::new(&pattern)
                .case_insensitive(!case_sensitive)
                .build()
            else {
                return Vec::new();
            };
            let grid = self.term.grid();
            let history = grid.history_size() as i32;
            let mut matches = Vec::new();
            for line in -history..self.rows as i32 {
                let row = &grid[Line(line)];
                let text: String = (0..self.cols)
                    .map(|col| {
                        let cell = &row[Column(col)];
                        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                            ' '
                        } else {
                            cell.c
                        }
                    })
                    .collect();
                let text = text.trim_end();
                for found in re.find_iter(text) {
                    if found.start() == found.end() {
                        continue;
                    }
                    let col = text[..found.start()].chars().count();
                    matches.push(SearchMatch {
                        line,
                        col,
                        len: found.as_str().chars().count().max(1),
                    });
                }
            }
            return matches;
        }
        let needle = if case_sensitive {
            query.to_string()
        } else {
            query.to_lowercase()
        };
        if needle.is_empty() {
            return Vec::new();
        }
        let is_word_char = |ch: char| ch.is_alphanumeric() || ch == '_';
        let grid = self.term.grid();
        let history = grid.history_size() as i32;
        let mut matches = Vec::new();

        for line in -history..self.rows as i32 {
            let row = &grid[Line(line)];
            let text: String = (0..self.cols)
                .map(|col| {
                    let cell = &row[Column(col)];
                    if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                        ' '
                    } else {
                        cell.c
                    }
                })
                .collect();
            let text = text.trim_end();
            let haystack = if case_sensitive {
                text.to_string()
            } else {
                text.to_lowercase()
            };
            let mut from = 0;
            while from <= haystack.len() {
                let Some(pos) = haystack[from..].find(&needle) else {
                    break;
                };
                // Byte offsets in the normalized string are not cell offsets; count
                // characters from the start of the line instead.
                let byte_index = from + pos;
                let end = byte_index + needle.len();
                let boundary_ok = !whole_word
                    || (!haystack[..byte_index]
                        .chars()
                        .next_back()
                        .is_some_and(is_word_char)
                        && !haystack[end..].chars().next().is_some_and(is_word_char));
                if boundary_ok {
                    let col = haystack[..byte_index].chars().count();
                    matches.push(SearchMatch {
                        line,
                        col,
                        len: needle.chars().count(),
                    });
                    from = end;
                } else {
                    from = haystack[byte_index..]
                        .chars()
                        .next()
                        .map_or(haystack.len() + 1, |ch| byte_index + ch.len_utf8());
                }
            }
        }
        matches
    }

    /// Scroll so that `line` (grid coordinates) is inside the viewport.
    pub fn scroll_to_line(&mut self, line: i32) {
        let history = self.term.grid().history_size() as i32;
        // Show the match a third of the way down the screen.
        let target_offset = (-line).clamp(0, history) + self.rows as i32 / 3;
        let target = target_offset.clamp(0, history);
        let current = self.display_offset() as i32;
        let delta = target - current;
        if delta != 0 {
            self.term.scroll_display(Scroll::Delta(delta));
        }
    }

    /// Scroll to the previous (or next) shell prompt marked with OSC 133;A,
    /// relative to the top of the viewport. Returns true if it moved.
    /// Select the output region of an OSC 133 command block, if it has a valid
    /// range (uses the current cursor when the command has not emitted D yet).
    pub fn select_command_output(&mut self, command: &CommandBlock) -> bool {
        let history = self.term.history_size() as i32;
        let start_line = command.output_start;
        let start_col = command.output_start_col.min(self.cols.saturating_sub(1));
        let (end_line, end_col) = match command
            .output_end
            .map(|line| (line, command.output_end_col.unwrap_or(self.cols)))
        {
            Some(range) => range,
            None => {
                let point = self.term.grid().cursor.point;
                (point.line.0 + history, point.column.0)
            }
        };
        if end_line < start_line || (end_line == start_line && end_col <= start_col) {
            return false;
        }
        let start = Point::new(Line(start_line - history), Column(start_col));
        let end = Point::new(
            Line(end_line - history),
            Column(end_col.min(self.cols.saturating_sub(1))),
        );
        let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
        selection.update(end, Side::Right);
        self.term.selection = Some(selection);
        true
    }

    pub fn jump_to_prompt(&mut self, forward: bool) -> bool {
        let history = self.term.history_size() as i32;
        let rows = self.rows as i32;
        let top = -(self.display_offset() as i32);
        let mut lines: Vec<i32> = self
            .prompts
            .iter()
            .map(|anchor| anchor - history)
            .filter(|line| *line >= -history && *line < rows)
            .collect();
        if forward {
            lines.retain(|line| *line > top);
            lines.sort_unstable();
            if let Some(&target) = lines.first() {
                self.scroll_to_line(target);
                return true;
            }
        } else {
            lines.retain(|line| *line < top);
            lines.sort_unstable();
            if let Some(&target) = lines.last() {
                self.scroll_to_line(target);
                return true;
            }
        }
        false
    }

    /// Visible matches for a set of search results, in viewport coordinates:
    /// `((row, start_col), (row, end_col))` inclusive.
    #[must_use]
    pub fn visible_matches(
        &self,
        matches: &[SearchMatch],
    ) -> Vec<((usize, usize), (usize, usize))> {
        let offset = self.display_offset() as i32;
        matches
            .iter()
            .filter_map(|m| {
                let row = m.line + offset;
                if row < 0 || row >= self.rows as i32 {
                    return None;
                }
                Some(((row as usize, m.col), (row as usize, m.col + m.len - 1)))
            })
            .collect()
    }

    /// Number of lines currently held in scrollback, above the visible screen.
    #[must_use]
    pub fn history_size(&self) -> usize {
        self.term.grid().history_size()
    }
}

fn srgb_luminance(color: Rgb) -> f32 {
    fn linear(channel: u8) -> f32 {
        let value = f32::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

/// WCAG 2.x contrast ratio between two opaque colours (1.0..=21.0).
fn contrast_ratio(a: Rgb, b: Rgb) -> f32 {
    let (la, lb) = (srgb_luminance(a), srgb_luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn blend_rgb(from: Rgb, to: Rgb, t: f32) -> Rgb {
    let mix = |a: u8, b: u8| -> u8 {
        (f32::from(a) + (f32::from(b) - f32::from(a)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Rgb::new(mix(from.r, to.r), mix(from.g, to.g), mix(from.b, to.b))
}

/// Move `fg` toward white or black until it reaches `minimum` contrast against
/// `bg` (or the best endpoint if the background itself makes it impossible).
fn ensure_contrast(fg: Rgb, bg: Rgb, minimum: f32) -> Rgb {
    if minimum <= 1.0 || contrast_ratio(fg, bg) >= minimum {
        return fg;
    }
    let white = Rgb::new(255, 255, 255);
    let black = Rgb::new(0, 0, 0);
    let target = if contrast_ratio(white, bg) >= contrast_ratio(black, bg) {
        white
    } else {
        black
    };
    let mut low = 0.0_f32;
    let mut high = 1.0_f32;
    for _ in 0..20 {
        let mid = (low + high) * 0.5;
        if contrast_ratio(blend_rgb(fg, target, mid), bg) >= minimum {
            high = mid;
        } else {
            low = mid;
        }
    }
    blend_rgb(fg, target, high)
}

/// Expand an xterm 256-colour index: 0-15 are the palette, 16-231 a 6×6×6 cube,
/// 232-255 a 24-step greyscale ramp.
fn indexed_color(index: u8, palette: &Palette) -> Rgb {
    match index {
        0..=15 => palette.ansi[usize::from(index)],
        16..=231 => {
            let i = u16::from(index) - 16;
            let step = |v: u16| if v == 0 { 0 } else { 55 + v * 40 } as u8;
            Rgb::new(step(i / 36), step((i % 36) / 6), step(i % 6))
        }
        232..=255 => {
            let level = 8 + (u16::from(index) - 232) * 10;
            let g = level as u8;
            Rgb::new(g, g, g)
        }
    }
}

/// Expand iTerm2 badge interpolation for user variables.
fn expand_badge(raw: &str, vars: &std::collections::BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find("\\(") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 2..];
        let Some(end) = after.find(')') else {
            out.push_str("\\(");
            rest = after;
            break;
        };
        let expr = &after[..end];
        if let Some(name) = expr.strip_prefix("session.userVar.")
            && let Some(value) = vars.get(name)
        {
            out.push_str(value);
        } else {
            out.push_str("\\(");
            out.push_str(expr);
            out.push(')');
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Keep at most `max` characters, preserving valid UTF-8.
fn grapheme_should_hold(cluster: &str) -> bool {
    if cluster.ends_with('\u{200d}') {
        return true;
    }
    let regional = cluster
        .chars()
        .filter(|ch| ('\u{1F1E6}'..='\u{1F1FF}').contains(ch))
        .count();
    regional % 2 == 1
}

fn base_cell_check_wide(cell: &mut alacritty_terminal::term::cell::Cell) {
    cell.flags.insert(Flags::WIDE_CHAR);
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}

/// Append `text`, stopping at `max` characters total.
fn append_bounded(target: &mut String, text: &str, max: usize) {
    let used = target.chars().count();
    if used >= max {
        return;
    }
    target.extend(text.chars().take(max - used));
}

fn push_trimmed(lines: &mut [String]) {
    if let Some(last) = lines.last_mut() {
        let trimmed = last.trim_end_matches(' ').len();
        last.truncate(trimmed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term() -> Terminal {
        Terminal::new(80, 24, 1000)
    }

    #[test]
    fn plain_text_lands_on_the_right_lines() {
        let mut t = term();
        t.feed(b"hello\r\nworld");
        let lines = t.lines();
        assert_eq!(lines[0], "hello");
        assert_eq!(lines[1], "world");
        assert_eq!(lines.len(), 24);
    }

    #[test]
    fn carriage_return_overwrites_in_place() {
        let mut t = term();
        t.feed(b"abcdef\rXY");
        assert_eq!(t.lines()[0], "XYcdef");
    }

    #[test]
    fn sgr_sequences_do_not_leak_into_the_text() {
        let mut t = term();
        t.feed(b"\x1b[1;31mred\x1b[0m plain");
        assert_eq!(t.lines()[0], "red plain");
    }

    #[test]
    fn cursor_moves_with_csi() {
        let mut t = term();
        t.feed(b"\x1b[5;10H");
        assert_eq!(t.cursor(), (4, 9));
    }

    #[test]
    fn alternate_screen_hides_the_primary_buffer() {
        let mut t = term();
        t.feed(b"primary");
        // `?1049h` saves the cursor and switches buffers; it does *not* home it or
        // clear the screen. Real full-screen apps send `clear` next. Sending `CSI H`
        // here keeps the test independent of where the cursor happened to be.
        t.feed(b"\x1b[?1049h\x1b[H");
        t.feed(b"alternate");
        assert_eq!(t.lines()[0], "alternate");

        t.feed(b"\x1b[?1049l");
        assert_eq!(t.lines()[0], "primary", "primary buffer must be restored");
    }

    #[test]
    fn scrolling_pushes_history() {
        let mut t = Terminal::new(10, 3, 100);
        for i in 0..10 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        assert!(t.history_size() >= 8, "history was {}", t.history_size());
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let mut t = term();
        t.feed("你好".as_bytes());
        assert_eq!(t.cursor().1, 4, "each CJK glyph occupies two cells");
    }

    #[test]
    fn utf8_split_across_two_feeds_still_decodes() {
        let mut t = term();
        let bytes = "é".as_bytes();
        t.feed(&bytes[..1]);
        t.feed(&bytes[1..]);
        assert_eq!(t.lines()[0], "é");
    }

    #[test]
    fn growing_keeps_existing_text() {
        let mut t = Terminal::new(20, 5, 1000);
        t.feed(b"hello");
        t.resize(40, 10);
        assert_eq!((t.cols(), t.rows()), (40, 10));
        assert_eq!(t.lines().len(), 10);
        assert!(
            t.text().contains("hello"),
            "content lost on grow: {:?}",
            t.text()
        );
    }

    #[test]
    fn shrinking_pushes_lines_into_history() {
        let mut t = Terminal::new(20, 10, 1000);
        for i in 0..20 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        let before = t.history_size();
        t.resize(20, 4);
        assert_eq!((t.cols(), t.rows()), (20, 4));
        assert_eq!(t.lines().len(), 4);
        assert!(
            t.history_size() > before,
            "shrinking must move lines to history, not drop them"
        );
    }

    #[test]
    fn default_cell_uses_palette_foreground_and_background() {
        let t = term();
        let p = Palette::one_dark();
        let snap = t.snapshot(&p);
        let cell = snap.cell(0, 0).unwrap();
        assert_eq!(cell.style.fg, p.foreground);
        assert_eq!(cell.style.bg, p.background);
        assert!(!cell.style.bold);
    }

    #[test]
    fn sgr_dim_and_hidden_are_preserved() {
        let mut t = Terminal::new(6, 2, 0);
        t.feed(b"\x1b[2;8mH\x1b[0mN");
        let p = Palette::one_dark();
        let snap = t.snapshot(&p);
        let hidden = snap.cell(0, 0).unwrap();
        assert!(hidden.style.dim);
        assert!(hidden.style.hidden);
        assert_eq!(hidden.ch, ' ', "hidden cells are blanked");
        let normal = snap.cell(0, 1).unwrap();
        assert!(!normal.style.dim);
        assert!(!normal.style.hidden);
    }

    #[test]
    fn sgr_reset_attributes_clear_underline_and_strike() {
        let mut t = Terminal::new(8, 2, 0);
        t.feed(b"\x1b[1;3;4;9mA\x1b[22;23;24;29mB");
        let p = Palette::one_dark();
        let snap = t.snapshot(&p);
        let a = snap.cell(0, 0).unwrap();
        assert!(a.style.bold && a.style.italic && a.style.underline && a.style.strikethrough);
        let b = snap.cell(0, 1).unwrap();
        assert!(!b.style.bold && !b.style.italic && !b.style.underline && !b.style.strikethrough);
    }

    #[test]
    fn sgr_bold_and_italic_become_flags() {
        let mut t = term();
        t.feed(b"\x1b[1;3mX\x1b[0mY");
        let p = Palette::one_dark();
        let snap = t.snapshot(&p);
        assert!(snap.cell(0, 0).unwrap().style.bold);
        assert!(snap.cell(0, 0).unwrap().style.italic);
        assert!(!snap.cell(0, 1).unwrap().style.bold, "reset must clear it");
    }

    #[test]
    fn sgr_underline_and_strikethrough() {
        let mut t = term();
        t.feed(b"\x1b[4mU\x1b[0m\x1b[9mS");
        let p = Palette::one_dark();
        let snap = t.snapshot(&p);
        assert!(snap.cell(0, 0).unwrap().style.underline);
        assert!(snap.cell(0, 1).unwrap().style.strikethrough);
    }

    #[test]
    fn inverse_swaps_foreground_and_background() {
        let mut t = term();
        t.feed(b"\x1b[7mI");
        let p = Palette::one_dark();
        let snap = t.snapshot(&p);
        let cell = snap.cell(0, 0).unwrap();
        assert_eq!(cell.style.fg, p.background);
        assert_eq!(cell.style.bg, p.foreground);
    }

    #[test]
    fn basic_ansi_colour_comes_from_the_palette() {
        let mut t = term();
        t.feed(b"\x1b[31mR");
        let p = Palette::one_dark();
        assert_eq!(t.snapshot(&p).cell(0, 0).unwrap().style.fg, p.ansi[1]);
    }

    #[test]
    fn bright_ansi_colour_maps_to_the_upper_eight() {
        let mut t = term();
        t.feed(b"\x1b[91mB");
        let p = Palette::one_dark();
        assert_eq!(t.snapshot(&p).cell(0, 0).unwrap().style.fg, p.ansi[9]);
    }

    #[test]
    fn indexed_256_colours_expand_correctly() {
        let p = Palette::one_dark();
        assert_eq!(
            indexed_color(196, &p),
            Rgb::new(0xff, 0x00, 0x00),
            "cube red"
        );
        assert_eq!(
            indexed_color(46, &p),
            Rgb::new(0x00, 0xff, 0x00),
            "cube green"
        );
        assert_eq!(indexed_color(232, &p), Rgb::new(8, 8, 8), "first grey");
        assert_eq!(indexed_color(255, &p), Rgb::new(238, 238, 238), "last grey");
        assert_eq!(indexed_color(1, &p), p.ansi[1], "first 16 defer to palette");
    }

    #[test]
    fn truecolor_sgr_is_preserved() {
        let mut t = term();
        t.feed(b"\x1b[38;2;1;2;3mT");
        let p = Palette::one_dark();
        assert_eq!(
            t.snapshot(&p).cell(0, 0).unwrap().style.fg,
            Rgb::new(1, 2, 3)
        );
    }

    #[test]
    fn rgb_packs_to_u32_for_the_renderer() {
        assert_eq!(Rgb::new(0x12, 0x34, 0x56).to_u32(), 0x0012_3456);
    }

    #[test]
    fn snapshot_has_the_right_shape_and_cursor() {
        let mut t = Terminal::new(10, 3, 100);
        t.feed(b"ab\r\ncd");
        let snap = t.snapshot(&Palette::one_dark());
        assert_eq!((snap.cols, snap.rows), (10, 3));
        assert_eq!(snap.cells.len(), 30);
        assert_eq!(snap.row_text(0), "ab");
        assert_eq!(snap.row_text(1), "cd");
        assert_eq!(
            snap.cursor,
            Some(Cursor {
                row: 1,
                col: 2,
                shape: CursorShape::Block,
                visible: true,
            })
        );
    }

    #[test]
    fn wide_glyph_spacer_is_blank_but_keeps_style() {
        let mut t = Terminal::new(10, 2, 10);
        t.feed("你".as_bytes());
        let snap = t.snapshot(&Palette::one_dark());
        assert_eq!(snap.cell(0, 0).unwrap().ch, '你');
        assert_eq!(snap.cell(0, 1).unwrap().ch, ' ', "right half is a blank");
    }

    #[test]
    fn scroll_moves_the_viewport_into_history() {
        let mut t = Terminal::new(10, 3, 100);
        for i in 0..10 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        assert_eq!(t.display_offset(), 0);
        t.scroll(2);
        assert_eq!(t.display_offset(), 2);
        let visible = t.lines();
        assert!(
            visible.iter().any(|l| l.starts_with("line")),
            "scrolled view shows history: {visible:?}"
        );
        t.scroll_to_bottom();
        assert_eq!(t.display_offset(), 0);
    }

    #[test]
    fn scroll_is_clamped_at_the_bottom() {
        let mut t = Terminal::new(10, 3, 100);
        t.feed(b"x");
        t.scroll(-50);
        assert_eq!(t.display_offset(), 0, "cannot scroll past the live screen");
    }

    #[test]
    fn selection_round_trips_text() {
        let mut t = term();
        t.feed(b"hello world");
        t.selection_start(0, 0);
        t.selection_update(0, 4);
        assert_eq!(t.selection_text().as_deref(), Some("hello"));
    }

    #[test]
    fn selection_bounds_are_in_viewport_coordinates() {
        let mut t = Terminal::new(10, 3, 100);
        t.feed(b"abc\r\ndef");
        t.selection_start(1, 0);
        t.selection_update(1, 2);
        assert_eq!(t.selection_bounds(), Some(((1, 0), (1, 2))));
    }

    #[test]
    fn clearing_removes_the_selection() {
        let mut t = term();
        t.feed(b"abc");
        t.selection_start(0, 0);
        t.selection_update(0, 2);
        t.selection_clear();
        assert_eq!(t.selection_bounds(), None);
        assert_eq!(t.selection_text(), None);
    }

    #[test]
    fn bracketed_paste_wraps_only_when_requested() {
        let mut t = term();
        assert_eq!(t.prepare_paste("echo hi"), "echo hi");
        t.feed(b"\x1b[?2004h");
        assert!(t.bracketed_paste());
        assert_eq!(t.prepare_paste("echo hi"), "\x1b[200~echo hi\x1b[201~");
    }

    #[test]
    fn mouse_reporting_modes_are_reported() {
        let mut t = term();
        assert_eq!(t.mouse_reporting(), MouseReporting::Off);

        t.feed(b"\x1b[?1000h");
        assert_eq!(t.mouse_reporting(), MouseReporting::Click);

        t.feed(b"\x1b[?1002h");
        assert_eq!(t.mouse_reporting(), MouseReporting::Drag);

        t.feed(b"\x1b[?1003h");
        assert_eq!(t.mouse_reporting(), MouseReporting::Motion);

        t.feed(b"\x1b[?1006h");
        assert!(t.sgr_mouse());

        t.feed(b"\x1b[?1000l\x1b[?1002l\x1b[?1003l");
        assert_eq!(t.mouse_reporting(), MouseReporting::Off);
    }

    #[test]
    fn cursor_shape_follows_decscusr() {
        let mut t = term();
        assert_eq!(t.cursor_shape(), CursorShape::Block);
        // CSI 5 SP q -> blinking bar (the shape we care about is the bar).
        t.feed(b"\x1b[5 q");
        assert_eq!(t.cursor_shape(), CursorShape::Bar);
        t.feed(b"\x1b[4 q");
        assert_eq!(t.cursor_shape(), CursorShape::Underline);
        t.feed(b"\x1b[2 q");
        assert_eq!(t.cursor_shape(), CursorShape::Block);
    }

    #[test]
    fn hiding_the_cursor_is_reported() {
        let mut t = term();
        t.feed(b"\x1b[?25l");
        assert!(!t.cursor_visible());
        t.feed(b"\x1b[?25h");
        assert!(t.cursor_visible());
    }

    #[test]
    fn osc_title_reaches_the_listener() {
        let mut t = term();
        assert_eq!(t.title(), None);
        t.feed(b"\x1b]2;vim README.md\x07");
        assert_eq!(t.title().as_deref(), Some("vim README.md"));
        t.feed(b"\x1b]0;bash\x07");
        assert_eq!(t.title().as_deref(), Some("bash"));
    }

    #[test]
    fn device_status_report_queues_a_reply() {
        let mut t = term();
        t.feed(b"\x1b[6n"); // DSR: where is the cursor?
        let replies = t.take_replies();
        assert_eq!(replies.len(), 1, "one reply expected, got {replies:?}");
        assert!(replies[0].starts_with("\x1b["), "CPR: {:?}", replies[0]);
        assert!(replies[0].ends_with('R'));
    }

    #[test]
    fn replies_are_drained_not_repeated() {
        let mut t = term();
        t.feed(b"\x1b[6n");
        assert_eq!(t.take_replies().len(), 1);
        assert!(t.take_replies().is_empty());
    }

    #[test]
    fn search_finds_text_on_screen_and_in_history() {
        let mut t = Terminal::new(20, 3, 100);
        for i in 0..8 {
            t.feed(format!("line{i} needle\r\n").as_bytes());
        }
        let found = t.search("needle");
        assert!(!found.is_empty(), "needle not found");
        // The last needle is on screen, the earlier ones are in scrollback.
        assert!(
            found.iter().any(|m| m.line < 0),
            "history match expected: {found:?}"
        );
        assert!(
            found.iter().any(|m| m.line >= 0),
            "screen match expected: {found:?}"
        );
    }

    #[test]
    fn regex_search_matches_patterns_and_rejects_invalid() {
        let mut t = Terminal::new(30, 2, 10);
        t.feed(b"foo123 bar456 FOO789\r\n");
        let ci = t.search_with_regex_options(r"foo\d+", false, false, true);
        assert_eq!(ci.len(), 2, "case-insensitive regex: {ci:?}");
        let cs = t.search_with_regex_options(r"foo\d+", true, false, true);
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0].col, 0);
        let word = t.search_with_regex_options(r"foo\d+", false, true, true);
        assert_eq!(word.len(), 2);
        assert!(
            t.search_with_regex_options("(", false, false, true)
                .is_empty()
        );
    }

    #[test]
    fn search_whole_word_skips_substrings() {
        let mut t = Terminal::new(30, 3, 10);
        t.feed(b"cat scatter cat_cat cat\r\n");
        let all = t.search_with_options("cat", false, false);
        let words = t.search_with_options("cat", false, true);
        assert_eq!(all.len(), 5);
        assert_eq!(words.len(), 2, "standalone cats only: {words:?}");
        assert_eq!(words[0].col, 0);
        assert_eq!(words[1].col, 20);
    }

    #[test]
    fn search_can_be_case_sensitive() {
        let mut t = Terminal::new(20, 3, 10);
        t.feed(b"Hello hello\r\n");
        assert_eq!(t.search_with_case("Hello", true).len(), 1);
        assert_eq!(t.search_with_case("hello", true).len(), 1);
        assert_eq!(t.search_with_case("HELLO", true).len(), 0);
        assert_eq!(t.search("HELLO").len(), 2);
    }

    #[test]
    fn search_is_case_insensitive_and_reports_columns() {
        let mut t = Terminal::new(20, 3, 10);
        t.feed(b"abc Hello\r\n");
        let found = t.search("hello");
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].col, found[0].len), (4, 5));
    }

    #[test]
    fn search_empty_query_is_empty() {
        let t = Terminal::new(20, 3, 10);
        assert!(t.search("").is_empty());
    }

    #[test]
    fn scroll_to_line_brings_a_history_match_into_view() {
        let mut t = Terminal::new(20, 3, 100);
        for i in 0..20 {
            t.feed(format!("row{i}\r\n").as_bytes());
        }
        let found = t.search("row5");
        let target = found.last().expect("row5 should exist").line;
        t.scroll_to_line(target);
        let visible = t.visible_matches(&found);
        assert!(
            !visible.is_empty(),
            "match should be visible after scroll_to_line"
        );
    }

    #[test]
    fn zero_sized_terminal_is_clamped() {
        let t = Terminal::new(0, 0, 10);
        assert_eq!((t.cols(), t.rows()), (1, 1));
    }
}

const BASE64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(BASE64_TABLE[((n >> 18) & 63) as usize] as char);
        out.push(BASE64_TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            BASE64_TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            BASE64_TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let value = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let last = index + 1 == bytes.len() / 4;
        let pad = chunk.iter().filter(|&&b| b == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let v0 = value(chunk[0])?;
        let v1 = value(chunk[1])?;
        let v2 = if chunk[2] == b'=' {
            0
        } else {
            value(chunk[2])?
        };
        let v3 = if chunk[3] == b'=' {
            0
        } else {
            value(chunk[3])?
        };
        let n = ((v0 as u32) << 18) | ((v1 as u32) << 12) | ((v2 as u32) << 6) | v3 as u32;
        out.push((n >> 16) as u8);
        if chunk[2] != b'=' {
            out.push((n >> 8) as u8);
        }
        if chunk[3] != b'=' {
            out.push(n as u8);
        }
    }
    Some(out)
}

/// `file://host/path` -> percent-decoded `/path`.
fn hex_encode_for_dcs(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    let val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    for pair in bytes.chunks(2) {
        out.push((val(pair[0])? << 4) | val(pair[1])?);
    }
    Some(out)
}

fn xtgettcap_value(name: &[u8]) -> Option<&'static str> {
    match name {
        b"TN" => Some("xterm-256color"),
        b"Co" => Some("256"),
        b"RGB" => Some("8/8/8"),
        b"bold" => Some("\x1b[1m"),
        b"dim" => Some("\x1b[2m"),
        b"sitm" => Some("\x1b[3m"),
        b"ritm" => Some("\x1b[23m"),
        b"smul" => Some("\x1b[4m"),
        b"rmul" => Some("\x1b[24m"),
        _ => None,
    }
}

fn cursor_style_param(shape: CursorShape) -> u8 {
    match shape {
        CursorShape::Block | CursorShape::HollowBlock => 2,
        CursorShape::Underline => 4,
        CursorShape::Bar => 6,
        CursorShape::Hidden => 2,
    }
}

fn decode_osc7(payload: &str) -> Option<String> {
    let rest = payload.strip_prefix("7;")?.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(byte) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let path = String::from_utf8(out).ok()?;
    // Windows OSC 7 URIs look like `file:///C:/Users/...`; the generic parser
    // keeps the leading slash before the drive letter, normalize it to a native
    // drive path (`C:/Users/...`).
    let bytes = path.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        Some(path[1..].to_string())
    } else {
        Some(path)
    }
}

#[cfg(test)]
mod osc_tests {
    use super::*;

    #[test]
    fn records_osc8_hyperlink_span() {
        let mut t = Terminal::new(20, 3, 0);
        t.feed(b"\x1b]8;;https://example.com\x07hello\x1b]8;;\x07");
        assert_eq!(t.hyperlinks().len(), 1);
        let link = &t.hyperlinks()[0];
        assert_eq!(link.uri, "https://example.com");
        assert_eq!(link.start, (0, 0));
        assert_eq!(link.end, (0, 5));
    }

    #[test]
    fn osc8_survives_chunk_boundaries_and_st_terminator() {
        let mut t = Terminal::new(20, 3, 0);
        for chunk in [
            b"\x1b]8;id=1;http://a".as_slice(),
            b"\x1b".as_slice(),
            b"\\ab\x1b]8;;\x1b\\".as_slice(),
        ] {
            t.feed(chunk);
        }
        assert_eq!(t.hyperlinks().len(), 1);
        assert_eq!(t.hyperlinks()[0].uri, "http://a");
        assert_eq!(t.hyperlinks()[0].end, (0, 2));
    }

    #[test]
    fn osc133_records_prompt_lines_and_exit_code() {
        let mut t = Terminal::new(20, 3, 0);
        t.feed(b"\x1b]133;A\x07$ cmd\r\n\x1b]133;D;2\x07");
        assert_eq!(t.prompt_lines(), &[0]);
        assert_eq!(t.last_exit_code(), Some(2));
    }

    #[test]
    fn plain_esc_is_not_swallowed() {
        let mut t = Terminal::new(20, 3, 0);
        t.feed(b"ab\x1b[2Dcd");
        assert_eq!(t.lines()[0].trim_end(), "cd");
    }
}

#[cfg(test)]
mod hyperlink_at_tests {
    use super::*;

    #[test]
    fn hyperlink_resolves_to_visible_rows_across_scroll() {
        let mut t = Terminal::new(20, 3, 100);
        // Link on the bottom row (row 2), then scroll the screen once.
        t.feed(b"\x1b[3;1H\x1b]8;;https://x\x07link\x1b]8;;\x07");
        assert_eq!(t.hyperlink_at(2, 0), Some("https://x"));
        t.feed(b"\r\nnew line\r\n");
        // Content moved up: the link is now on row 0.
        assert_eq!(t.hyperlink_at(0, 0), Some("https://x"));
        assert_eq!(t.hyperlink_at(2, 0), None);
        // Scrolled up one line: everything moves down a row.
        t.scroll(1);
        assert_eq!(t.hyperlink_at(1, 0), Some("https://x"));
        assert_eq!(
            t.visible_links(),
            vec![LinkSpan {
                row: 1,
                start: 0,
                end: 4
            }]
        );
    }
}

#[cfg(test)]
mod prompt_jump_tests {
    use super::*;

    #[test]
    fn jump_to_prompt_goes_back_and_forward_across_history() {
        let mut t = Terminal::new(20, 2, 100);
        t.feed(b"\x1b]133;A\x07$ one\r\n");
        // Push the prompt into history.
        t.feed(b"a\r\nb\r\nc\r\nd\r\n");
        t.feed(b"\x1b]133;A\x07$ two");
        assert_eq!(t.display_offset(), 0);
        assert!(t.jump_to_prompt(false));
        assert!(t.display_offset() > 0);
        assert!(t.jump_to_prompt(true));
        assert_eq!(t.display_offset(), 0);
    }
}

#[cfg(test)]
mod damage_tests {
    use super::*;

    #[test]
    fn damage_reports_changed_rows_and_incremental_snapshot_matches_full() {
        let palette = Palette::one_dark();
        let mut t = Terminal::new(12, 4, 100);
        t.feed(b"hello\r\nworld");
        let _ = t.take_damage(); // drain initial full damage
        let mut snap = t.snapshot(&palette);
        assert_eq!(snap, t.snapshot(&palette));

        t.feed(b"\r\nxyz");
        let damage = t.take_damage();
        assert!(!damage.full);
        assert!(damage.touches_row(2), "row 2 changed: {damage:?}");
        t.update_snapshot(&palette, &mut snap, &damage);
        assert_eq!(snap, t.snapshot(&palette));
    }

    #[test]
    fn resize_forces_full_damage() {
        let mut t = Terminal::new(10, 3, 10);
        t.feed(b"abc");
        let _ = t.take_damage();
        t.resize(20, 5);
        let damage = t.take_damage();
        assert!(damage.full, "resize must request a full rebuild");
    }

    #[test]
    fn viewport_scroll_invalidates_rows() {
        let palette = Palette::one_dark();
        let mut t = Terminal::new(10, 3, 100);
        for i in 0..10 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        let _ = t.take_damage();
        let mut snap = t.snapshot(&palette);
        t.scroll(2);
        let damage = t.take_damage();
        t.update_snapshot(&palette, &mut snap, &damage);
        assert_eq!(snap, t.snapshot(&palette));
    }
}

#[cfg(test)]
mod select_all_tests {
    use super::*;

    #[test]
    fn select_all_includes_scrollback_and_visible_rows() {
        let mut t = Terminal::new(20, 3, 100);
        for i in 0..8 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        t.feed(b"last");
        t.select_all();
        let text = t.selection_text().unwrap();
        assert!(text.contains("line0"), "scrollback missing: {text:?}");
        assert!(text.contains("last"), "visible row missing: {text:?}");
        assert!(t.selection_bounds().is_some());
    }
}

#[cfg(test)]
mod dec_mode_tests {
    use super::*;

    #[test]
    fn autowrap_disabled_overwrites_right_margin_without_wrapping() {
        let mut t = Terminal::new(5, 3, 0);
        t.feed(b"\x1b[?7lABCDEFGH");
        assert_eq!(t.lines()[0], "ABCDH");
        assert_eq!(t.lines()[1], "");
    }

    #[test]
    fn scroll_region_limits_scrolling() {
        let mut t = Terminal::new(10, 5, 0);
        t.feed(b"\x1b[2J\x1b[H0\r\n1\r\n2\r\n3\r\n4");
        // Region rows 2..4 (1-based) -> lines 1..=3.
        t.feed(b"\x1b[2;4r\x1b[4;1H\nX");
        let lines = t.lines();
        assert_eq!(lines[0], "0", "above region is untouched");
        assert_eq!(lines[1], "2", "region scrolled up");
        assert_eq!(lines[2], "3");
        assert_eq!(lines[3], "X");
        assert_eq!(lines[4], "4", "below region is untouched");
    }

    #[test]
    fn resize_reflows_wrapped_lines() {
        let mut t = Terminal::new(5, 3, 100);
        t.feed(b"abcdefghij");
        assert_eq!(t.lines()[0], "abcde");
        assert_eq!(t.lines()[1], "fghij");
        t.resize(10, 3);
        assert_eq!(t.lines()[0], "abcdefghij");
    }
}

#[cfg(test)]
mod reset_and_mode_tests {
    use super::*;

    #[test]
    fn reset_clears_grid_scrollback_modes_and_osc_state() {
        let mut t = Terminal::new(20, 4, 100);
        t.feed(b"\x1b]2;title\x07\x1b]7;file://host/tmp\x07\x1b]9;4;1;50\x07");
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07");
        t.feed(b"\x1b]8;;https://example.com\x07link\x1b]8;;\x07\r\n");
        t.feed(b"\x1b[1;31mred\x1b[0m\r\n");
        t.feed(b"more\r\nlines\r\n");
        t.feed(b"\x1b[?2004h\x1b[>1u");
        assert!(t.history_size() > 0);
        assert!(t.title().is_some());
        assert!(t.cwd().is_some());
        assert!(t.progress().is_some());
        assert!(t.bracketed_paste());
        assert_eq!(t.kitty_keyboard_flags(), 1);

        t.reset();
        assert_eq!(t.history_size(), 0);
        assert!(t.lines().iter().all(|line| line.is_empty()));
        assert_eq!(t.title(), None);
        assert_eq!(t.cwd(), None);
        assert_eq!(t.progress(), None);
        assert_eq!(t.last_exit_code(), None);
        assert!(t.hyperlinks().is_empty());
        assert!(t.prompt_lines().is_empty());
        assert!(t.commands().is_empty());
        assert!(!t.bracketed_paste());
        assert_eq!(t.kitty_keyboard_flags(), 0);
        assert!(t.selection_text().is_none());
    }

    #[test]
    fn origin_mode_positions_inside_scroll_region() {
        let mut t = Terminal::new(10, 5, 0);
        t.feed(b"\x1b[2;4r\x1b[?6h\x1b[1;1HX");
        let lines = t.lines();
        assert_eq!(lines[1], "X");
        assert_eq!(lines[0], "");
    }

    #[test]
    fn insert_mode_shifts_line_right() {
        let mut t = Terminal::new(10, 2, 0);
        t.feed(b"ABC\x1b[H\x1b[4hX");
        assert_eq!(t.lines()[0], "XABC");
    }

    #[test]
    fn save_and_restore_cursor_decsc_decrc() {
        let mut t = Terminal::new(20, 4, 0);
        t.feed(b"\x1b[2;4H\x1b7\x1b[1;1Hmoved\x1b8X");
        assert_eq!(t.lines()[1], "   X");
        assert_eq!(t.cursor(), (1, 4));
    }

    #[test]
    fn wide_char_at_right_margin_wraps_to_next_line() {
        let mut t = Terminal::new(4, 2, 0);
        t.feed("abc你".as_bytes());
        let lines = t.lines();
        assert_eq!(lines[0], "abc");
        assert_eq!(lines[1], "你");
    }

    #[test]
    fn combining_mark_does_not_advance_cursor() {
        let mut t = Terminal::new(6, 2, 0);
        t.feed("e\u{301}x".as_bytes());
        assert_eq!(t.cursor().1, 2);
        assert_eq!(t.lines()[0].chars().next(), Some('e'));
    }

    #[test]
    fn sgr_colon_underline_style_sets_underline() {
        let mut t = Terminal::new(6, 2, 0);
        t.feed(b"\x1b[4:3mU\x1b[0mN");
        let p = Palette::one_dark();
        let snap = t.snapshot(&p);
        assert!(snap.cell(0, 0).unwrap().style.underline);
        assert!(!snap.cell(0, 1).unwrap().style.underline);
    }

    #[test]
    fn sgr_colon_truecolor_form_is_preserved() {
        let mut t = Terminal::new(4, 2, 0);
        t.feed(b"\x1b[38:2::1:2:3mX");
        let p = Palette::one_dark();
        assert_eq!(
            t.snapshot(&p).cell(0, 0).unwrap().style.fg,
            Rgb::new(1, 2, 3)
        );
    }

    #[test]
    fn focus_reporting_follows_mode_1004() {
        let mut t = Terminal::new(10, 2, 0);
        assert!(!t.focus_reporting());
        t.feed(b"\x1b[?1004h");
        assert!(t.focus_reporting());
        t.feed(b"\x1b[?1004l");
        assert!(!t.focus_reporting());
    }

    #[test]
    fn application_cursor_mode_follows_decckm() {
        let mut t = Terminal::new(10, 2, 0);
        assert!(!t.application_cursor_keys());
        t.feed(b"\x1b[?1h");
        assert!(t.application_cursor_keys());
        t.feed(b"\x1b[?1l");
        assert!(!t.application_cursor_keys());
    }

    #[test]
    fn hts_adds_custom_tab_stop() {
        let mut t = Terminal::new(30, 2, 0);
        t.feed(b"\t");
        assert_eq!(t.cursor().1, 8, "default tab stop every 8 columns");
        t.feed(b"\x1b[1G\x1b[5G\x1bH\x1b[1G\t");
        assert_eq!(t.cursor().1, 4, "HTS tab stop at column 4");
        t.feed(b"\x1b[3g\x1b[1G\t");
        assert!(t.cursor().1 >= 4);
    }

    #[test]
    fn alternate_screen_restores_cursor_and_text() {
        let mut t = Terminal::new(10, 3, 0);
        t.feed(b"abc\r\n\x1b[2;3Hmain\x1b[?1049hALT\x1b[?1049l");
        let lines = t.lines();
        assert_eq!(lines[0], "abc");
        assert_eq!(lines[1], "  main");
        assert_eq!(t.cursor(), (1, 6));
    }
}

#[cfg(test)]
mod clear_scrollback_tests {
    use super::*;

    #[test]
    fn clears_history_keeps_visible_screen_and_rebases_anchors() {
        let mut t = Terminal::new(20, 3, 100);
        for i in 0..10 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        assert!(t.history_size() > 0);
        let visible_before = t.lines();
        // Mark a prompt on the visible screen (row 0).
        t.feed(
            b"\x1b[H\x1b]133;A\x07$ \x1b]133;B\x07echo ok\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07",
        );
        assert!(!t.prompts.is_empty());
        t.clear_scrollback();
        assert_eq!(t.history_size(), 0);
        assert_eq!(t.display_offset(), 0);
        assert_eq!(t.lines().len(), 3);
        assert!(t.prompts.iter().all(|line| *line >= 0));
        assert!(t.commands().iter().all(|c| c.output_start >= 0));
        assert!(!visible_before.is_empty());
    }
}

#[cfg(test)]
mod bell_tests {
    use super::*;

    #[test]
    fn bel_events_are_counted_and_drained() {
        let mut t = Terminal::new(20, 3, 0);
        t.feed(b"\x07\x07");
        assert_eq!(t.take_bells(), 2);
        assert_eq!(t.take_bells(), 0);
    }
}

#[cfg(test)]
mod osc52_tests {
    use super::*;

    #[test]
    fn base64_round_trips() {
        for input in [b"".as_slice(), b"a", b"ab", b"abc", b"hello world!"] {
            let encoded = base64_encode(input);
            assert_eq!(base64_decode(&encoded).as_deref(), Some(input));
        }
        assert!(base64_decode("not base64!").is_none());
    }

    #[test]
    fn osc52_store_decodes_clipboard_text() {
        let mut t = Terminal::new(20, 3, 0);
        // "hello" in base64 is aGVsbG8=
        t.feed(b"\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(t.take_clipboard_stores(), vec!["hello".to_string()]);
        assert!(t.take_clipboard_stores().is_empty());
    }

    #[test]
    fn osc52_query_is_gated_and_formats_reply() {
        let mut t = Terminal::new(20, 3, 0);
        t.feed(b"\x1b]52;c;?\x07");
        assert!(t.clipboard_loads_pending());
        // Disabled: request is consumed, nothing is returned.
        assert!(t.take_clipboard_loads(None).is_empty());
        assert!(!t.clipboard_loads_pending());

        t.feed(b"\x1b]52;c;?\x07");
        let replies = t.take_clipboard_loads(Some("hi"));
        assert_eq!(replies, vec!["\x1b]52;c;aGk=\x1b\\".to_string()]);
    }

    #[test]
    fn osc52_rejects_oversized_payload() {
        let mut t = Terminal::new(20, 3, 0);
        let big = "A".repeat(MAX_CLIPBOARD_BYTES * 2);
        let seq = format!("\x1b]52;c;{big}\x07");
        t.feed(seq.as_bytes());
        assert!(t.take_clipboard_stores().is_empty());
    }
}

#[cfg(test)]
mod kitty_keyboard_tests {
    use super::*;

    #[test]
    fn kitty_flags_push_set_pop_and_query() {
        let mut t = Terminal::new(20, 3, 0);
        assert_eq!(t.kitty_keyboard_flags(), 0);

        t.feed(b"\x1b[>1u");
        assert_eq!(t.kitty_keyboard_flags(), 1);

        t.feed(b"\x1b[?u");
        let replies = t.take_replies();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0], "\x1b[?1u");

        // Push a second mode and pop back to the first.
        t.feed(b"\x1b[>3u");
        assert_eq!(t.kitty_keyboard_flags(), 3);
        t.feed(b"\x1b[<1u");
        assert_eq!(t.kitty_keyboard_flags(), 1);

        // Set replace mode to flags 3, then union with 8 -> 11.
        t.feed(b"\x1b[=3;1u");
        assert_eq!(t.kitty_keyboard_flags(), 3);
        t.feed(b"\x1b[=8;2u");
        assert_eq!(t.kitty_keyboard_flags(), 11);
    }
}

#[cfg(test)]
mod command_capture_tests {
    use super::*;

    #[test]
    fn osc133_captures_command_text_exit_and_output_anchors() {
        let mut t = Terminal::new(40, 5, 0);
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07");
        let commands = t.commands();
        assert_eq!(commands.len(), 1);
        let command = &commands[0];
        assert_eq!(command.command, "echo hi");
        assert_eq!(command.prompt_line, Some(0));
        assert_eq!(command.exit_code, Some(0));
        assert_eq!(command.output_start, 1);
        assert_eq!(command.output_end, Some(2));
        assert_eq!(
            t.last_command().map(|c| c.command.as_str()),
            Some("echo hi")
        );
        assert_eq!(t.command_output(command), "hi");
    }

    #[test]
    fn osc133_d_without_c_still_updates_exit_code() {
        let mut t = Terminal::new(20, 3, 0);
        t.feed(b"\x1b]133;D;7\x07");
        assert_eq!(t.last_exit_code(), Some(7));
        assert!(t.commands().is_empty());
    }
}

#[cfg(test)]
mod osc7_osc94_tests {
    use super::*;

    #[test]
    fn osc7_sets_percent_decoded_cwd() {
        let mut t = Terminal::new(20, 3, 0);
        t.feed(b"\x1b]7;file://host/tmp/a%20b\x07");
        assert_eq!(t.cwd(), Some("/tmp/a b"));
        t.feed(b"\x1b]7;file:///\x07");
        assert_eq!(t.cwd(), Some("/"));
    }

    #[test]
    fn osc7_normalizes_windows_drive_uris() {
        let mut t = Terminal::new(20, 3, 0);
        t.feed(b"\x1b]7;file:///C:/Users/Me/My%20Project\x07");
        assert_eq!(t.cwd(), Some("C:/Users/Me/My Project"));
        t.feed(b"\x1b]7;file://host/D:/work\x07");
        assert_eq!(t.cwd(), Some("D:/work"));
    }

    #[test]
    fn osc94_tracks_and_clears_progress() {
        let mut t = Terminal::new(20, 3, 0);
        t.feed(b"\x1b]9;4;1;42\x07");
        assert_eq!(
            t.progress(),
            Some(Progress {
                state: 1,
                value: Some(42)
            })
        );
        t.feed(b"\x1b]9;4;3\x07");
        assert_eq!(
            t.progress(),
            Some(Progress {
                state: 3,
                value: None
            })
        );
        t.feed(b"\x1b]9;4;0\x07");
        assert_eq!(t.progress(), None);
    }
}

#[cfg(test)]
mod scrollbar_tests {
    use super::*;

    #[test]
    fn scroll_to_offset_clamps_to_history() {
        let mut t = Terminal::new(20, 2, 100);
        t.feed(b"a\r\nb\r\nc\r\nd\r\ne\r\n");
        let history = t.history_size();
        assert!(history >= 2);
        t.scroll_to_offset(1);
        assert_eq!(t.display_offset(), 1);
        t.scroll_to_offset(9999);
        assert_eq!(t.display_offset(), history);
        t.scroll_to_offset(0);
        assert_eq!(t.display_offset(), 0);
    }
}

#[cfg(test)]
mod protocol_completeness_tests {
    use super::*;

    #[test]
    fn mouse_encodings_1005_1015_1016_are_tracked() {
        let mut t = Terminal::new(20, 5, 100);
        assert_eq!(t.mouse_encoding(), MouseEncoding::Default);
        t.feed(b"\x1b[?1005h");
        assert_eq!(t.mouse_encoding(), MouseEncoding::Utf8);
        t.feed(b"\x1b[?1015h");
        assert_eq!(t.mouse_encoding(), MouseEncoding::Urxvt);
        t.feed(b"\x1b[?1006h");
        assert_eq!(t.mouse_encoding(), MouseEncoding::Sgr);
        t.feed(b"\x1b[?1016h");
        assert_eq!(t.mouse_encoding(), MouseEncoding::SgrPixels);
        t.feed(b"\x1b[?1016l");
        assert_eq!(t.mouse_encoding(), MouseEncoding::Sgr);
        t.feed(b"\x1b[?1015l\x1b[?1006l\x1b[?1005l");
        assert_eq!(t.mouse_encoding(), MouseEncoding::Default);
        // Split across feeds.
        t.feed(b"\x1b[?10");
        t.feed(b"15h");
        assert_eq!(t.mouse_encoding(), MouseEncoding::Urxvt);
        t.feed(b"\x1b[?1015l");
        assert_eq!(t.mouse_encoding(), MouseEncoding::Default);
    }

    #[test]
    fn osc99_notifications_support_chunks_ids_base64_and_777() {
        let mut t = Terminal::new(20, 5, 100);
        t.feed(b"\x1b]99;i=1:d=0;Build\x1b\\");
        assert!(t.take_notifications().is_empty());
        t.feed(b"\x1b]99;i=1:p=body;done\x1b\\");
        assert_eq!(
            t.take_notifications(),
            vec![Notification {
                title: "Build".into(),
                body: "done".into()
            }]
        );
        // base64 payload for "Héllo"
        let encoded = base64_encode("Héllo".as_bytes());
        let seq = format!("\x1b]99;i=2:e=1:p=title;{encoded}\x1b\\");
        t.feed(seq.as_bytes());
        assert_eq!(
            t.take_notifications(),
            vec![Notification {
                title: "Héllo".into(),
                body: String::new()
            }]
        );
        t.feed(b"\x1b]777;notify;Title;Body\x07");
        assert_eq!(
            t.take_notifications(),
            vec![Notification {
                title: "Title".into(),
                body: "Body".into()
            }]
        );
        t.feed(b"\x1b]9;hello\x07");
        assert_eq!(
            t.take_notifications(),
            vec![Notification {
                title: "aspi-k".into(),
                body: "hello".into()
            }]
        );
    }
}

#[cfg(test)]
mod color_and_size_query_tests {
    use super::*;

    #[test]
    fn osc_color_queries_use_palette_and_overrides() {
        let mut t = Terminal::new(20, 5, 100);
        t.set_palette(Palette::one_dark());
        t.feed(b"\x1b]11;?\x07");
        let replies = t.take_replies();
        assert_eq!(replies.len(), 1);
        let bg = Palette::one_dark().background;
        assert_eq!(
            replies[0],
            format!(
                "\x1b]11;rgb:{:02x}{:02x}/{:02x}{:02x}/{:02x}{:02x}\x07",
                bg.r, bg.r, bg.g, bg.g, bg.b, bg.b
            )
        );
        // OSC 4 set then query reflects the override.
        t.feed(b"\x1b]4;1;#ff0000\x07");
        t.feed(b"\x1b]4;1;?\x07");
        let replies = t.take_replies();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0], "\x1b]4;1;rgb:ffff/0000/0000\x07");
        // Reset returns to palette.
        t.feed(b"\x1b]104;1\x07\x1b]4;1;?\x07");
        let replies = t.take_replies();
        assert_eq!(replies.len(), 1);
        let red = Palette::one_dark().ansi[1];
        assert_eq!(
            replies[0],
            format!(
                "\x1b]4;1;rgb:{:02x}{:02x}/{:02x}{:02x}/{:02x}{:02x}\x07",
                red.r, red.r, red.g, red.g, red.b, red.b
            )
        );
        // 10/11/12 combined query.
        t.feed(b"\x1b]10;?;?;?\x07");
        assert_eq!(t.take_replies().len(), 3);
    }

    #[test]
    fn xtwinops_size_queries_reply_with_cell_metrics() {
        let mut t = Terminal::new(80, 24, 100);
        t.feed(b"\x1b[14t");
        assert!(t.take_size_request_replies(0, 0).is_empty());
        let replies = t.take_size_request_replies(8, 16);
        assert_eq!(replies, vec!["\x1b[4;384;640t"]);
        t.feed(b"\x1b[18t");
        assert_eq!(t.take_replies(), vec!["\x1b[8;24;80t"]);
    }

    #[test]
    fn synchronized_output_mode_tracks_2026_and_resets() {
        let mut t = Terminal::new(20, 3, 0);
        assert!(!t.synchronized_output());
        t.feed(b"\x1b[?2026h");
        assert!(t.synchronized_output());
        t.feed(b"\x1b[?2026l");
        assert!(!t.synchronized_output());
        t.feed(b"\x1b[?2026h");
        t.feed(b"\x1bc");
        assert!(!t.synchronized_output());
    }
}

#[cfg(test)]
mod dcs_query_tests {
    use super::*;

    fn xtgettcap_req(name: &str) -> String {
        format!("\x1bP+q{}\x1b\\", hex_encode_for_dcs(name.as_bytes()))
    }

    #[test]
    fn xtgettcap_reports_supported_and_unsupported_caps() {
        let mut t = Terminal::new(20, 5, 0);
        t.feed(xtgettcap_req("TN").as_bytes());
        let replies = t.take_replies();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            replies[0],
            format!(
                "\x1bP1+r544e={}\x1b\\",
                hex_encode_for_dcs(b"xterm-256color")
            )
        );
        t.feed(xtgettcap_req("ZZ").as_bytes());
        assert_eq!(t.take_replies(), vec!["\x1bP0+r5a5a\x1b\\"]);
        // Multiple requested caps produce one reply each; chunked across feeds.
        let req = format!(
            "\x1bP+q{};{}\x1b\\",
            hex_encode_for_dcs(b"Co"),
            hex_encode_for_dcs(b"RGB")
        );
        let bytes = req.as_bytes();
        t.feed(&bytes[..5]);
        t.feed(&bytes[5..]);
        let replies = t.take_replies();
        assert_eq!(replies.len(), 2);
        assert!(replies[0].contains("436f=323536"), "{:?}", replies[0]);
        assert!(replies[1].contains("524742=382f382f38"), "{:?}", replies[1]);
    }

    #[test]
    fn decrqss_reports_sgr_cursor_style_or_failure() {
        let mut t = Terminal::new(20, 5, 0);
        t.feed(b"\x1bP$qm\x1b\\");
        assert_eq!(t.take_replies(), vec!["\x1bP1$r0m\x1b\\"]);
        t.feed(b"\x1bP$q q\x1b\\");
        assert_eq!(t.take_replies(), vec!["\x1bP1$r2 q\x1b\\"]);
        t.feed(b"\x1bP$qzz\x1b\\");
        assert_eq!(t.take_replies(), vec!["\x1bP0$rzz\x1b\\"]);
    }

    #[test]
    fn xtwinops_cell_size_and_title_reports() {
        let mut t = Terminal::new(20, 5, 0);
        t.feed(b"\x1b[16t");
        assert!(t.take_cell_size_request_replies(0, 0).is_empty());
        assert_eq!(
            t.take_cell_size_request_replies(9, 17),
            vec!["\x1b[6;17;9t"]
        );
        t.feed(b"\x1b]2;My Title\x07");
        t.feed(b"\x1b[21t");
        assert_eq!(t.take_replies(), vec!["\x1b]lMy Title\x1b\\"]);
    }
}

#[cfg(test)]
mod osc133_selection_tests {
    use super::*;

    #[test]
    fn select_command_output_uses_anchored_range() {
        let mut t = Terminal::new(20, 5, 100);
        t.feed(b"\x1b]133;B\x07echo hi\r\n\x1b]133;C\x07hello\r\nworld\r\n\x1b]133;D;0\x07");
        let command = t.last_command().cloned().expect("command block");
        assert!(t.select_command_output(&command));
        let text = t.selection_text().unwrap_or_default();
        assert!(text.contains("hello"), "{text:?}");
        assert!(text.contains("world"), "{text:?}");
        let empty = CommandBlock {
            command: String::new(),
            prompt_line: None,
            output_start: 0,
            output_start_col: 0,
            output_end: Some(0),
            output_end_col: Some(0),
            exit_code: Some(0),
        };
        assert!(!t.select_command_output(&empty));
    }
}

#[cfg(test)]
mod robustness_tests {
    use super::*;

    #[test]
    fn oversized_osc_payload_is_bounded_and_terminal_recovers() {
        let mut t = Terminal::new(20, 3, 10);
        let mut payload = Vec::with_capacity(2_000_000);
        payload.extend_from_slice(b"\x1b]52;c;");
        payload.extend(std::iter::repeat_n(b'A', 1_900_000));
        payload.extend_from_slice(b"\x07hello");
        t.feed(&payload);
        assert_eq!(t.lines()[0], "hello");
        assert!(t.take_replies().is_empty());
    }

    #[test]
    fn large_scrollback_is_capped_and_snapshot_stays_sane() {
        let mut t = Terminal::new(80, 24, 1000);
        for i in 0..5000 {
            t.feed(format!("line {i}\r\n").as_bytes());
        }
        assert!(t.history_size() <= 1000);
        let snap = t.snapshot(&Palette::one_dark());
        assert_eq!(snap.rows, 24);
        assert_eq!(snap.cols, 80);
        assert_eq!(snap.cells.len(), 24 * 80);
    }

    #[test]
    fn oversized_dcs_and_apc_recovers_and_keeps_grid() {
        let mut t = Terminal::new(20, 3, 10);
        let mut payload = Vec::with_capacity(1_000_000);
        payload.extend_from_slice(b"\x1bP+q");
        payload.extend(std::iter::repeat_n(b'A', 900_000));
        payload.extend_from_slice(b"\x1b\\hello");
        t.feed(&payload);
        assert_eq!(t.lines()[0], "hello");
        // APC (kitty graphics prefix) must be ignored without corrupting input.
        let mut apc = Vec::with_capacity(200_000);
        apc.extend_from_slice(b"\x1b_G");
        apc.extend(std::iter::repeat_n(b'B', 150_000));
        apc.extend_from_slice(b"\x1b\\ok");
        t.feed(&apc);
        let snap = t.snapshot(&Palette::one_dark());
        assert_eq!((snap.rows, snap.cols, snap.cells.len()), (3, 20, 60));
    }

    #[test]
    fn partial_osc99_fragments_are_bounded_and_later_notifications_deliver() {
        let mut t = Terminal::new(20, 3, 10);
        for id in 0..(MAX_NOTIFICATION_PARTS + 8) {
            let seq = format!("\x1b]99;i={id}:d=0;title{id}\x07");
            t.feed(seq.as_bytes());
        }
        // The final fragment for the newest id still completes.
        let last = MAX_NOTIFICATION_PARTS + 7;
        let seq = format!("\x1b]99;i={last}:p=body;done\x1b\\");
        t.feed(seq.as_bytes());
        let notes = t.take_notifications();
        assert!(
            notes
                .iter()
                .any(|n| n.title == format!("title{last}") && n.body == "done")
        );

        // Huge payloads are truncated to the retained bounds.
        let huge_body = "x".repeat(MAX_NOTIFICATION_BODY_CHARS + 1000);
        t.feed(format!("\x1b]777;notify;Title;{huge_body}\x07").as_bytes());
        let notes = t.take_notifications();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].body.chars().count(), MAX_NOTIFICATION_BODY_CHARS);
    }

    #[test]
    fn oversized_uri_cwd_and_command_are_bounded() {
        let mut t = Terminal::new(80, 80, 100);
        let uri = "u".repeat(MAX_LINK_URI_BYTES + 10);
        t.feed(format!("\x1b]8;;{uri}\x07link\x1b]8;;\x07").as_bytes());
        assert!(t.hyperlinks().is_empty());

        let path = format!("/tmp/{}", "p".repeat(MAX_CWD_BYTES));
        t.feed(format!("\x1b]7;file://host{path}\x07").as_bytes());
        assert_eq!(t.cwd(), None);

        t.feed(b"\x1b]133;B\x07");
        let long = "c".repeat(MAX_COMMAND_CHARS + 500);
        t.feed(long.as_bytes());
        t.feed(b"\x1b]133;C\x07");
        assert_eq!(
            t.last_command().unwrap().command.chars().count(),
            MAX_COMMAND_CHARS
        );
    }

    #[test]
    fn scrollback_search_export_and_selection_handle_full_history() {
        let mut t = Terminal::new(80, 24, 10_000);
        for i in 0..12_000 {
            t.feed(format!("line{i:05} payload\r\n").as_bytes());
        }
        assert!(t.history_size() <= 10_000);
        let text = t.scrollback_text();
        assert!(text.contains("line11999"));
        assert!(!text.contains("line00000"));
        assert!(!t.search("line11999").is_empty());
        assert!(t.search("not-present-anywhere").is_empty());
        t.select_all();
        let selected = t.selection_text().unwrap_or_default();
        assert!(selected.contains("line11999"));
    }

    #[test]
    fn large_bracketed_paste_round_trips() {
        let mut t = Terminal::new(80, 24, 10);
        t.feed(b"\x1b[?2004h");
        let big = "paste-".repeat(200_000);
        let wrapped = t.prepare_paste(&big);
        assert!(wrapped.starts_with("\x1b[200~"));
        assert!(wrapped.ends_with("\x1b[201~"));
        assert_eq!(wrapped.len(), big.len() + 12);
        assert!(wrapped[6..6 + big.len()].starts_with("paste-"));
    }
}

#[cfg(test)]
mod scrollback_text_tests {
    use super::*;

    #[test]
    fn scrollback_text_includes_history_and_screen_but_not_overflow() {
        let mut t = Terminal::new(20, 3, 2);
        for i in 0..8 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        let text = t.scrollback_text();
        assert!(text.contains("line7"), "{text:?}");
        assert!(
            !text.contains("line0"),
            "scrollback cap respected: {text:?}"
        );
        assert!(text.ends_with('\n'));
        let mut empty = Terminal::new(10, 2, 0);
        assert_eq!(empty.scrollback_text(), "");
        empty.feed(b"   ");
        assert_eq!(empty.scrollback_text(), "");
    }

    #[test]
    fn restored_scrollback_is_above_a_clean_screen_and_strips_controls() {
        let mut t = Terminal::new(20, 3, 100);
        // Only SGR survives; OSC title/clear-screen injections are stripped.
        t.restore_scrollback(
            "old one\x1b[31m\x1b]0;pwned\x07\x1b[2J\nold two\nold three\n",
            100,
        );
        assert!(
            t.lines().iter().all(|line| line.is_empty()),
            "restored history must not occupy the visible screen: {:?}",
            t.lines()
        );
        assert_eq!(t.title(), None, "OSC injection must be stripped");
        assert!(t.history_size() >= 3);
        t.feed(b"new prompt$ ");
        let text = t.scrollback_text();
        assert!(text.contains("old one"), "{text:?}");
        assert!(!text.contains("pwned"), "{text:?}");
        assert!(text.contains("old two"), "{text:?}");
        assert!(text.contains("old three"), "{text:?}");
        assert!(text.contains("new prompt$"), "{text:?}");
        // Restoring again replaces nothing destructive; the old text is still
        // available in scrollback and lines are capped by max_lines.
        let mut capped = Terminal::new(20, 3, 2);
        capped.restore_scrollback("line1\nline2\nline3\nline4\n", 2);
        let text = capped.scrollback_text();
        assert!(!text.contains("line1"), "cap should drop oldest: {text:?}");
        assert!(text.contains("line3") && text.contains("line4"), "{text:?}");
    }

    #[test]
    fn styled_scrollback_round_trips_colours() {
        let palette = Palette::one_dark();
        let mut t = Terminal::new(40, 3, 100);
        t.feed(b"\x1b[32mgreen\x1b[0m \x1b[34mblue\x1b[0m \x1b[1;31mredbold\x1b[0m\r\n");
        let saved = t.scrollback_styled_text(&palette);
        assert!(saved.contains("\x1b["), "expected SGR in {saved:?}");
        assert!(
            saved.contains("green") && saved.contains("blue"),
            "{saved:?}"
        );

        let mut restored = Terminal::new(40, 3, 100);
        restored.restore_scrollback(&saved, 100);
        restored.feed(b"prompt");
        let history = restored.history_size();
        assert!(history >= 1);
        restored.scroll_to_offset(history);
        let snap = restored.snapshot(&palette);
        let row = snap.row_text(0);
        assert!(row.starts_with("green"), "row was {row:?}");
        let green = snap.cell(0, 0).unwrap();
        let blue = snap.cell(0, 6).unwrap();
        let red = snap.cell(0, 11).unwrap();
        assert_ne!(green.style.fg, palette.foreground);
        assert_ne!(blue.style.fg, palette.foreground);
        assert_ne!(green.style.fg, blue.style.fg);
        assert!(red.style.bold);
        assert!(restored.scrollback_text().contains("green blue redbold"));
    }
}

#[cfg(test)]
mod unicode_edge_tests {
    use super::*;

    #[test]
    fn emoji_zwj_flags_and_combining_do_not_corrupt_grid() {
        let mut t = Terminal::new(16, 3, 0);
        // Family ZWJ sequence, flag pair, combining acute, wide CJK.
        t.feed("👨‍👩‍👧‍👦 🇺🇸 e\u{301} 世界".as_bytes());
        let snap = t.snapshot(&Palette::one_dark());
        assert_eq!(snap.rows, 3);
        assert_eq!(snap.cols, 16);
        assert_eq!(snap.cells.len(), 48);
        let (row, col) = t.cursor();
        assert!(row < 3 && col <= 16, "cursor in bounds: {row},{col}");
        // Terminal must keep accepting input after complex graphemes.
        t.feed(b"\r\nnext");
        assert!(
            t.lines().iter().any(|line| line.contains("next")),
            "{:?}",
            t.lines()
        );
    }

    #[test]
    fn combining_marks_and_variation_selectors_are_preserved() {
        let mut t = Terminal::new(8, 2, 10);
        t.feed("e\u{301}x ❤\u{fe0f}".as_bytes());
        let p = Palette::one_dark();
        let snap = t.snapshot(&p);
        let first = snap.cell(0, 0).unwrap();
        assert_eq!(first.ch, 'e');
        assert_eq!(first.zero_width.as_deref(), Some("\u{301}"));
        assert_eq!(snap.cell(0, 1).unwrap().ch, 'x');
        assert_eq!(snap.row_text(0), "e\u{301}x ❤\u{fe0f}");
        assert_eq!(t.lines()[0], "e\u{301}x ❤\u{fe0f}");
        assert!(t.scrollback_text().contains("e\u{301}x ❤\u{fe0f}"));

        t.selection_start(0, 0);
        t.selection_update(0, 1);
        assert_eq!(t.selection_text().as_deref(), Some("e\u{301}x"));
    }
}

#[cfg(test)]
mod osc22_tests {
    use super::*;

    #[test]
    fn osc22_pointer_shape_sets_clears_and_resets() {
        let mut t = Terminal::new(10, 2, 0);
        assert_eq!(t.mouse_pointer(), None);
        t.feed(b"\x1b]22;pointer\x07");
        assert_eq!(t.mouse_pointer(), Some("pointer"));
        t.feed(b"\x1b]22;Crosshair\x1b\\");
        assert_eq!(t.mouse_pointer(), Some("crosshair"));
        t.feed(b"\x1b]22;default\x07");
        assert_eq!(t.mouse_pointer(), None);
        t.feed(b"\x1b]22;not-allowed\x07");
        assert_eq!(t.mouse_pointer(), Some("not-allowed"));
        t.feed(b"\x1bc");
        assert_eq!(t.mouse_pointer(), None);
        t.feed(b"\x1b]22;bad shape!\x07");
        assert_eq!(t.mouse_pointer(), None);
    }
}

#[cfg(test)]
mod decrqcra_decstr_tests {
    use super::*;

    #[test]
    fn decrqcra_reports_single_cell_and_rectangle_checksums() {
        let mut t = Terminal::new(10, 3, 0);
        t.feed(b"\x1b[2;3HX");
        let _ = t.take_replies();
        t.feed(b"\x1b[7;0;2;3;2;3*y");
        let replies = t.take_replies();
        assert_eq!(replies, vec!["\x1bP7!~FFA8\x1b\\"]);

        // Blank cell: sum 32, negated mod 65536 = 0xFFE0.
        t.feed(b"\x1b[8;0;1;1;1;1*y");
        assert_eq!(t.take_replies(), vec!["\x1bP8!~FFE0\x1b\\"]);
    }

    #[test]
    fn cursor_vertical_moves_stop_at_scroll_margins_or_screen_edges() {
        let mut t = Terminal::new(20, 10, 0);
        // Scroll region rows 3..=6 (1-based).
        t.feed(b"\x1b[3;6r");
        // Inside the region: CUU stops at row 3, CUD at row 6.
        t.feed(b"\x1b[5;5H\x1b[99A");
        assert_eq!(t.cursor(), (2, 4));
        t.feed(b"\x1b[5;5H\x1b[99B");
        assert_eq!(t.cursor(), (5, 4));
        // CNL/CPL clamp to margins and return to column 0.
        t.feed(b"\x1b[4;7H\x1b[99E");
        assert_eq!(t.cursor(), (5, 0));
        t.feed(b"\x1b[5;7H\x1b[99F");
        assert_eq!(t.cursor(), (2, 0));
        // Starting outside the region clamps to screen top/bottom.
        t.feed(b"\x1b[8;3H\x1b[99A");
        assert_eq!(t.cursor(), (0, 2));
        t.feed(b"\x1b[2;3H\x1b[99B");
        assert_eq!(t.cursor(), (9, 2));
        // Default DECSTBM resets the margins.
        t.feed(b"\x1b[r\x1b[5;5H\x1b[99A");
        assert_eq!(t.cursor(), (0, 4));
    }

    #[test]
    fn decaln_fills_screen_homes_cursor_and_clears_margins() {
        let mut t = Terminal::new(12, 8, 0);
        t.feed(b"\x1b[3;6r\x1b[?6h\x1b[7;4H");
        t.feed(b"\x1b#8");
        assert_eq!(t.cursor(), (0, 0));
        assert_eq!(t.lines()[0], "EEEEEEEEEEEE");
        // Old scroll region and origin mode are gone: moves hit screen edges.
        t.feed(b"\x1b[4;2H\x1b[2A");
        assert_eq!(t.cursor(), (1, 1));
        t.feed(b"\x1b[7;2H\x1b[2B");
        assert_eq!(t.cursor(), (7, 1));
    }

    #[test]
    fn decstr_soft_resets_modes_margins_origin_and_autowrap() {
        let mut t = Terminal::new(20, 6, 0);
        t.feed(b"\x1b[2;4r\x1b[?6h\x1b[?7l\x1b[?25l\x1b[4h\x1b]22;pointer\x07");
        assert!(!t.mouse_pointer().is_none());
        t.feed(b"\x1b[!p");
        assert_eq!(t.mouse_pointer(), None);
        assert!(t.cursor_visible());
        // Origin mode reset: absolute CUP(1,1) lands on the top row and writing
        // wraps normally again under autowrap.
        t.feed(b"\x1b[1;1Habc");
        assert_eq!(t.cursor(), (0, 3));
        t.feed(b"\x1b[?6$p");
        let replies = t.take_replies();
        assert!(replies.iter().any(|r| r.contains("?6;2$y")), "{replies:?}");
        t.feed(b"\x1b[?7$p");
        assert!(t.take_replies().iter().any(|r| r.contains("?7;1$y")));
    }
}

#[cfg(test)]
mod contrast_tests {
    use super::*;

    #[test]
    fn contrast_ratio_matches_wcag_extremes() {
        let white = Rgb::new(255, 255, 255);
        let black = Rgb::new(0, 0, 0);
        assert!((contrast_ratio(white, black) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(white, white) - 1.0).abs() < 0.001);
    }

    #[test]
    fn minimum_contrast_adjusts_low_contrast_cells_only() {
        let mut t = Terminal::new(8, 2, 0);
        let mut palette = Palette::one_dark();
        palette.background = Rgb::new(0x28, 0x2c, 0x34);
        palette.foreground = Rgb::new(0x2b, 0x2f, 0x37);
        t.set_palette(palette);
        t.feed(b"X");
        let off = t.snapshot(&palette).cell(0, 0).unwrap().style;
        assert!(contrast_ratio(off.fg, off.bg) < 1.5);

        t.set_min_contrast(7.0);
        let adjusted = t.snapshot(&palette).cell(0, 0).unwrap().style;
        assert!(
            contrast_ratio(adjusted.fg, adjusted.bg) >= 7.0,
            "ratio {}",
            contrast_ratio(adjusted.fg, adjusted.bg)
        );
        // A high-contrast cell is left untouched.
        palette.background = Rgb::new(0, 0, 0);
        palette.foreground = Rgb::new(255, 255, 255);
        t.set_palette(palette);
        let strong = t.snapshot(&palette).cell(0, 0).unwrap().style;
        assert_eq!(strong.fg, Rgb::new(255, 255, 255));
    }
}

#[cfg(test)]
mod select_range_tests {
    use super::*;

    #[test]
    fn select_range_works_in_either_order_and_across_rows() {
        let mut t = Terminal::new(20, 3, 0);
        t.feed(b"hello world\r\nsecond line");
        t.select_range((1, 5), (0, 6));
        assert_eq!(t.selection_text().as_deref(), Some("world\nsecond"));
        assert_eq!(t.selection_bounds(), Some(((0, 6), (1, 5))));
    }
}

#[cfg(test)]
mod osc1337_tests {
    use super::*;

    fn osc(rest: &str) -> String {
        format!("\x1b]1337;{rest}\x07")
    }

    #[test]
    fn user_vars_badge_cwd_and_attention_round_trip_and_reset() {
        let mut t = Terminal::new(20, 4, 10);
        let foo = base64_encode(b"alpha");
        let bar = base64_encode(b"beta");
        t.feed(osc(&format!("SetUserVar=foo={foo}")).as_bytes());
        t.feed(osc(&format!("SetUserVar=foo={bar}")).as_bytes());
        assert_eq!(t.user_var("foo"), Some("beta"));
        assert_eq!(t.user_vars().len(), 1);

        let badge = base64_encode(br"dev \(session.userVar.foo)");
        t.feed(osc(&format!("SetBadgeFormat={badge}")).as_bytes());
        assert_eq!(t.badge().as_deref(), Some("dev beta"));

        t.feed(osc("CurrentDir=/tmp/project").as_bytes());
        assert_eq!(t.cwd(), Some("/tmp/project"));
        t.feed(osc("RequestAttention=yes").as_bytes());
        assert!(t.take_attention_request());
        assert!(!t.take_attention_request());

        // Invalid base64 and empty badge clear/ignore cleanly.
        t.feed(osc("SetBadgeFormat=!!!not-base64!!!").as_bytes());
        assert_eq!(t.badge().as_deref(), Some("dev beta"));
        let empty = base64_encode(b"");
        t.feed(osc(&format!("SetBadgeFormat={empty}")).as_bytes());
        assert_eq!(t.badge(), None);

        t.feed(osc("RequestAttention=yes").as_bytes());
        t.reset();
        assert_eq!(t.badge(), None);
        assert!(t.user_vars().is_empty());
        assert!(!t.take_attention_request());
    }
}

#[cfg(test)]
mod osc66_tests {
    use super::*;

    fn osc66(meta: &str, text: &str) -> String {
        format!("\x1b]66;{meta};{text}\x07")
    }

    #[test]
    fn osc66_records_scaled_blocks_and_advances_cursor() {
        let mut t = Terminal::new(20, 4, 10);
        t.feed(osc66("s=2", "abc").as_bytes());
        assert_eq!(t.cursor(), (0, 6));
        let snap = t.snapshot(&Palette::one_dark());
        assert_eq!(snap.sized_text.len(), 1);
        let block = &snap.sized_text[0];
        assert_eq!((block.row, block.col, block.cols, block.rows), (0, 0, 6, 2));
        assert_eq!(block.text, "abc");
        assert!((block.scale - 2.0).abs() < 0.001);
        assert_eq!(snap.cell(0, 0).unwrap().ch, ' ');
        assert_eq!(t.lines()[0], "abc");

        // Fractional scaling and explicit width.
        let mut f = Terminal::new(20, 4, 10);
        f.feed(osc66("n=1:d=2:w=1", "Half").as_bytes());
        assert_eq!(f.cursor(), (0, 1));
        let block = &f.snapshot(&Palette::one_dark()).sized_text[0];
        assert_eq!((block.cols, block.rows), (1, 1));
        assert!((block.scale - 0.5).abs() < 0.001);

        // Empty/invalid sequences are ignored; reset clears blocks.
        t.feed(osc66("s=9", "bad").as_bytes());
        t.feed(osc66("s=2", "").as_bytes());
        assert_eq!(t.snapshot(&Palette::one_dark()).sized_text.len(), 1);
        t.reset();
        assert!(t.snapshot(&Palette::one_dark()).sized_text.is_empty());
    }
}

#[cfg(test)]
mod grapheme_mode_tests {
    use super::*;

    #[test]
    fn mode_2027_toggles_and_resets() {
        let mut t = Terminal::new(10, 2, 0);
        assert!(!t.grapheme_clustering());
        t.feed(b"\x1b[?2027h");
        assert!(t.grapheme_clustering());
        t.feed(b"\x1b[?2027l");
        assert!(!t.grapheme_clustering());
        t.feed(b"\x1b[?2027h");
        t.reset();
        assert!(!t.grapheme_clustering());
        t.feed(b"\x1b[?2027h");
        t.feed(b"\x1b[!p");
        assert!(!t.grapheme_clustering());
    }

    #[test]
    fn emoji_clusters_become_single_wide_cells() {
        let mut t = Terminal::new(20, 4, 0);
        t.feed(b"\x1b[?2027h");
        t.feed("\u{1F44D}\u{1F3FD}".as_bytes()); // 👍🏽
        assert_eq!(t.cursor(), (0, 2));
        let snap = t.snapshot(&Palette::one_dark());
        let cell = snap.cell(0, 0).unwrap();
        assert_eq!(cell.ch, '\u{1F44D}');
        assert_eq!(cell.zero_width.as_deref(), Some("\u{1F3FD}"));
        assert!(snap.cell(0, 1).unwrap().ch == ' ');
        assert_eq!(t.lines()[0], "\u{1F44D}\u{1F3FD}");

        let mut flag = Terminal::new(20, 4, 0);
        flag.feed(b"\x1b[?2027h");
        flag.feed("\u{1F1FA}\u{1F1F8}".as_bytes()); // 🇺🇸
        assert_eq!(flag.cursor(), (0, 2));
        let snap = flag.snapshot(&Palette::one_dark());
        assert_eq!(snap.cell(0, 0).unwrap().ch, '\u{1F1FA}');
        assert_eq!(
            snap.cell(0, 0).unwrap().zero_width.as_deref(),
            Some("\u{1F1F8}")
        );

        let mut family = Terminal::new(20, 4, 0);
        family.feed(b"\x1b[?2027h");
        family.feed("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}".as_bytes());
        assert_eq!(family.cursor(), (0, 2));
        let snap = family.snapshot(&Palette::one_dark());
        assert_eq!(snap.cell(0, 0).unwrap().ch, '\u{1F468}');
        assert!(
            snap.cell(0, 0)
                .unwrap()
                .zero_width
                .as_deref()
                .unwrap()
                .starts_with("\u{200D}\u{1F469}")
        );
    }

    #[test]
    fn variation_selector_promotes_cluster_to_wide_and_ascii_stays_fast() {
        let mut t = Terminal::new(20, 4, 0);
        t.feed(b"\x1b[?2027h");
        t.feed("\u{2764}\u{FE0F}".as_bytes()); // ❤️
        assert_eq!(t.cursor(), (0, 2));
        let snap = t.snapshot(&Palette::one_dark());
        assert_eq!(snap.cell(0, 0).unwrap().ch, '\u{2764}');
        assert_eq!(
            snap.cell(0, 0).unwrap().zero_width.as_deref(),
            Some("\u{FE0F}")
        );

        let mut ascii = Terminal::new(20, 4, 0);
        ascii.feed(b"\x1b[?2027h");
        ascii.feed(b"hello world");
        assert_eq!(ascii.cursor(), (0, 11));
        assert_eq!(ascii.lines()[0], "hello world");
    }

    #[test]
    fn combining_and_utf8_split_preserved_in_cluster_mode() {
        let mut t = Terminal::new(20, 4, 0);
        t.feed(b"\x1b[?2027h");
        t.feed(b"e\xcc\x81x");
        assert_eq!(t.cursor(), (0, 2));
        let snap = t.snapshot(&Palette::one_dark());
        assert_eq!(
            snap.cell(0, 0).unwrap().zero_width.as_deref(),
            Some("\u{301}")
        );
        assert_eq!(t.lines()[0], "e\u{301}x");

        // UTF-8 split across chunks while clustering.
        let mut split = Terminal::new(20, 4, 0);
        split.feed(b"\x1b[?2027h");
        split.feed(&[0xF0, 0x9F]);
        split.feed(&[0x91, 0x8D, 0xCC, 0x81]); // split 👍 + combining acute
        assert_eq!(split.cursor(), (0, 2));
        let snap = split.snapshot(&Palette::one_dark());
        assert_eq!(snap.cell(0, 0).unwrap().ch, '\u{1F44D}');
        assert_eq!(
            snap.cell(0, 0).unwrap().zero_width.as_deref(),
            Some("\u{301}")
        );
    }
}
