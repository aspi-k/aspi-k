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

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::CursorShape as AnsiCursorShape;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor};

/// Default scrollback, in lines. 10k is the usual "you will never miss it, and it
/// costs `10k * cols * sizeof(Cell)`" tradeoff — roughly 16 MB at 200 columns.
pub const DEFAULT_SCROLLBACK: usize = 10_000;

/// Receives the emulator's out-of-band events.
///
/// `VoidListener` dropped all of them, which meant:
/// - the window title (OSC 0/2) never reached us, and
/// - `PtyWrite` replies were lost, so a program asking the terminal a question
///   (`CSI 6 n` for the cursor position, `CSI c` for device attributes) waited
///   forever for an answer that was never sent.
#[derive(Clone, Debug, Default)]
struct Listener {
    title: Arc<Mutex<Option<String>>>,
    replies: Arc<Mutex<Vec<String>>>,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StyledCell {
    pub ch: char,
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

/// Where the cursor sits, in cells from the top-left of the visible screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub shape: CursorShape,
    /// False when the application hid the cursor (DECTCEM) or asked for `Hidden`.
    pub visible: bool,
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub cols: usize,
    pub rows: usize,
    /// Selected range in viewport coordinates, `(start, end)` inclusive.
    pub selection: Option<((usize, usize), (usize, usize))>,
    /// Row-major, `rows * cols` cells.
    pub cells: Vec<StyledCell>,
    /// OSC 8 hyperlink spans visible in the viewport.
    pub links: Vec<LinkSpan>,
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
            s.push(self.cell(row, col).map_or(' ', |c| c.ch));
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
    open_link: Option<(String, (i32, usize))>,
    links: Vec<Hyperlink>,
    prompts: Vec<i32>,
    last_exit: Option<i32>,
    cwd: Option<String>,
    progress: Option<Progress>,
}

/// OSC 9;4 terminal progress: `state` 1 = normal, 2 = error, 3 = indeterminate,
/// 4 = paused; `value` is 0..=100 when the program sent one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub state: u8,
    pub value: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OscState {
    Ground,
    Esc,
    Osc,
    OscEsc,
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
            open_link: None,
            links: Vec::new(),
            prompts: Vec::new(),
            last_exit: None,
            cwd: None,
            progress: None,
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
            if self.osc_state == OscState::Ground {
                let start = i;
                while i < bytes.len() && bytes[i] != 0x1b {
                    i += 1;
                }
                if i > start {
                    self.processor.advance(&mut self.term, &bytes[start..i]);
                }
                if i < bytes.len() {
                    self.processor.advance(&mut self.term, &bytes[i..i + 1]);
                    self.osc_state = OscState::Esc;
                    i += 1;
                }
            } else {
                self.processor.advance(&mut self.term, &bytes[i..i + 1]);
                self.scan_osc_byte(bytes[i]);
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
                } else if b != 0x1b {
                    self.osc_state = OscState::Ground;
                }
            }
            OscState::Osc => {
                if b == 0x07 {
                    self.finish_osc();
                } else if b == 0x1b {
                    self.osc_state = OscState::OscEsc;
                } else if self.osc_buf.len() < 8192 {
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
                    if self.osc_buf.len() + 2 < 8192 {
                        self.osc_buf.push(0x1b);
                        self.osc_buf.push(b);
                    }
                    self.osc_state = OscState::Osc;
                }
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
            if !uri.is_empty() {
                self.open_link = Some((uri.to_string(), cursor));
            }
        } else if payload.starts_with("7;") {
            if let Some(path) = decode_osc7(&payload) {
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
        } else if let Some(rest) = payload.strip_prefix("133;") {
            if rest.starts_with('A') {
                self.prompts.push(cursor.0);
                if self.prompts.len() > 4096 {
                    self.prompts.remove(0);
                }
            } else if let Some(code) = rest.strip_prefix("D;") {
                self.last_exit = code.trim().parse().ok();
            } else if rest == "D" {
                self.last_exit = None;
            }
        }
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
            lines.last_mut().expect("line exists").push(indexed.cell.c);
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
                style: Style::plain(palette),
            },
        );

        Snapshot {
            cols: self.cols,
            rows: self.rows,
            selection: self.selection_bounds(),
            cells,
            links: self.visible_links(),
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

        let ch = if flags.contains(Flags::HIDDEN) || flags.contains(Flags::WIDE_CHAR_SPACER) {
            ' '
        } else {
            cell.c
        };

        StyledCell {
            ch,
            style: Style {
                fg,
                bg,
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                underline: flags.contains(Flags::UNDERLINE),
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
        self.listener
            .replies
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }

    /// Find every occurrence of `query` in the buffer, scrollback included.
    ///
    /// Case-insensitive substring match against each line's text with trailing
    /// blanks trimmed. Matches do not span line breaks — that would need reflow-aware
    /// search and is not what a terminal user expects from `Ctrl+F` on a command.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<SearchMatch> {
        let needle = query.to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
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
            let lowered = text.to_lowercase();
            let mut from = 0;
            while let Some(pos) = lowered[from..].find(&needle) {
                // Byte offsets in the lowercased string are not cell offsets; count
                // characters from the start of the line instead.
                let byte_index = from + pos;
                let col = lowered[..byte_index].chars().count();
                matches.push(SearchMatch {
                    line,
                    col,
                    len: needle.chars().count(),
                });
                from = byte_index + needle.len();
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

/// `file://host/path` -> percent-decoded `/path`.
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
    String::from_utf8(out).ok()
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
