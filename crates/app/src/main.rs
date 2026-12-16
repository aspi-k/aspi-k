// SPDX-License-Identifier: AGPL-3.0-or-later

//! aspi-k — a GPU-accelerated terminal emulator built on GPUI.
//!
//! Milestone M2: a window with a tab strip. Each [`Tab`] owns one pty, one emulator
//! and one snapshot; `TerminalApp` owns the tabs, which one is active, and the
//! window chrome.
//!
//! # Threading and repaint model
//!
//! The pty reader runs on its own thread and pushes chunks into an `mpsc` channel.
//! One task on the app's background executor ticks every [`POLL_INTERVAL`], drains
//! every tab, resizes and blinks the active one, and calls `cx.notify()` at most
//! once per tick — never once per byte (invariant I2). Bounded per tick (I7), so a
//! firehose producer cannot starve the renderer.
//!
//! # Diagnostics
//!
//! - `ASPI_STATS=1` — per-frame paint/shaping cost and grid geometry
//! - `ASPI_FONTS=1` — fonts GPUI can actually see
//! - `ASPI_RESIZE_TEST=1` — resize the window from code and log the reflow

#![forbid(unsafe_code)]

mod session;
mod split;

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use aspi_k_config::Config;
use aspi_k_pty::{Exit, Pty, PtyConfig, default_shell};
use aspi_k_view::{LayoutWatcher, ShapedCache, TerminalView};
use aspi_k_vt::{MouseReporting, Palette, SearchMatch, Snapshot, Terminal};
use gpui::{
    App, Bounds, Context, CursorStyle, Decorations, ElementInputHandler, EntityInputHandler,
    FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render,
    ResizeEdge, SharedString, UTF16Selection, Window, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowOptions, canvas, div, prelude::*, px, rgb, size,
};
use gpui_platform::application;

/// Background, the same near-black most terminal themes settle on.
const BG: u32 = 0x000b_0f14;
/// Muted text for the tab strip.
const DIM: u32 = 0x006b_7a8f;
/// Active tab background.
const TAB_ACTIVE: u32 = 0x0019_212c;
/// Inactive tab background.
const TAB_IDLE: u32 = 0x0010_1620;
/// Monospace family. M3 replaces this with a user-configured font + fallback chain.
const FONT: &str = "DejaVu Sans Mono";

/// How often we drain pty channels. One frame at 120 Hz is 8.3 ms.
const POLL_INTERVAL: Duration = Duration::from_millis(8);

/// Width of the client-side decoration shadow inset, in pixels.
const SHADOW_INSET: f32 = 8.0;

/// Thickness of the border band that shows a resize cursor and starts a resize.
const RESIZE_BAND: f32 = SHADOW_INSET + 6.0;

/// Upper bound on how much pty output one tick consumes per tab (invariant I7).
const MAX_CHUNKS_PER_TICK: usize = 64;
const MAX_BYTES_PER_TICK: usize = 256 * 1024;

/// Grid size used for the very first frame, before layout has been measured.
const COLS: u16 = 100;
const ROWS: u16 = 30;

fn stats_enabled() -> bool {
    std::env::var_os("ASPI_STATS").is_some()
}

/// Longest tab title we will show, in characters. The parser caps an OSC string at
/// 1024 bytes (vte's `MAX_OSC_RAW`); a tab strip cannot.
const TITLE_MAX_CHARS: usize = 28;

/// Make an application-supplied title safe to show in a tab.
///
/// The title comes from the child process (OSC 0/2), so it is untrusted: it can
/// contain control characters, newlines, or be long enough to blow the tab strip
/// apart. Newlines and other control characters collapse to a single space, runs of
/// whitespace collapse, and the result is clamped to [`TITLE_MAX_CHARS`] with an
/// ellipsis.
fn display_title(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= TITLE_MAX_CHARS {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(TITLE_MAX_CHARS - 1).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------------------
// Tab — one terminal
// ---------------------------------------------------------------------------

/// One terminal: a pty, an emulator, the snapshot the renderer reads, and the
/// per-tab caches.
struct Pane {
    /// `None` once the child exits; kept so the tab survives the shell.
    pty: Option<Pty>,
    rx: Receiver<Vec<u8>>,
    term: Terminal,
    /// Grid snapshot, rebuilt only when the terminal changes (rule R5).
    snapshot: Arc<Snapshot>,
    layout: LayoutWatcher,
    cache: ShapedCache,
    exit: Option<Exit>,
    shell: String,
    /// Title shown in the tab strip: the application's OSC 0/2 title when set,
    /// otherwise the shell's name.
    display_title: String,
    cursor_on: bool,
    last_blink: Instant,
    /// Profile this pane was spawned with, for session restore.
    profile: Option<String>,
    /// Working directory requested at spawn (profile cwd or restored cwd).
    spawn_cwd: Option<std::path::PathBuf>,
}

impl Pane {
    fn spawn(palette: &Palette, config: &Config, profile_name: Option<&str>) -> Self {
        Self::spawn_at(palette, config, profile_name, None)
    }

    fn spawn_at(
        palette: &Palette,
        config: &Config,
        profile_name: Option<&str>,
        cwd: Option<&std::path::Path>,
    ) -> Self {
        let profile = aspi_k_config::profile_named(config, profile_name);
        let shell = profile
            .shell
            .as_ref()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(default_shell);
        let shell_name = shell.display().to_string();

        let mut pty_config = PtyConfig::new(shell_name.clone());
        for arg in &profile.args {
            pty_config = pty_config.with_arg(arg.clone());
        }
        // A restored cwd wins over the profile's, but only if it still exists.
        let spawn_cwd = cwd
            .filter(|path| path.is_dir())
            .map(std::path::Path::to_path_buf)
            .or_else(|| profile.resolved_cwd());
        if let Some(cwd) = &spawn_cwd {
            pty_config = pty_config.with_cwd(cwd.clone());
        }
        for (key, value) in &profile.env {
            pty_config = pty_config.with_env(key.clone(), value.clone());
        }

        let (pty, rx) = match Pty::spawn(&pty_config) {
            Ok(mut pty) => match pty.spawn_reader() {
                Ok(rx) => (Some(pty), rx),
                Err(err) => {
                    eprintln!("aspi-k: could not start pty reader: {err:#}");
                    let (_tx, rx) = std::sync::mpsc::channel();
                    (Some(pty), rx)
                }
            },
            Err(err) => {
                eprintln!("aspi-k: could not spawn {shell_name}: {err:#}");
                let (_tx, rx) = std::sync::mpsc::channel();
                (None, rx)
            }
        };

        let term = Terminal::new(COLS, ROWS, config.scrollback);
        let snapshot = Arc::new(term.snapshot(palette));

        let display_title = display_title(shell_name.rsplit('/').next().unwrap_or(&shell_name));

        Self {
            pty,
            rx,
            term,
            snapshot,
            layout: LayoutWatcher::new(),
            cache: ShapedCache::new(),
            exit: None,
            shell: shell_name,
            display_title,
            cursor_on: true,
            last_blink: Instant::now(),
            profile: profile_name.map(str::to_string),
            spawn_cwd,
        }
    }

    /// Where the shell is now: OSC 7 report, then `/proc/<pid>/cwd` on Linux,
    /// then the spawn cwd.
    fn current_cwd(&self) -> Option<String> {
        if let Some(cwd) = self.term.cwd() {
            return Some(cwd.to_string());
        }
        #[cfg(target_os = "linux")]
        if let Some(pid) = self.pty.as_ref().and_then(Pty::pid)
            && let Ok(cwd) = std::fs::read_link(format!("/proc/{pid}/cwd"))
        {
            return cwd.to_str().map(str::to_string);
        }
        self.spawn_cwd
            .as_ref()
            .and_then(|path| path.to_str().map(str::to_string))
    }

    /// If `position` is on this pane's scrollbar, the display offset it maps to.
    fn scrollbar_offset_at(&self, position: gpui::Point<gpui::Pixels>) -> Option<usize> {
        let history = self.term.history_size();
        if history == 0 {
            return None;
        }
        let g = self.layout.geometry()?;
        let x = f32::from(position.x);
        let y = f32::from(position.y);
        let right = g.origin_x + g.width;
        if x < right - 10.0 || x > right + 1.0 {
            return None;
        }
        if y < g.origin_y || y > g.origin_y + g.height || g.height <= 0.0 {
            return None;
        }
        let total = (g.rows + history) as f32;
        let thumb_h = (g.height * g.rows as f32 / total).max(16.0);
        if g.height - thumb_h <= 0.0 {
            return None;
        }
        let frac = ((y - g.origin_y) / g.height).clamp(0.0, 1.0);
        Some((history as f32 * (1.0 - frac)).round() as usize)
    }

    fn title(&self) -> String {
        self.display_title.clone()
    }

    /// Re-read the title the application set (OSC 0/2). Returns true if it changed.
    fn sync_title(&mut self) -> bool {
        let next = display_title(&self.term.title().unwrap_or_else(|| {
            self.shell
                .rsplit('/')
                .next()
                .unwrap_or(&self.shell)
                .to_string()
        }));
        if next == self.display_title {
            return false;
        }
        if stats_enabled() {
            eprintln!("aspi-k title: -> {next:?}");
        }
        self.display_title = next;
        true
    }

    /// Pull everything currently buffered out of the pty channel.
    /// Returns `(alive, changed)`.
    fn drain(&mut self, palette: &Palette) -> (bool, bool) {
        let mut got_data = false;
        let mut chunks = 0_usize;
        let mut bytes = 0_usize;

        loop {
            match self.rx.try_recv() {
                Ok(chunk) => {
                    bytes += chunk.len();
                    chunks += 1;
                    self.term.feed(&chunk);
                    got_data = true;
                    if chunks >= MAX_CHUNKS_PER_TICK || bytes >= MAX_BYTES_PER_TICK {
                        break;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if self.exit.is_none() {
                        self.exit = self.pty.as_mut().and_then(|p| p.try_wait().ok().flatten());
                    }
                    self.pty = None;
                    if got_data {
                        self.refresh(palette);
                    }
                    let title_changed = self.sync_title();
                    return (false, got_data || title_changed);
                }
            }
        }

        if got_data {
            self.refresh(palette);
        }

        // The emulator answers some queries by queueing bytes for the child (cursor
        // position, device attributes). Forward them; otherwise the asking program
        // waits forever.
        let replies = self.term.take_replies();
        for reply in replies {
            self.write(reply.as_bytes());
        }

        let title_changed = self.sync_title();
        (true, got_data || title_changed)
    }

    /// Apply a grid size published by the view element: resize the emulator and the
    /// pty, so full-screen programs get the right `SIGWINCH`. Returns true if it did.
    fn sync_grid(&mut self, palette: &Palette) -> bool {
        let Some((cols, rows)) = self.layout.take() else {
            return false;
        };
        let cols = cols.clamp(1, usize::from(u16::MAX)) as u16;
        let rows = rows.clamp(1, usize::from(u16::MAX)) as u16;
        if usize::from(cols) == self.term.cols() && usize::from(rows) == self.term.rows() {
            return false;
        }
        if stats_enabled() {
            eprintln!(
                "aspi-k: resize {}x{} -> {cols}x{rows}",
                self.term.cols(),
                self.term.rows()
            );
        }
        self.term.resize(cols, rows);
        if let Some(pty) = self.pty.as_ref()
            && let Err(err) = pty.resize(cols, rows)
        {
            eprintln!("aspi-k: pty resize failed: {err:#}");
        }
        self.refresh(palette);
        true
    }

    fn blink(&mut self) -> bool {
        if self.last_blink.elapsed() >= Duration::from_millis(530) {
            self.last_blink = Instant::now();
            self.cursor_on = !self.cursor_on;
            return true;
        }
        false
    }

    fn refresh(&mut self, palette: &Palette) {
        self.snapshot = Arc::new(self.term.snapshot(palette));
    }

    fn cell_at(&self, position: gpui::Point<gpui::Pixels>) -> Option<(usize, usize)> {
        self.layout
            .geometry()?
            .cell_at(f32::from(position.x), f32::from(position.y))
    }

    /// Send a mouse event to the application if it asked for mouse reporting.
    fn report_mouse(&mut self, row: usize, col: usize, button: u8, press: bool) -> bool {
        if self.term.mouse_reporting() == MouseReporting::Off {
            return false;
        }
        let sgr = self.term.sgr_mouse();
        let seq = if sgr {
            let final_byte = if press { 'M' } else { 'm' };
            format!("\x1b[<{button};{};{}{final_byte}", col + 1, row + 1)
        } else {
            let cb = if press { button } else { 3 } + 32;
            format!(
                "\x1b[M{}{}{}",
                char::from_u32(u32::from(cb)).unwrap_or('\u{7f}'),
                char::from_u32(32 + (col + 1).min(223) as u32).unwrap_or('\u{7f}'),
                char::from_u32(32 + (row + 1).min(223) as u32).unwrap_or('\u{7f}')
            )
        };
        if stats_enabled() {
            eprintln!("aspi-k mouse: {seq:?}");
        }
        if let Some(pty) = self.pty.as_mut() {
            let _ = pty.write(seq.as_bytes());
        }
        true
    }

    fn write(&mut self, bytes: &[u8]) {
        if let Some(pty) = self.pty.as_mut()
            && let Err(err) = pty.write(bytes)
        {
            eprintln!("aspi-k: write to pty failed: {err}");
        }
    }

    fn copy_selection(&mut self, cx: &mut Context<TerminalApp>) {
        if let Some(text) = self.term.selection_text() {
            if stats_enabled() {
                eprintln!("aspi-k copy: {} chars", text.chars().count());
            }
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
    }
}

/// State of the incremental search box.
/// Command palette state: query text and highlighted row.
struct PaletteState {
    query: String,
    selected: usize,
}

/// One command palette entry.
#[derive(Clone)]
enum Command {
    NewWindow,
    SaveProfile,
    SaveLayout,
    LoadLayout(String),
    DefaultLayout(Option<String>),
    Tab(usize),
    Profile(Option<String>),
    Split(split::Direction),
    ClosePane,
    Theme(String),
    Settings,
}

/// An in-progress drag of a split divider.
struct DividerDrag {
    tab: usize,
    /// Path from the tab root to the split whose ratio is being dragged.
    path: Vec<bool>,
    direction: split::Direction,
    /// Pointer coordinate along the drag axis when the drag started.
    start: f32,
    start_ratio: f32,
    /// Full size in pixels of the split along that axis.
    span: f32,
}

struct SearchState {
    query: String,
    matches: Vec<SearchMatch>,
    current: usize,
}

/// A tab: a tree of panes, one of which has focus.
struct Tab {
    panes: std::collections::BTreeMap<usize, Pane>,
    tree: split::SplitTree,
    focused: usize,
}

impl Tab {
    fn new(palette: &Palette, config: &Config) -> Self {
        Self::new_with_profile(palette, config, None)
    }

    fn new_with_profile(palette: &Palette, config: &Config, profile: Option<&str>) -> Self {
        let mut panes = std::collections::BTreeMap::new();
        panes.insert(0, Pane::spawn(palette, config, profile));
        Self {
            panes,
            tree: split::SplitTree::new(),
            focused: 0,
        }
    }

    /// Rebuild a tab from a saved session node; pane ids are assigned in order.
    fn from_session(palette: &Palette, config: &Config, node: &session::SessionNode) -> Self {
        let mut panes = std::collections::BTreeMap::new();
        let mut next_id = 0;
        let root = Self::build_session_node(node, palette, config, &mut panes, &mut next_id);
        let tree = split::SplitTree::from_root(root);
        let focused = tree.leaves().first().copied().unwrap_or(0);
        Self {
            panes,
            tree,
            focused,
        }
    }

    fn build_session_node(
        node: &session::SessionNode,
        palette: &Palette,
        config: &Config,
        panes: &mut std::collections::BTreeMap<usize, Pane>,
        next_id: &mut usize,
    ) -> split::Node {
        match node {
            session::SessionNode::Leaf { profile, cwd } => {
                let id = *next_id;
                *next_id += 1;
                let pane = Pane::spawn_at(
                    palette,
                    config,
                    profile.as_deref(),
                    cwd.as_deref().map(std::path::Path::new),
                );
                panes.insert(id, pane);
                split::Node::Leaf(id)
            }
            session::SessionNode::Split {
                direction,
                ratio,
                first,
                second,
            } => split::Node::Split {
                direction: *direction,
                ratio: *ratio,
                first: Box::new(Self::build_session_node(
                    first, palette, config, panes, next_id,
                )),
                second: Box::new(Self::build_session_node(
                    second, palette, config, panes, next_id,
                )),
            },
        }
    }

    /// This tab as a session node, with each pane's live cwd.
    fn session_node(&self) -> session::SessionNode {
        Self::node_to_session(self.tree.root(), &self.panes)
    }

    fn node_to_session(
        node: &split::Node,
        panes: &std::collections::BTreeMap<usize, Pane>,
    ) -> session::SessionNode {
        match node {
            split::Node::Leaf(id) => {
                let pane = &panes[id];
                session::SessionNode::Leaf {
                    profile: pane.profile.clone(),
                    cwd: pane.current_cwd(),
                }
            }
            split::Node::Split {
                direction,
                ratio,
                first,
                second,
            } => session::SessionNode::Split {
                direction: *direction,
                ratio: *ratio,
                first: Box::new(Self::node_to_session(first, panes)),
                second: Box::new(Self::node_to_session(second, panes)),
            },
        }
    }

    fn pane(&self, id: usize) -> &Pane {
        self.panes
            .get(&id)
            .expect("pane id from tree is always live")
    }

    fn pane_mut(&mut self, id: usize) -> &mut Pane {
        self.panes
            .get_mut(&id)
            .expect("pane id from tree is always live")
    }

    fn focused(&self) -> &Pane {
        self.pane(self.focused)
    }

    fn focused_mut(&mut self) -> &mut Pane {
        let id = self.focused;
        self.pane_mut(id)
    }

    fn title(&self) -> String {
        self.focused().title()
    }

    /// Split the focused pane. Returns the new pane id.
    fn split(
        &mut self,
        palette: &Palette,
        config: &Config,
        direction: split::Direction,
    ) -> Option<usize> {
        let new_id = self.tree.split(self.focused, direction)?;
        self.panes
            .insert(new_id, Pane::spawn(palette, config, None));
        self.focused = new_id;
        Some(new_id)
    }

    fn focus(&mut self, id: usize) {
        if self.panes.contains_key(&id) {
            self.focused = id;
        }
    }

    /// Close the focused pane. Returns false when it was the last one.
    fn close_focused(&mut self) -> bool {
        if self.tree.len() <= 1 {
            return false;
        }
        let closing = self.focused;
        let next = self.tree.neighbour(closing, true).unwrap_or(0);
        self.tree.remove(closing);
        self.panes.remove(&closing);
        self.focused = next;
        true
    }
}

// ---------------------------------------------------------------------------
// TerminalApp — the window, the tabs, the chrome
// ---------------------------------------------------------------------------

struct TerminalApp {
    tabs: Vec<Tab>,
    /// Index of the visible tab. Always a valid index while the window is open.
    active: usize,
    palette: Palette,
    /// Keyboard focus. Without a focused handle the window receives no key events.
    focus: FocusHandle,
    /// Armed by a titlebar press, consumed by the first mouse move to start a window
    /// drag (invariant I8).
    should_move: bool,
    typed: u64,
    /// Loaded configuration, and what it was loaded from.
    config: Config,
    config_path: std::path::PathBuf,
    config_mtime: Option<std::time::SystemTime>,
    last_config_check: Instant,
    /// Index into `profile_names` while the picker overlay is open.
    picker: Option<usize>,
    /// Open search box, if any.
    search: Option<SearchState>,
    /// Font size multiplier from Ctrl+= / Ctrl+- / Ctrl+0.
    zoom: f32,
    /// Open pane context menu: (pane id, selected item, screen x, screen y).
    menu: Option<(usize, usize, f32, f32)>,
    settings_open: bool,
    commands: Option<PaletteState>,
    /// Last session text written, so the poll task only writes on change.
    last_session: Option<String>,
    /// Resolved keymap: action name -> chord, from config defaults + [keys].
    keys: std::collections::BTreeMap<String, String>,
    /// Left button is dragging the scrollbar thumb/track.
    scrollbar_drag: bool,
    /// Index of the tab being dragged to a new position, if any.
    tab_drag: Option<usize>,
    /// Set when a drag reordered tabs, so the trailing click is swallowed.
    tab_dragged: bool,
    /// Layout-name prompt while saving the current layout.
    layout_prompt: Option<String>,
    /// Profile-name prompt while saving the focused pane's shell/cwd.
    profile_prompt: Option<String>,
    /// Split divider being dragged, if any.
    divider_drag: Option<DividerDrag>,
}

/// Does a configured chord (`"ctrl-shift-t"`, `"alt-shift-up"`, `"ctrl-="`)
/// match this keystroke? Modifier prefixes are stripped from the front; the
/// remainder is the key, which may itself be `-` or `=`.
fn chord_matches(chord: &str, keystroke: &gpui::Keystroke) -> bool {
    let mut rest = chord.trim();
    let (mut ctrl, mut alt, mut shift, mut platform) = (false, false, false, false);
    loop {
        let lower = rest.to_ascii_lowercase();
        if lower.starts_with("ctrl-") {
            ctrl = true;
            rest = &rest[5..];
        } else if lower.starts_with("alt-") {
            alt = true;
            rest = &rest[4..];
        } else if lower.starts_with("shift-") {
            shift = true;
            rest = &rest[6..];
        } else if lower.starts_with("platform-") {
            platform = true;
            rest = &rest[9..];
        } else if lower.starts_with("cmd-") {
            platform = true;
            rest = &rest[4..];
        } else {
            break;
        }
    }
    !rest.is_empty()
        && rest.eq_ignore_ascii_case(&keystroke.key)
        && ctrl == keystroke.modifiers.control
        && alt == keystroke.modifiers.alt
        && shift == keystroke.modifiers.shift
        && platform == keystroke.modifiers.platform
}

/// Open a URI with the platform handler, detached.
fn open_uri(uri: &str) {
    if stats_enabled() {
        eprintln!("aspi-k: open hyperlink {uri}");
    }
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(target_os = "macos"))]
    let program = "xdg-open";
    if let Err(err) = std::process::Command::new(program)
        .arg(uri)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        eprintln!("aspi-k: could not open {uri}: {err}");
    }
}

/// Items in the pane context menu, in order.
const MENU_ITEMS: [&str; 4] = ["Split Right", "Split Down", "Close Pane", "New Tab Here"];

/// Save the session roughly every this many poll ticks (a couple of seconds).
const SESSION_EVERY: u64 = 40;

impl TerminalApp {
    fn new(cx: &mut Context<Self>) -> Self {
        Self::build(cx, true)
    }

    /// A fresh window: same config, no session restore.
    fn new_window(cx: &mut Context<Self>) -> Self {
        Self::build(cx, false)
    }

    /// Open another window with its own tabs, sharing config on disk.
    fn open_new_window(&mut self, cx: &mut Context<Self>) {
        let bounds = Bounds::centered(None, size(px(900.0), px(560.0)), cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Opaque,
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            },
            |_, cx| cx.new(TerminalApp::new_window),
        );
        cx.spawn(async move |_this, cx| match opening.await {
            Ok(handle) => {
                let _ = handle.update(cx, |view, window, cx| {
                    window.activate_window();
                    let focus = view.focus.clone();
                    window.focus(&focus, cx);
                });
            }
            Err(err) => eprintln!("aspi-k: could not open window: {err}"),
        })
        .detach();
        if stats_enabled() {
            eprintln!("aspi-k: new window");
        }
    }

    fn build(cx: &mut Context<Self>, restore_session: bool) -> Self {
        let config_path = aspi_k_config::default_path();
        let config = match aspi_k_config::load(&config_path) {
            Ok(config) => config,
            Err(err) => {
                eprintln!("aspi-k: config error, using defaults: {err}");
                Config::default()
            }
        };
        let palette = aspi_k_config::resolve_theme(&config).unwrap_or_else(|err| {
            eprintln!("aspi-k: theme error, using one-dark: {err}");
            Palette::one_dark()
        });
        let config_mtime = aspi_k_config::modified(&config_path);
        let mut restored: Vec<session::SessionNode> = Vec::new();
        let mut restored_from = "last session";
        if restore_session {
            if let Some(name) = config.default_layout.clone()
                && let Some((_, nodes)) = session::load_layouts(&session::layouts_path())
                    .into_iter()
                    .find(|(layout, _)| layout == &name)
            {
                restored = nodes;
                restored_from = "default layout";
            }
            if restored.is_empty() {
                restored = session::load(&session::default_path());
            }
        }
        let tabs: Vec<Tab> = if restored.is_empty() {
            vec![Tab::new(&palette, &config)]
        } else {
            restored
                .iter()
                .map(|node| Tab::from_session(&palette, &config, node))
                .collect()
        };
        if stats_enabled() {
            eprintln!(
                "aspi-k session: restored {} tab(s) from {restored_from}",
                tabs.len()
            );
        }

        let keys = aspi_k_config::resolve_keys(&config);
        let app = Self {
            tabs,
            active: 0,
            palette,
            focus: cx.focus_handle(),
            should_move: false,
            typed: 0,
            config,
            config_path,
            config_mtime,
            last_config_check: Instant::now(),
            picker: None,
            search: None,
            zoom: 1.0,
            menu: None,
            settings_open: false,
            commands: None,
            last_session: None,
            keys,
            scrollbar_drag: false,
            tab_drag: None,
            tab_dragged: false,
            layout_prompt: None,
            profile_prompt: None,
            divider_drag: None,
        };

        Self::spawn_poll_task(cx);
        app
    }

    /// The current window layout as session text.
    fn session_text(&self) -> String {
        let nodes: Vec<session::SessionNode> = self.tabs.iter().map(Tab::session_node).collect();
        session::encode(&nodes)
    }

    /// Persist the session immediately (window close, poll task).
    fn save_session(&mut self) {
        let text = self.session_text();
        if self.last_session.as_deref() == Some(text.as_str()) {
            return;
        }
        let nodes: Vec<session::SessionNode> = self.tabs.iter().map(Tab::session_node).collect();
        match session::save(&session::default_path(), &nodes) {
            Ok(()) => self.last_session = Some(text),
            Err(err) => eprintln!("aspi-k: could not save session: {err}"),
        }
    }

    fn active_tab(&self) -> &Tab {
        &self.tabs[self.active.min(self.tabs.len() - 1)]
    }

    fn active_tab_mut(&mut self) -> &mut Tab {
        let index = self.active.min(self.tabs.len() - 1);
        &mut self.tabs[index]
    }

    fn active(&self) -> &Pane {
        self.active_tab().focused()
    }

    fn active_mut(&mut self) -> &mut Pane {
        self.active_tab_mut().focused_mut()
    }

    /// One task drives everything for every tab: drain, resize, blink.
    fn spawn_poll_task(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut ticks: u64 = 0;
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                ticks += 1;

                let outcome = this.update(cx, |app, cx| {
                    let palette = app.palette;
                    let mut changed = false;
                    let mut any_alive = false;
                    for tab in &mut app.tabs {
                        for pane in tab.panes.values_mut() {
                            let (alive, dirty) = pane.drain(&palette);
                            any_alive |= alive;
                            changed |= dirty;
                        }
                    }
                    for tab in &mut app.tabs {
                        for pane in tab.panes.values_mut() {
                            changed |= pane.sync_grid(&palette);
                        }
                    }
                    let active = app.active;
                    if let Some(tab) = app.tabs.get_mut(active) {
                        let focused = tab.focused;
                        if let Some(pane) = tab.panes.get_mut(&focused) {
                            changed |= pane.blink();
                        }
                    }
                    changed |= app.reload_config_if_changed(cx);
                    if ticks.is_multiple_of(SESSION_EVERY) {
                        app.save_session();
                    }
                    if changed {
                        cx.notify();
                    }
                    any_alive
                });

                match outcome {
                    Ok(true) => {}
                    Ok(false) => {
                        if stats_enabled() {
                            eprintln!("aspi-k: every session ended after {ticks} ticks");
                        }
                        break;
                    }
                    Err(_) => {
                        if stats_enabled() {
                            eprintln!("aspi-k: entity gone after {ticks} ticks");
                        }
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Re-read the config when its modification time changes, about once a second.
    fn reload_config_if_changed(&mut self, cx: &mut Context<Self>) -> bool {
        if self.last_config_check.elapsed() < Duration::from_millis(1000) {
            return false;
        }
        self.last_config_check = Instant::now();
        let mtime = aspi_k_config::modified(&self.config_path);
        if mtime == self.config_mtime {
            return false;
        }
        self.config_mtime = mtime;

        match aspi_k_config::load(&self.config_path) {
            Ok(config) => {
                let palette = match aspi_k_config::resolve_theme(&config) {
                    Ok(palette) => palette,
                    Err(err) => {
                        eprintln!("aspi-k: theme error, keeping the current palette: {err}");
                        self.palette
                    }
                };
                self.palette = palette;
                self.config = config;
                self.keys = aspi_k_config::resolve_keys(&self.config);
                let palette = self.palette;
                for tab in &mut self.tabs {
                    for pane in tab.panes.values_mut() {
                        pane.refresh(&palette);
                    }
                }
                if stats_enabled() {
                    eprintln!("aspi-k: config reloaded");
                }
                cx.notify();
                true
            }
            Err(err) => {
                eprintln!("aspi-k: config error, keeping previous settings: {err}");
                false
            }
        }
    }

    /// Render a pane tree node. Leaves are terminals; splits are rows or columns
    /// whose first child takes `ratio` of the space.
    fn render_tree(
        &mut self,
        node: &split::Node,
        path: &[bool],
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        match node {
            split::Node::Leaf(id) => self.render_pane(*id, cx).into_any_element(),
            split::Node::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                let mut first_path = path.to_vec();
                first_path.push(false);
                let mut second_path = path.to_vec();
                second_path.push(true);
                let a = self.render_tree(first, &first_path, cx);
                let b = self.render_tree(second, &second_path, cx);
                let r = *ratio;
                let drag_path = path.to_vec();
                let drag_direction = *direction;
                let divider = div()
                    .flex_none()
                    .bg(rgb(0x002a_3442))
                    .cursor(match drag_direction {
                        split::Direction::Horizontal => CursorStyle::ResizeLeftRight,
                        split::Direction::Vertical => CursorStyle::ResizeUpDown,
                    })
                    .hover(|s| s.bg(rgb(0x0045_5a78)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                            this.start_divider_drag(
                                &drag_path,
                                drag_direction,
                                r,
                                event.position,
                                cx,
                            );
                            cx.stop_propagation();
                        }),
                    );
                match direction {
                    split::Direction::Horizontal => div()
                        .flex()
                        .flex_row()
                        .items_stretch()
                        .flex_1()
                        .overflow_hidden()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_grow(r)
                                .flex_basis(px(0.0))
                                .h_full()
                                .child(a),
                        )
                        .child(divider.w(px(4.0)).h_full())
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_grow(1.0 - r)
                                .flex_basis(px(0.0))
                                .h_full()
                                .child(b),
                        )
                        .into_any_element(),
                    split::Direction::Vertical => div()
                        .flex()
                        .flex_col()
                        .items_stretch()
                        .flex_1()
                        .overflow_hidden()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_grow(r)
                                .flex_basis(px(0.0))
                                .w_full()
                                .child(a),
                        )
                        .child(divider.w_full().h(px(4.0)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_grow(1.0 - r)
                                .flex_basis(px(0.0))
                                .w_full()
                                .child(b),
                        )
                        .into_any_element(),
                }
            }
        }
    }

    fn start_divider_drag(
        &mut self,
        path: &[bool],
        direction: split::Direction,
        ratio: f32,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let tab = self.active.min(self.tabs.len().saturating_sub(1));
        let Some(leaf) = self.tabs.get(tab).and_then(|t| t.tree.leaf_under(path)) else {
            return;
        };
        let Some(geom) = self.tabs[tab].pane(leaf).layout.geometry() else {
            return;
        };
        let (start, dim) = match direction {
            split::Direction::Horizontal => (f32::from(position.x), geom.width),
            split::Direction::Vertical => (f32::from(position.y), geom.height),
        };
        if dim <= 0.0 || ratio <= 0.0 {
            return;
        }
        self.divider_drag = Some(DividerDrag {
            tab,
            path: path.to_vec(),
            direction,
            start,
            start_ratio: ratio,
            span: dim / ratio,
        });
        cx.notify();
    }

    fn update_divider_drag(&mut self, position: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = self.divider_drag.as_ref() else {
            return;
        };
        let pos = match drag.direction {
            split::Direction::Horizontal => f32::from(position.x),
            split::Direction::Vertical => f32::from(position.y),
        };
        if drag.span <= 0.0 {
            return;
        }
        let ratio = (drag.start_ratio + (pos - drag.start) / drag.span).clamp(0.08, 0.92);
        let tab = drag.tab;
        let path = drag.path.clone();
        if let Some(tab) = self.tabs.get_mut(tab) {
            tab.tree.set_ratio(&path, ratio);
        }
        cx.notify();
    }

    /// One pane: the terminal view plus its mouse and scroll handling. A press
    /// focuses the pane, then behaves exactly as before on the focused pane.
    fn render_pane(&mut self, id: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.active_tab();
        let pane = tab.pane(id);
        let focused = tab.focused == id;
        let snapshot = pane.snapshot.clone();
        let layout = pane.layout.clone();
        let cache = pane.cache.clone();
        let cursor_on = pane.cursor_on;
        let highlights = self
            .search
            .as_ref()
            .map_or_else(Vec::new, |s| pane.term.visible_matches(&s.matches));

        div()
            .id(SharedString::from(format!("pane-{id}")))
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .overflow_hidden()
            .when(focused, |d| d.border_1().border_color(rgb(0x0031_3d4f)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    this.active_tab_mut().focus(id);
                    this.settings_open = false;
                    let claimed = this.active().term.mouse_reporting() != MouseReporting::Off;
                    if event.modifiers.shift || !claimed {
                        this.menu = Some((
                            id,
                            0,
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                        ));
                        cx.notify();
                    }
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    this.active_tab_mut().focus(id);
                    this.tab_drag = None;
                    this.settings_open = false;
                    let palette = this.palette;
                    if let Some(offset) = this.active_mut().scrollbar_offset_at(event.position) {
                        this.scrollbar_drag = true;
                        let tab = this.active_mut();
                        tab.term.scroll_to_offset(offset);
                        tab.refresh(&palette);
                        cx.notify();
                        return;
                    }
                    let tab = this.active_mut();
                    if let Some((row, col)) = tab.cell_at(event.position)
                        && !tab.report_mouse(row, col, 0, true)
                    {
                        if event.modifiers.control
                            && let Some(uri) = tab.term.hyperlink_at(row, col)
                        {
                            open_uri(uri);
                        } else {
                            tab.term.selection_start(row, col);
                            tab.refresh(&palette);
                        }
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &MouseMoveEvent, _window, cx| {
                    if event.pressed_button != Some(MouseButton::Left) {
                        return;
                    }
                    if this.divider_drag.is_some() {
                        return;
                    }
                    let palette = this.palette;
                    if this.scrollbar_drag {
                        if let Some(offset) = this.active_mut().scrollbar_offset_at(event.position)
                        {
                            let tab = this.active_mut();
                            tab.term.scroll_to_offset(offset);
                            tab.refresh(&palette);
                            cx.notify();
                        }
                        return;
                    }
                    let tab = this.active_mut();
                    if let Some((row, col)) = tab.cell_at(event.position) {
                        if tab.term.mouse_reporting() != MouseReporting::Off {
                            tab.report_mouse(row, col, 32, true);
                            return;
                        }
                        tab.term.selection_update(row, col);
                        tab.refresh(&palette);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, _window, _cx| {
                    this.scrollbar_drag = false;
                    let tab = this.active_mut();
                    if let Some((row, col)) = tab.cell_at(event.position) {
                        tab.report_mouse(row, col, 0, false);
                    }
                }),
            )
            .on_scroll(
                cx.listener(move |this, event: &gpui::ScrollEvent, _window, cx| {
                    this.settings_open = false;
                    let lines = match event.delta {
                        gpui::ScrollDelta::Lines(point) => (point.y / 3.0).round() as i32,
                        gpui::ScrollDelta::Pixels(point) => {
                            (f32::from(point.y) / 18.0).round() as i32
                        }
                    };
                    let palette = this.palette;
                    let tab = this.active_mut();
                    if tab.term.mouse_reporting() != MouseReporting::Off {
                        let button = if lines > 0 { 64 } else { 65 };
                        if let Some((row, col)) = tab.cell_at(event.position) {
                            tab.report_mouse(row, col, button, true);
                        }
                        return;
                    }
                    if lines != 0 {
                        tab.term.scroll(lines);
                        tab.refresh(&palette);
                        cx.notify();
                    }
                }),
            )
            .when(focused, |pane| {
                pane.child(
                    canvas(|_bounds, _window, _cx| {}, {
                        let focus = self.focus.clone();
                        let entity = cx.entity();
                        move |bounds, _state, window, cx| {
                            window.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, entity.clone()),
                                cx,
                            );
                        }
                    })
                    .absolute()
                    .size_full(),
                )
            })
            .child(
                TerminalView::new(snapshot, self.palette)
                    .on_layout(layout)
                    .with_cache(cache)
                    .show_cursor(cursor_on)
                    .font_family(self.config.font.family.clone())
                    .font_fallbacks(self.config.font.fallbacks.clone())
                    .font_size(px(self.config.font.size * self.zoom))
                    .highlights(highlights),
            )
    }

    /// The profile picker overlay: a centred list of profiles with one highlighted.
    /// Every entry the command palette can run, in a stable order.
    fn command_items(&self) -> Vec<(String, Command)> {
        let mut items = vec![
            ("New window".to_string(), Command::NewWindow),
            (
                "Save profile from this tab…".to_string(),
                Command::SaveProfile,
            ),
            ("Save layout as…".to_string(), Command::SaveLayout),
        ];
        for (name, tabs) in session::load_layouts(&session::layouts_path()) {
            items.push((
                format!("Layout: {name} ({} tabs)", tabs.len()),
                Command::LoadLayout(name.clone()),
            ));
            items.push((
                format!("Set default layout: {name}"),
                Command::DefaultLayout(Some(name)),
            ));
        }
        items.push((
            "Set default layout: last session".to_string(),
            Command::DefaultLayout(None),
        ));
        for (index, tab) in self.tabs.iter().enumerate() {
            items.push((
                format!("Tab {}: {}", index + 1, tab.focused().title()),
                Command::Tab(index),
            ));
        }
        for name in aspi_k_config::profile_names(&self.config) {
            items.push((format!("New tab: {name}"), Command::Profile(Some(name))));
        }
        items.push((
            "Split right".to_string(),
            Command::Split(split::Direction::Horizontal),
        ));
        items.push((
            "Split down".to_string(),
            Command::Split(split::Direction::Vertical),
        ));
        items.push(("Close pane".to_string(), Command::ClosePane));
        for theme in aspi_k_themes::builtin() {
            items.push((
                format!("Theme: {}", theme.name),
                Command::Theme(theme.name.to_string()),
            ));
        }
        items.push(("Open settings".to_string(), Command::Settings));
        items
    }

    /// Subsequence match: every query character appears in order in the label.
    fn matching_commands(&self, query: &str) -> Vec<(String, Command)> {
        let query = query.to_lowercase();
        self.command_items()
            .into_iter()
            .filter(|(label, _)| {
                let lower = label.to_lowercase();
                let mut chars = lower.chars();
                query.chars().all(|needle| chars.any(|c| c == needle))
            })
            .collect()
    }

    fn run_command(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.commands.take() else {
            return;
        };
        let matches = self.matching_commands(&state.query);
        let Some((label, command)) = matches.get(state.selected).cloned() else {
            cx.notify();
            return;
        };
        if stats_enabled() {
            eprintln!("aspi-k palette: run {label:?}");
        }
        match command {
            Command::NewWindow => self.open_new_window(cx),
            Command::SaveProfile => {
                self.profile_prompt = Some(String::new());
                cx.notify();
            }
            Command::SaveLayout => {
                self.layout_prompt = Some(String::new());
                cx.notify();
            }
            Command::LoadLayout(name) => self.apply_layout(&name, cx),
            Command::DefaultLayout(name) => {
                self.config.default_layout = name;
                self.persist_config();
                cx.notify();
            }
            Command::Tab(index) => self.switch_tab(index, cx),
            Command::Profile(name) => self.open_tab_with_profile(name.as_deref(), cx),
            Command::Split(direction) => {
                let palette = self.palette;
                let config = self.config.clone();
                self.active_tab_mut().split(&palette, &config, direction);
                cx.notify();
            }
            Command::ClosePane => {
                if self.active_tab_mut().close_focused() {
                    cx.notify();
                } else {
                    let active = self.active;
                    self.close_tab(active, cx);
                }
            }
            Command::Theme(name) => {
                self.config.theme.name = name;
                self.persist_config();
                self.apply_live(cx);
            }
            Command::Settings => {
                self.settings_open = true;
                cx.notify();
            }
        }
    }

    fn render_commands(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let (query, selected) = match &self.commands {
            Some(state) => (state.query.clone(), state.selected),
            None => (String::new(), 0),
        };
        let matches = self.matching_commands(&query);
        let rows: Vec<_> = matches
            .iter()
            .enumerate()
            .map(|(index, (label, _))| {
                div()
                    .id(SharedString::from(format!("command-{index}")))
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(if index == selected {
                        0x0031_3d4f
                    } else {
                        TAB_IDLE
                    }))
                    .text_color(rgb(if index == selected { 0x00ff_ffff } else { DIM }))
                    .cursor(CursorStyle::PointingHand)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if let Some(state) = &mut this.commands {
                            state.selected = index;
                        }
                        this.run_command(cx);
                    }))
                    .child(SharedString::from(label.clone()))
            })
            .collect();

        div()
            .id("command-palette")
            .absolute()
            .top(px(56.0))
            .left(px(40.0))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .w(px(360.0))
            .rounded(px(8.0))
            .bg(rgb(0x0013_1a24))
            .border_1()
            .border_color(rgb(0x002a_3442))
            .font_family(FONT)
            .text_sm()
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_color(rgb(0x00ff_ffff))
                    .child(SharedString::from(format!("▏{query}"))),
            )
            .children(rows)
    }

    /// Rebuild the palette and hand it to every pane (same path as hot reload).
    fn apply_live(&mut self, cx: &mut Context<Self>) {
        if let Ok(palette) = aspi_k_config::resolve_theme(&self.config) {
            let _old = std::mem::replace(&mut self.palette, palette);
            let palette = self.palette;
            for tab in &mut self.tabs {
                for pane in tab.panes.values_mut() {
                    pane.refresh(&palette);
                }
            }
        }
        cx.notify();
    }

    /// Write the current settings back to `config.toml` and remember the new
    /// mtime so hot reload does not fire for our own write.
    fn persist_config(&mut self) {
        match aspi_k_config::save(&self.config_path, &self.config) {
            Ok(()) => self.config_mtime = aspi_k_config::modified(&self.config_path),
            Err(err) => eprintln!("aspi-k: could not save settings: {err}"),
        }
    }

    fn step_theme(&mut self, delta: isize, cx: &mut Context<Self>) {
        let names: Vec<String> = aspi_k_themes::builtin()
            .iter()
            .map(|theme| theme.name.to_string())
            .collect();
        if names.is_empty() {
            return;
        }
        let current = names
            .iter()
            .position(|name| *name == self.config.theme.name)
            .unwrap_or(0) as isize;
        let next = (current + delta).rem_euclid(names.len() as isize) as usize;
        self.config.theme.name = names[next].clone();
        self.persist_config();
        self.apply_live(cx);
    }

    fn step_font(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.font.size = (self.config.font.size + delta).clamp(6.0, 72.0);
        self.persist_config();
        self.apply_live(cx);
    }

    fn layout_names(&self) -> Vec<String> {
        session::load_layouts(&session::layouts_path())
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }

    fn step_layout(&mut self, delta: isize, cx: &mut Context<Self>) {
        let names = self.layout_names();
        let count = (names.len() as isize + 1).max(1);
        let current = self
            .config
            .default_layout
            .as_deref()
            .and_then(|name| names.iter().position(|n| n == name))
            .map_or(0, |index| index as isize + 1);
        let next = (current + delta).rem_euclid(count);
        self.config.default_layout = if next == 0 {
            None
        } else {
            names.get(next as usize - 1).cloned()
        };
        self.persist_config();
        cx.notify();
    }

    fn save_layout_named(&mut self, name: &str, cx: &mut Context<Self>) {
        let nodes: Vec<session::SessionNode> = self.tabs.iter().map(Tab::session_node).collect();
        let path = session::layouts_path();
        let mut layouts = session::load_layouts(&path);
        if let Some(entry) = layouts.iter_mut().find(|(existing, _)| existing == name) {
            entry.1 = nodes;
        } else {
            layouts.push((name.to_string(), nodes));
        }
        match session::save_layouts(&path, &layouts) {
            Ok(()) => {
                if stats_enabled() {
                    eprintln!("aspi-k layout: saved {name:?} ({} tabs)", self.tabs.len());
                }
            }
            Err(err) => eprintln!("aspi-k: could not save layout: {err}"),
        }
        cx.notify();
    }

    fn apply_layout(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some((_, nodes)) = session::load_layouts(&session::layouts_path())
            .into_iter()
            .find(|(existing, _)| existing == name)
        else {
            eprintln!("aspi-k: layout {name:?} not found");
            return;
        };
        if nodes.is_empty() {
            return;
        }
        self.tabs = nodes
            .iter()
            .map(|node| Tab::from_session(&self.palette, &self.config, node))
            .collect();
        self.active = 0;
        self.last_session = None;
        self.save_session();
        if stats_enabled() {
            eprintln!("aspi-k layout: applied {name:?} ({} tabs)", self.tabs.len());
        }
        cx.notify();
    }

    fn save_profile_named(&mut self, name: &str, cx: &mut Context<Self>) {
        let pane = self.active_tab().focused();
        let shell = pane.shell.clone();
        let cwd = pane.current_cwd();
        let profile = aspi_k_config::Profile {
            shell: Some(shell.clone()),
            args: Vec::new(),
            cwd,
            env: std::collections::BTreeMap::new(),
        };
        self.config.profiles.insert(name.to_string(), profile);
        self.persist_config();
        if stats_enabled() {
            eprintln!("aspi-k profile: saved {name:?} ({shell})");
        }
        cx.notify();
    }

    fn render_profile_prompt(&self) -> impl IntoElement {
        let query = self.profile_prompt.clone().unwrap_or_default();
        div()
            .id("profile-prompt")
            .absolute()
            .top(px(56.0))
            .left(px(40.0))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .w(px(380.0))
            .rounded(px(8.0))
            .bg(rgb(0x001a_2432))
            .border_1()
            .border_color(rgb(0x0040_5068))
            .font_family(FONT)
            .text_sm()
            .text_color(rgb(0x00e8_eff8))
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_color(rgb(0x00a9_b9cf))
                    .child("Save profile as"),
            )
            .child(
                div()
                    .px_3()
                    .py_1()
                    .child(SharedString::from(format!("▏{query}"))),
            )
            .child(
                div()
                    .px_3()
                    .text_color(rgb(0x0093_a4bb))
                    .child("Enter saves this tab's shell and cwd · Esc cancels"),
            )
    }

    fn render_layout_prompt(&self) -> impl IntoElement {
        let query = self.layout_prompt.clone().unwrap_or_default();
        div()
            .id("layout-prompt")
            .absolute()
            .top(px(56.0))
            .left(px(40.0))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .w(px(380.0))
            .rounded(px(8.0))
            .bg(rgb(0x001a_2432))
            .border_1()
            .border_color(rgb(0x0040_5068))
            .font_family(FONT)
            .text_sm()
            .text_color(rgb(0x00e8_eff8))
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_color(rgb(0x00a9_b9cf))
                    .child("Save current layout as"),
            )
            .child(
                div()
                    .px_3()
                    .py_1()
                    .child(SharedString::from(format!("▏{query}"))),
            )
            .child(
                div()
                    .px_3()
                    .text_color(rgb(0x0093_a4bb))
                    .child("Enter saves · Esc cancels · tabs, splits, profiles and cwd are kept"),
            )
    }

    fn step_scrollback(&mut self, delta: isize, cx: &mut Context<Self>) {
        let next = (self.config.scrollback as isize + delta).clamp(0, 100_000) as usize;
        if next != self.config.scrollback {
            self.config.scrollback = next;
            self.persist_config();
            cx.notify();
        }
    }

    fn step_profile(&mut self, delta: isize, cx: &mut Context<Self>) {
        let names = aspi_k_config::profile_names(&self.config);
        let count = names.len() as isize + 1;
        let current = self
            .config
            .default_profile
            .as_deref()
            .and_then(|name| names.iter().position(|n| n == name))
            .map_or(0, |index| index as isize + 1);
        let next = (current + delta).rem_euclid(count);
        self.config.default_profile = if next == 0 {
            None
        } else {
            Some(names[next as usize - 1].clone())
        };
        self.persist_config();
        cx.notify();
    }

    /// A labelled ◀ value ▶ row for the settings panel. `delta` is the amount
    /// passed to `step` (negated for ◀).
    fn stepper_row(
        &self,
        label: &'static str,
        id: &'static str,
        value: String,
        delta: isize,
        cx: &mut Context<Self>,
        step: fn(&mut Self, isize, &mut Context<Self>),
    ) -> impl IntoElement {
        let button = |suffix: &str, glyph: &'static str, amount: isize| {
            div()
                .id(SharedString::from(format!("{id}-{suffix}")))
                .cursor(CursorStyle::PointingHand)
                .px_1()
                .hover(|s| s.bg(rgb(0x0031_3d4f)))
                .on_click(cx.listener(move |this, _e, _w, cx| step(this, amount, cx)))
                .child(glyph)
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_1()
            .child(label)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(button("prev", "◀", -delta))
                    .child(
                        div()
                            .text_color(rgb(0x00e8_eff8))
                            .child(SharedString::from(value)),
                    )
                    .child(button("next", "▶", delta)),
            )
    }

    fn render_settings(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.config.theme.name.clone();
        let font = self.config.font.size;
        let profiles = aspi_k_config::profile_names(&self.config).join(", ");
        let path = self.config_path.display().to_string();

        let row = |label: &'static str, value: String| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .px_3()
                .py_1()
                .child(SharedString::from(label))
                .child(
                    div()
                        .text_color(rgb(0x00c8_d3e0))
                        .child(SharedString::from(value)),
                )
        };

        div()
            .id("settings-panel")
            .occlude()
            .absolute()
            .top(px(56.0))
            .right(px(40.0))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .min_w(px(320.0))
            .rounded(px(8.0))
            .bg(rgb(0x001a_2432))
            .border_1()
            .border_color(rgb(0x0040_5068))
            .font_family(FONT)
            .text_sm()
            .text_color(rgb(0x00e8_eff8))
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_color(rgb(0x00a9_b9cf))
                    .child("Settings"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child("Theme")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("theme-prev")
                                    .cursor(CursorStyle::PointingHand)
                                    .px_1()
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(
                                        cx.listener(|this, _e, _w, cx| this.step_theme(-1, cx)),
                                    )
                                    .child("◀"),
                            )
                            .child(
                                div()
                                    .text_color(rgb(0x00c8_d3e0))
                                    .child(SharedString::from(theme)),
                            )
                            .child(
                                div()
                                    .id("theme-next")
                                    .cursor(CursorStyle::PointingHand)
                                    .px_1()
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(
                                        cx.listener(|this, _e, _w, cx| this.step_theme(1, cx)),
                                    )
                                    .child("▶"),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child("Font size")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("font-dec")
                                    .cursor(CursorStyle::PointingHand)
                                    .px_1()
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(
                                        cx.listener(|this, _e, _w, cx| this.step_font(-1.0, cx)),
                                    )
                                    .child("−"),
                            )
                            .child(
                                div()
                                    .text_color(rgb(0x00c8_d3e0))
                                    .child(SharedString::from(format!("{font:.0}"))),
                            )
                            .child(
                                div()
                                    .id("font-inc")
                                    .cursor(CursorStyle::PointingHand)
                                    .px_1()
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(
                                        cx.listener(|this, _e, _w, cx| this.step_font(1.0, cx)),
                                    )
                                    .child("+"),
                            ),
                    ),
            )
            .child(self.stepper_row(
                "Scrollback",
                "scrollback",
                format!("{} lines", self.config.scrollback),
                1000,
                cx,
                Self::step_scrollback,
            ))
            .child(
                self.stepper_row(
                    "Default profile",
                    "profile",
                    self.config
                        .default_profile
                        .clone()
                        .unwrap_or_else(|| "(auto)".to_string()),
                    1,
                    cx,
                    Self::step_profile,
                ),
            )
            .child(
                self.stepper_row(
                    "Default layout",
                    "layout",
                    self.config
                        .default_layout
                        .clone()
                        .unwrap_or_else(|| "(last session)".to_string()),
                    1,
                    cx,
                    Self::step_layout,
                ),
            )
            .child(row("Profiles", profiles))
            .child(row("Config", path))
            .child(
                div()
                    .id("save-profile")
                    .flex()
                    .justify_center()
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(TAB_IDLE))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.settings_open = false;
                        this.profile_prompt = Some(String::new());
                        cx.notify();
                    }))
                    .child("Save current shell as profile…"),
            )
            .child(
                div()
                    .id("settings-close")
                    .flex()
                    .justify_center()
                    .px_3()
                    .py_1()
                    .mt_1()
                    .rounded(px(4.0))
                    .bg(rgb(TAB_IDLE))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.settings_open = false;
                        cx.notify();
                    }))
                    .child("Done"),
            )
    }

    fn render_picker(&mut self, selected: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let names = aspi_k_config::profile_names(&self.config);
        let rows: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let shell = aspi_k_config::profile_named(&self.config, Some(name))
                    .shell
                    .unwrap_or_else(|| "default".to_string());
                div()
                    .id(SharedString::from(format!("picker-{index}")))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(if index == selected {
                        0x0031_3d4f
                    } else {
                        TAB_IDLE
                    }))
                    .text_color(rgb(if index == selected { 0x00ff_ffff } else { DIM }))
                    .cursor(CursorStyle::PointingHand)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.picker = Some(index);
                        this.confirm_picker(cx);
                    }))
                    .child(SharedString::from(name.clone()))
                    .child(SharedString::from(shell))
            })
            .collect();

        div()
            .absolute()
            .top(px(56.0))
            .left(px(40.0))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .min_w(px(280.0))
            .rounded(px(8.0))
            .bg(rgb(0x0013_1a24))
            .border_1()
            .border_color(rgb(0x002a_3442))
            .font_family(FONT)
            .text_sm()
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_color(rgb(DIM))
                    .child("Open a tab with profile"),
            )
            .children(rows)
    }

    /// Perform a context-menu action for `pane`.
    fn run_menu_item(&mut self, pane: usize, item: usize, cx: &mut Context<Self>) {
        if stats_enabled() {
            eprintln!("aspi-k menu: item {item} on pane {pane}");
        }
        self.active_tab_mut().focus(pane);
        let palette = self.palette;
        let config = self.config.clone();
        match item {
            0 => {
                self.active_tab_mut()
                    .split(&palette, &config, split::Direction::Horizontal);
            }
            1 => {
                self.active_tab_mut()
                    .split(&palette, &config, split::Direction::Vertical);
            }
            2 => {
                if !self.active_tab_mut().close_focused() {
                    let active = self.active;
                    self.close_tab(active, cx);
                    return;
                }
            }
            3 => self.open_tab(cx),
            _ => {}
        }
        cx.notify();
    }

    /// Run the query against the active tab and jump to the first hit.
    fn run_search(&mut self, cx: &mut Context<Self>) {
        let palette = self.palette;
        let query = match &self.search {
            Some(state) => state.query.clone(),
            None => return,
        };
        let tab = self.active_mut();
        let matches = tab.term.search(&query);
        if let Some(first) = matches.first() {
            tab.term.scroll_to_line(first.line);
        }
        tab.refresh(&palette);
        if stats_enabled() {
            eprintln!(
                "aspi-k search: {:?} -> {} matches, first {:?}",
                query,
                matches.len(),
                matches.first().map(|m| (m.line, m.col))
            );
        }
        if let Some(state) = &mut self.search {
            state.matches = matches;
            state.current = 0;
        }
        cx.notify();
    }

    /// Jump to the next (or previous) hit.
    fn step_search(&mut self, forward: bool, cx: &mut Context<Self>) {
        let palette = self.palette;
        let Some(state) = &mut self.search else {
            return;
        };
        if state.matches.is_empty() {
            return;
        }
        let count = state.matches.len();
        state.current = if forward {
            (state.current + 1) % count
        } else {
            (state.current + count - 1) % count
        };
        let target = state.matches[state.current].line;
        let tab = self.active_mut();
        tab.term.scroll_to_line(target);
        tab.refresh(&palette);
        cx.notify();
    }

    /// Open the profile picker, or a tab straight away when there is nothing to pick.
    /// The action bound to this keystroke, if any.
    fn keymap_action(&self, keystroke: &gpui::Keystroke) -> Option<String> {
        self.keys
            .iter()
            .find(|(_, chord)| chord_matches(chord, keystroke))
            .map(|(action, _)| action.clone())
    }

    /// Run a named action from the keymap. Returns false for unknown names.
    fn run_action(&mut self, action: &str, cx: &mut Context<Self>) -> bool {
        match action {
            "new_window" => self.open_new_window(cx),
            "new_tab" => self.open_tab(cx),
            "close_pane" => {
                let closed = self.active_tab_mut().close_focused();
                if closed {
                    if stats_enabled() {
                        eprintln!("aspi-k split: closed pane");
                    }
                    cx.notify();
                } else {
                    let active = self.active;
                    self.close_tab(active, cx);
                }
            }
            "split_right" | "split_down" => {
                let direction = if action == "split_right" {
                    split::Direction::Horizontal
                } else {
                    split::Direction::Vertical
                };
                let palette = self.palette;
                let config = self.config.clone();
                if self
                    .active_tab_mut()
                    .split(&palette, &config, direction)
                    .is_some()
                    && stats_enabled()
                {
                    eprintln!(
                        "aspi-k split: {} -> {} panes",
                        if direction == split::Direction::Horizontal {
                            "horizontal"
                        } else {
                            "vertical"
                        },
                        self.active_tab().tree.len()
                    );
                }
                cx.notify();
            }
            "focus_left" | "focus_right" | "focus_up" | "focus_down" => {
                let forward = matches!(action, "focus_right" | "focus_down");
                let tab = self.active_tab_mut();
                let focused = tab.focused;
                if let Some(next) = tab.tree.neighbour(focused, forward) {
                    tab.focus(next);
                    if stats_enabled() {
                        eprintln!("aspi-k split: focus pane {next}");
                    }
                    cx.notify();
                }
            }
            "next_tab" => self.cycle_tab(true, cx),
            "prev_tab" => self.cycle_tab(false, cx),
            "copy" => self.active_mut().copy_selection(cx),
            "paste" => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    let prepared = self.active().term.prepare_paste(&text);
                    self.active_mut().write(prepared.as_bytes());
                }
            }
            "profile_picker" => self.open_picker(cx),
            "search" => {
                self.search = Some(SearchState {
                    query: String::new(),
                    matches: Vec::new(),
                    current: 0,
                });
                cx.notify();
            }
            "command_palette" => {
                self.commands = Some(PaletteState {
                    query: String::new(),
                    selected: 0,
                });
                cx.notify();
            }
            "zoom_in" => {
                self.zoom = (self.zoom * 1.1).min(3.0);
                cx.notify();
            }
            "zoom_out" => {
                self.zoom = (self.zoom / 1.1).max(0.5);
                cx.notify();
            }
            "zoom_reset" => {
                self.zoom = 1.0;
                cx.notify();
            }
            "prompt_up" | "prompt_down" => {
                let forward = action == "prompt_down";
                let palette = self.palette;
                let tab = self.active_mut();
                if tab.term.jump_to_prompt(forward) {
                    tab.refresh(&palette);
                    cx.notify();
                }
            }
            "settings" => {
                self.settings_open = !self.settings_open;
                cx.notify();
            }
            _ => return false,
        }
        true
    }

    fn open_picker(&mut self, cx: &mut Context<Self>) {
        if self.config.profiles.is_empty() {
            self.open_tab(cx);
            return;
        }
        self.picker = Some(0);
        if stats_enabled() {
            eprintln!(
                "aspi-k picker: open with {} profiles",
                aspi_k_config::profile_names(&self.config).len()
            );
        }
        cx.notify();
    }

    fn close_picker(&mut self, cx: &mut Context<Self>) {
        self.picker = None;
        cx.notify();
    }

    /// Open a tab with the profile selected in the picker.
    fn confirm_picker(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.picker else {
            return;
        };
        let names = aspi_k_config::profile_names(&self.config);
        let name = names.get(index).cloned();
        self.picker = None;
        if stats_enabled() {
            eprintln!("aspi-k picker: chosen {name:?}");
        }
        self.open_tab_with_profile(name.as_deref(), cx);
    }

    /// Open a new tab next to the current one and focus it.
    fn open_tab_with_profile(&mut self, profile: Option<&str>, cx: &mut Context<Self>) {
        let tab = Tab::new_with_profile(&self.palette, &self.config, profile);
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        if stats_enabled() {
            eprintln!(
                "aspi-k tabs: open -> {} tabs, active {}",
                self.tabs.len(),
                self.active
            );
        }
        cx.notify();
    }

    /// Open a new tab next to the current one and focus it.
    fn open_tab(&mut self, cx: &mut Context<Self>) {
        let tab = Tab::new(&self.palette, &self.config);
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        if stats_enabled() {
            eprintln!(
                "aspi-k tabs: open -> {} tabs, active {}",
                self.tabs.len(),
                self.active
            );
        }
        cx.notify();
    }

    /// Close the tab at `index`. Closing the last tab closes the window.
    fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            // Last tab closed deliberately: start fresh next time.
            let _ = session::save(&session::default_path(), &[]);
            cx.quit();
            return;
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        } else if index < self.active {
            self.active -= 1;
        }
        if stats_enabled() {
            eprintln!(
                "aspi-k tabs: close -> {} tabs, active {}",
                self.tabs.len(),
                self.active
            );
        }
        cx.notify();
    }

    /// Move the tab at `from` to position `to`, keeping the active tab active.
    fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        if self.active == from {
            self.active = to;
        } else if from < self.active && to >= self.active {
            self.active -= 1;
        } else if from > self.active && to <= self.active {
            self.active += 1;
        }
        self.tab_drag = Some(to);
        if stats_enabled() {
            eprintln!("aspi-k tabs: move {from} -> {to}, active {}", self.active);
        }
    }

    fn switch_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        self.settings_open = false;
        if index < self.tabs.len() && index != self.active {
            self.active = index;
            if stats_enabled() {
                eprintln!("aspi-k tabs: switch -> active {}", self.active);
            }
            cx.notify();
        }
    }

    fn cycle_tab(&mut self, forward: bool, cx: &mut Context<Self>) {
        let len = self.tabs.len();
        if len < 2 {
            return;
        }
        self.active = if forward {
            (self.active + 1) % len
        } else {
            (self.active + len - 1) % len
        };
        if stats_enabled() {
            eprintln!("aspi-k tabs: cycle -> active {}", self.active);
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;

        // The profile-name prompt owns the keyboard while open.
        if self.profile_prompt.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.profile_prompt = None;
                    cx.notify();
                    return;
                }
                "enter" => {
                    let name = self
                        .profile_prompt
                        .take()
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if !name.is_empty() {
                        self.save_profile_named(&name, cx);
                    }
                    cx.notify();
                    return;
                }
                "backspace" => {
                    if let Some(query) = &mut self.profile_prompt {
                        query.pop();
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
            if let Some(ch) = event
                .keystroke
                .key_char
                .as_ref()
                .filter(|c| c.chars().count() == 1 && !c.chars().next().unwrap().is_control())
            {
                if let Some(query) = &mut self.profile_prompt {
                    query.push_str(ch);
                }
                cx.notify();
            }
            return;
        }

        // The layout-name prompt owns the keyboard while open.
        if self.layout_prompt.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.layout_prompt = None;
                    cx.notify();
                    return;
                }
                "enter" => {
                    let name = self
                        .layout_prompt
                        .take()
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if !name.is_empty() {
                        self.save_layout_named(&name, cx);
                    }
                    cx.notify();
                    return;
                }
                "backspace" => {
                    if let Some(query) = &mut self.layout_prompt {
                        query.pop();
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
            if let Some(ch) = event
                .keystroke
                .key_char
                .as_ref()
                .filter(|c| c.chars().count() == 1 && !c.chars().next().unwrap().is_control())
            {
                if let Some(query) = &mut self.layout_prompt {
                    query.push_str(ch);
                }
                cx.notify();
            }
            return;
        }

        // The command palette owns the keyboard while open.
        if self.commands.is_some() {
            let key = event.keystroke.key.as_str();
            let count = self
                .commands
                .as_ref()
                .map(|state| self.matching_commands(&state.query).len())
                .unwrap_or(0)
                .max(1);
            match key {
                "escape" => {
                    self.commands = None;
                    cx.notify();
                    return;
                }
                "up" => {
                    if let Some(state) = &mut self.commands {
                        state.selected = (state.selected + count - 1) % count;
                    }
                    cx.notify();
                    return;
                }
                "down" => {
                    if let Some(state) = &mut self.commands {
                        state.selected = (state.selected + 1) % count;
                    }
                    cx.notify();
                    return;
                }
                "enter" => {
                    self.run_command(cx);
                    return;
                }
                "backspace" => {
                    if let Some(state) = &mut self.commands {
                        state.query.pop();
                        state.selected = 0;
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
            if let Some(ch) = event
                .keystroke
                .key_char
                .as_ref()
                .filter(|c| c.chars().count() == 1 && !c.chars().next().unwrap().is_control())
            {
                if let Some(state) = &mut self.commands {
                    state.query.push_str(ch);
                    state.selected = 0;
                }
                cx.notify();
            }
            return;
        }

        // The pane context menu owns the keyboard while open.
        if let Some((pane, selected, _, _)) = self.menu {
            match event.keystroke.key.as_str() {
                "up" => {
                    self.menu = Some((
                        pane,
                        (selected + MENU_ITEMS.len() - 1) % MENU_ITEMS.len(),
                        0.0,
                        0.0,
                    ));
                    cx.notify();
                }
                "down" => {
                    self.menu = Some((pane, (selected + 1) % MENU_ITEMS.len(), 0.0, 0.0));
                    cx.notify();
                }
                "escape" => {
                    self.menu = None;
                    cx.notify();
                }
                "enter" => {
                    self.menu = None;
                    self.run_menu_item(pane, selected, cx);
                }
                _ => {}
            }
            return;
        }

        // While the picker is open it owns the keyboard.
        if let Some(selected) = self.picker {
            let count = aspi_k_config::profile_names(&self.config).len().max(1);
            match event.keystroke.key.as_str() {
                "up" => {
                    self.picker = Some((selected + count - 1) % count);
                    cx.notify();
                }
                "down" => {
                    self.picker = Some((selected + 1) % count);
                    cx.notify();
                }
                "enter" => self.confirm_picker(cx),
                "escape" => self.close_picker(cx),
                _ => {}
            }
            return;
        }

        if self.settings_open && event.keystroke.key == "escape" {
            self.settings_open = false;
            cx.notify();
            return;
        }

        // Configured keymap (defaults + [keys] overrides) owns every bound chord.
        if let Some(action) = self.keymap_action(&event.keystroke)
            && self.run_action(&action, cx)
        {
            return;
        }

        // The search box owns the keyboard while it is open.
        if self.search.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => {
                    let palette = self.palette;
                    self.search = None;
                    self.active_mut().refresh(&palette);
                    cx.notify();
                }
                "enter" => self.step_search(!event.keystroke.modifiers.shift, cx),
                "backspace" => {
                    if let Some(state) = &mut self.search {
                        state.query.pop();
                    }
                    self.run_search(cx);
                }
                _ => {
                    if !modifiers.control
                        && !modifiers.alt
                        && let Some(ch) = event
                            .keystroke
                            .key_char
                            .as_ref()
                            .and_then(|c| {
                                if c.chars().count() == 1 {
                                    c.chars().next()
                                } else {
                                    None
                                }
                            })
                            .or_else(|| {
                                let mut it = event.keystroke.key.chars();
                                match (it.next(), it.next()) {
                                    (Some(c), None) => Some(c),
                                    _ => None,
                                }
                            })
                    {
                        if let Some(state) = &mut self.search {
                            state.query.push(ch);
                        }
                        self.run_search(cx);
                    }
                }
            }
            return;
        }

        if modifiers.alt
            && let Some(digit) = event
                .keystroke
                .key
                .chars()
                .next()
                .and_then(|c| c.to_digit(10))
            && digit >= 1
        {
            self.switch_tab(digit as usize - 1, cx);
            return;
        }

        // Printable text is sent here, from the key event: going through the IME
        // handler instead makes every character arrive one keystroke late, because
        // the commit only lands when the *next* key updates the composition.
        let Some(bytes) = Self::encode_key(&event.keystroke) else {
            return;
        };
        self.typed += 1;
        self.active_mut().write(&bytes);
    }

    /// Translate a keystroke into the bytes a terminal expects.
    ///
    /// This is deliberately a small, explicit mapping rather than a keymap file:
    /// M1 needs "I can type into it", and the full keymap with configurable
    /// bindings and the kitty protocol is M3 work. Anything unmapped is dropped
    /// rather than guessed at.
    #[must_use]
    pub fn encode_key(keystroke: &gpui::Keystroke) -> Option<Vec<u8>> {
        let ctrl = keystroke.modifiers.control;
        let alt = keystroke.modifiers.alt;

        let seq = match keystroke.key.as_str() {
            "enter" => "\r".to_string(),
            "tab" => "\t".to_string(),
            "backspace" => "\x7f".to_string(),
            "escape" => "\x1b".to_string(),
            "up" => "\x1b[A".to_string(),
            "down" => "\x1b[B".to_string(),
            "right" => "\x1b[C".to_string(),
            "left" => "\x1b[D".to_string(),
            "home" => "\x1b[H".to_string(),
            "end" => "\x1b[F".to_string(),
            "pageup" => "\x1b[5~".to_string(),
            "pagedown" => "\x1b[6~".to_string(),
            "delete" => "\x1b[3~".to_string(),
            // Ctrl+letter -> C0 control code (Ctrl+A = 0x01 ... Ctrl+Z = 0x1a).
            _ if ctrl && keystroke.key.chars().count() == 1 => {
                let ch = keystroke.key.chars().next()?;
                let lower = ch.to_ascii_lowercase();
                if lower.is_ascii_lowercase() {
                    let code = (lower as u8) - b'a' + 1;
                    return Some(vec![code]);
                }
                return None;
            }
            // Alt/Option acts as the ESC prefix (xterm's metaSendsEscape).
            _ => {
                // The OS sets `key_char` for printable keys; `Keystroke::parse`
                // does not, so fall back to a single-character `key`.
                let owned;
                let ch = match &keystroke.key_char {
                    Some(c) => c,
                    None => {
                        let mut chars = keystroke.key.chars();
                        match (chars.next(), chars.next()) {
                            (Some(c), None) => {
                                owned = c.to_string();
                                &owned
                            }
                            _ => return None,
                        }
                    }
                };
                let mut bytes = Vec::with_capacity(5);
                if alt {
                    bytes.push(0x1b);
                }
                // Real events carry the shifted form in `key_char`; when they do not
                // (or the key came from `Keystroke::parse`), apply ASCII shift
                // ourselves so `shift-a` is not silently lowercased.
                if keystroke.modifiers.shift
                    && ch.len() == 1
                    && ch.chars().all(|c| c.is_ascii_alphabetic())
                {
                    bytes.extend_from_slice(ch.to_ascii_uppercase().as_bytes());
                } else {
                    bytes.extend_from_slice(ch.as_bytes());
                }
                return Some(bytes);
            }
        };
        Some(seq.into_bytes())
    }

    fn render_strip(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs: Vec<_> = (0..self.tabs.len())
            .map(|index| {
                let is_active = index == self.active;
                let title = self.tabs[index].title();
                let exit = self.tabs[index].focused().term.last_exit_code();
                let progress = self.tabs[index].focused().term.progress();
                div()
                    .id(SharedString::from(format!("tab-{index}")))
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .max_w(px(240.0))
                    .overflow_hidden()
                    .bg(rgb(if is_active { TAB_ACTIVE } else { TAB_IDLE }))
                    .text_color(rgb(if is_active { 0x00d6_dde8 } else { DIM }))
                    .cursor(CursorStyle::PointingHand)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            this.tab_drag = Some(index);
                            this.tab_dragged = false;
                        }),
                    )
                    .on_mouse_move(
                        cx.listener(move |this, event: &MouseMoveEvent, _window, cx| {
                            if event.pressed_button != Some(MouseButton::Left) {
                                return;
                            }
                            if let Some(from) = this.tab_drag
                                && from != index
                                && index < this.tabs.len()
                            {
                                this.move_tab(from, index);
                                this.tab_dragged = true;
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, _cx| {
                            this.tab_drag = None;
                        }),
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if this.tab_dragged {
                            this.tab_dragged = false;
                            return;
                        }
                        this.switch_tab(index, cx);
                    }))
                    // The title is the only part allowed to shrink. Without
                    // `flex_1` + `min_w(0)` it keeps its intrinsic width, pushes the
                    // close button past the tab's clipped edge, and the × vanishes.
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(SharedString::from(title)),
                    )
                    .when(exit.is_some_and(|code| code != 0), |tab| {
                        tab.child(
                            div()
                                .flex_none()
                                .px_1()
                                .rounded(px(3.0))
                                .bg(rgb(0x005c_2626))
                                .text_color(rgb(0x00ff_b0b0))
                                .child(SharedString::from(format!("✗{}", exit.unwrap_or(0)))),
                        )
                    })
                    .when_some(progress, |tab, progress| {
                        let (text, bg) = match progress.state {
                            1 => (
                                format!("{}%", progress.value.unwrap_or(0)),
                                0x001e_3a5f,
                            ),
                            2 => (
                                format!("✗{}%", progress.value.unwrap_or(0)),
                                0x005c_2626,
                            ),
                            3 => ("…".to_string(), 0x001e_3a5f),
                            _ => ("⏸".to_string(), 0x003a_3446),
                        };
                        tab.child(
                            div()
                                .flex_none()
                                .px_1()
                                .rounded(px(3.0))
                                .bg(rgb(bg))
                                .text_color(rgb(0x00c8_d3e0))
                                .child(SharedString::from(text)),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("tab-close-{index}")))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(3.0))
                            .cursor(CursorStyle::PointingHand)
                            .hover(|s| s.bg(rgb(0x00c0_4040)).text_color(rgb(0x00ff_ffff)))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.close_tab(index, cx);
                            }))
                            .child("×"),
                    )
            })
            .collect();

        div().flex().items_center().gap_1().children(tabs).child(
            div()
                .id("window-new-tab")
                .flex()
                .items_center()
                .justify_center()
                .w(px(20.0))
                .h(px(20.0))
                .rounded(px(4.0))
                .cursor(CursorStyle::PointingHand)
                .hover(|s| s.bg(rgb(0x002a_3442)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_this, _event: &MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                    }),
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.open_tab(cx);
                }))
                .child("+"),
        )
    }
}

impl Render for TerminalApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let decorations = window.window_decorations();
        let shadow = px(SHADOW_INSET);
        let client = matches!(decorations, Decorations::Client { .. });
        // Resize zones belong to client-side decorations and only when the window
        // is a normal floating one: maximized/fullscreen content reaches the edges
        // and the invisible zones would sit on the gear/close buttons and the
        // terminal's right band.
        let resizable = client && !window.is_maximized() && !window.is_fullscreen();
        if client {
            window.set_client_inset(shadow);
        } else {
            window.set_client_inset(px(0.0));
        }
        let window_size = window.window_bounds().get_bounds().size;
        let band = px(RESIZE_BAND);

        div()
            .id("window-shell")
            .relative()
            .size_full()
            .child({
                // Global mouse listeners for divider drags. Registered from an
                // element's paint phase, which is where `window.on_mouse_event`
                // is allowed; the canvas itself draws nothing.
                let entity = cx.entity();
                canvas(
                    |_bounds, _window, _cx| {},
                    move |_bounds, _state, window, _cx| {
                        let move_entity = entity.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                            if !phase.bubble() {
                                return;
                            }
                            move_entity.update(cx, |app, cx| {
                                if app.divider_drag.is_some() {
                                    app.update_divider_drag(event.position, cx);
                                }
                            });
                        });
                        let up_entity = entity.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                            if !phase.bubble() || event.button != MouseButton::Left {
                                return;
                            }
                            up_entity.update(cx, |app, cx| {
                                if app.divider_drag.take().is_some() {
                                    cx.notify();
                                }
                            });
                        });
                    },
                )
                .absolute()
                .size_full()
            })
            .child(
                div()
                    .id("window-backdrop")
                    .flex()
                    .flex_col()
                    .size_full()
                    .bg(rgb(BG))
                    .when(client, |div| div.p(shadow).rounded(px(8.0)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_this, event: &MouseDownEvent, window, _cx| {
                            if !matches!(window.window_decorations(), Decorations::Client { .. })
                                || window.is_maximized()
                                || window.is_fullscreen()
                            {
                                return;
                            }
                            let size = window.window_bounds().get_bounds().size;
                            if let Some(edge) =
                                aspi_k_view::edge_at(event.position, size, RESIZE_BAND)
                            {
                                window.start_window_resize(edge);
                            }
                        }),
                    )
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                        this.on_key(event, cx);
                    }))
                    .child(
                        // Tab strip + window controls. This row is also the drag handle.
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_between()
                            .px_2()
                            .py_1()
                            .border_b_1()
                            .border_color(rgb(0x001c_2633))
                            .font_family(FONT)
                            .text_sm()
                            .text_color(rgb(DIM))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseDownEvent, window, _cx| {
                                    if event.click_count == 2 {
                                        // Double-click the titlebar: toggle maximize
                                        // (Wayland/X11) or zoom (macOS).
                                        this.should_move = false;
                                        window.zoom_window();
                                    } else {
                                        this.should_move = true;
                                    }
                                }),
                            )
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, _event: &MouseUpEvent, _window, _cx| {
                                    this.should_move = false;
                                }),
                            )
                            .on_mouse_move(cx.listener(
                                |this, event: &MouseMoveEvent, window, _cx| {
                                    if event.pressed_button != Some(MouseButton::Left) {
                                        this.should_move = false;
                                        return;
                                    }
                                    if this.should_move {
                                        this.should_move = false;
                                        window.start_window_move();
                                    }
                                },
                            ))
                            .child(self.render_strip(cx))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .id("window-settings")
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .mr(px(4.0))
                                            .rounded(px(4.0))
                                            .cursor(CursorStyle::PointingHand)
                                            .hover(|s| {
                                                s.bg(rgb(0x0031_3d4f)).text_color(rgb(0x00ff_ffff))
                                            })
                                            .on_click(cx.listener(|this, _event, _window, cx| {
                                                this.settings_open = !this.settings_open;
                                                cx.notify();
                                            }))
                                            .child("⚙"),
                                    )
                                    .child(
                                        div()
                                            .id("window-close")
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .w(px(22.0))
                                            .h(px(22.0))
                                            .rounded(px(4.0))
                                            .cursor(CursorStyle::PointingHand)
                                            .hover(|s| {
                                                s.bg(rgb(0x00c0_4040)).text_color(rgb(0x00ff_ffff))
                                            })
                                            .on_click(cx.listener(|this, _event, window, cx| {
                                                this.save_session();
                                                let _ = cx;
                                                window.remove_window();
                                            }))
                                            .child("×"),
                                    ),
                            ),
                    )
                    .child({
                        let tree = self.active_tab().tree.root().clone();
                        self.render_tree(&tree, &[], cx)
                    }),
            )
            .when(self.profile_prompt.is_some(), |shell| {
                shell.child(self.render_profile_prompt())
            })
            .when(self.layout_prompt.is_some(), |shell| {
                shell.child(self.render_layout_prompt())
            })
            .when(self.commands.is_some(), |shell| {
                shell.child(self.render_commands(cx))
            })
            .when(self.settings_open, |shell| {
                shell.child(self.render_settings(cx))
            })
            .when_some(self.menu, |shell, (pane, selected, x, y)| {
                let rows: Vec<_> = MENU_ITEMS
                    .iter()
                    .enumerate()
                    .map(|(index, label)| {
                        // The row needs an id: without a hitbox GPUI never routes a
                        // click to it, which is why the menu looked unclickable.
                        div()
                            .id(SharedString::from(format!("menu-{index}")))
                            .px_3()
                            .py_1()
                            .rounded(px(4.0))
                            .cursor(CursorStyle::PointingHand)
                            .bg(rgb(if index == selected {
                                0x0031_3d4f
                            } else {
                                TAB_IDLE
                            }))
                            .text_color(rgb(if index == selected { 0x00ff_ffff } else { DIM }))
                            .hover(|s| s.bg(rgb(0x0026_3345)))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.menu = None;
                                this.run_menu_item(pane, index, cx);
                            }))
                            .child(SharedString::from(*label))
                    })
                    .collect();
                shell.child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_2()
                        .min_w(px(160.0))
                        .rounded(px(8.0))
                        .bg(rgb(0x0013_1a24))
                        .border_1()
                        .border_color(rgb(0x002a_3442))
                        .font_family(FONT)
                        .text_sm()
                        // Dismiss only on clicks *outside* the menu. Doing this on
                        // the backdrop's mouse-down (as before) fires before the
                        // row's on_click, unmounts the menu and swallows the click.
                        .on_mouse_down_out(cx.listener(|this, _event, _window, cx| {
                            this.menu = None;
                            cx.notify();
                        }))
                        .children(rows),
                )
            })
            .when_some(self.picker, |shell, selected| {
                shell.child(self.render_picker(selected, cx))
            })
            .when_some(
                self.search
                    .as_ref()
                    .map(|s| (s.query.clone(), s.matches.len(), s.current)),
                |shell, (query, total, current)| {
                    let label = if query.is_empty() {
                        "Find: ".to_string()
                    } else if total == 0 {
                        format!("Find: {query}  (no matches)")
                    } else {
                        format!("Find: {query}  ({}/{total})", current + 1)
                    };
                    shell.child(
                        div()
                            .absolute()
                            .right(px(20.0))
                            .top(px(56.0))
                            .px_3()
                            .py_1()
                            .rounded(px(6.0))
                            .bg(rgb(0x0013_1a24))
                            .border_1()
                            .border_color(rgb(0x002a_3442))
                            .font_family(FONT)
                            .text_sm()
                            .text_color(rgb(0x00d6_dde8))
                            .child(SharedString::from(label)),
                    )
                },
            )
            .when(resizable, |shell| {
                shell
                    .child(zone(
                        ResizeEdge::Top,
                        px(0.0),
                        px(0.0),
                        window_size.width,
                        band,
                        CursorStyle::ResizeUpDown,
                    ))
                    .child(zone(
                        ResizeEdge::Bottom,
                        px(0.0),
                        window_size.height - band,
                        window_size.width,
                        band,
                        CursorStyle::ResizeUpDown,
                    ))
                    .child(zone(
                        ResizeEdge::Left,
                        px(0.0),
                        px(0.0),
                        band,
                        window_size.height,
                        CursorStyle::ResizeLeftRight,
                    ))
                    .child(zone(
                        ResizeEdge::Right,
                        window_size.width - band,
                        px(0.0),
                        band,
                        window_size.height,
                        CursorStyle::ResizeLeftRight,
                    ))
                    .child(zone(
                        ResizeEdge::TopLeft,
                        px(0.0),
                        px(0.0),
                        band,
                        band,
                        CursorStyle::ResizeUpLeftDownRight,
                    ))
                    .child(zone(
                        ResizeEdge::TopRight,
                        window_size.width - band,
                        px(0.0),
                        band,
                        band,
                        CursorStyle::ResizeUpRightDownLeft,
                    ))
                    .child(zone(
                        ResizeEdge::BottomLeft,
                        px(0.0),
                        window_size.height - band,
                        band,
                        band,
                        CursorStyle::ResizeUpLeftDownRight,
                    ))
                    .child(zone(
                        ResizeEdge::BottomRight,
                        window_size.width - band,
                        window_size.height - band,
                        band,
                        band,
                        CursorStyle::ResizeUpRightDownLeft,
                    ))
            })
    }
}

/// A transparent border zone: shows the resize cursor and starts a resize on press.
fn zone(
    edge: ResizeEdge,
    left: gpui::Pixels,
    top: gpui::Pixels,
    width: gpui::Pixels,
    height: gpui::Pixels,
    cursor: CursorStyle,
) -> impl IntoElement {
    div()
        .absolute()
        .left(left)
        .top(top)
        .w(width)
        .h(height)
        .cursor(cursor)
        .on_mouse_down(MouseButton::Left, move |_event, window, _cx| {
            window.start_window_resize(edge);
        })
}

fn main() {
    application().run(|cx: &mut App| {
        // `ASPI_FONTS=1` dumps what GPUI can actually see.
        if std::env::var_os("ASPI_FONTS").is_some() {
            let mut names = cx.text_system().all_font_names();
            names.sort();
            eprintln!("aspi-k: {} fonts visible to GPUI", names.len());
            for name in names
                .iter()
                .filter(|n| n.to_lowercase().contains("mono"))
                .take(20)
            {
                eprintln!("  {name}");
            }
        }

        let bounds = Bounds::centered(None, size(px(900.0), px(560.0)), cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Opaque,
                // GNOME ignores xdg-decoration; the Server default gives no chrome.
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            },
            |_, cx| cx.new(TerminalApp::new),
        );

        cx.spawn(async move |cx| match opening.await {
            Ok(handle) => {
                if std::env::var_os("ASPI_RESIZE_TEST").is_some() {
                    cx.spawn(async move |cx| {
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        let _ = handle.update(cx, |_, window, cx| {
                            eprintln!("aspi-k resize-test: before {:?}", window.bounds().size);
                            window.resize(size(px(760.0), px(430.0)));
                            cx.notify();
                        });
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        let _ = handle.update(cx, |_, window, _| {
                            eprintln!("aspi-k resize-test: after  {:?}", window.bounds().size);
                        });
                    })
                    .detach();
                }

                let _ = handle.update(cx, |view, window, cx| {
                    window.activate_window();
                    let focus = view.focus.clone();
                    window.focus(&focus, cx);
                });
            }
            Err(err) => {
                eprintln!("aspi-k: could not open a window: {err:#}");
                eprintln!(
                    "aspi-k: session is {} / {}; if you are on Wayland, try\n        \
                     WAYLAND_DISPLAY= DISPLAY=:0 aspi-k   (X11/XWayland)",
                    std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "?".into()),
                    std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "?".into()),
                );
            }
        })
        .detach();
    });
}

/// IME support: the operating system's input method (IBus/Fcitx, macOS, Windows)
/// sends a composition session — preedit text that is still being edited, then
/// committed text. Without this trait implemented, a CJK input method has nothing
/// to talk to and typing produces nothing at all.
///
/// A terminal has no editable buffer of its own to offer the IME: the program on
/// the other side of the pty owns the line. So we report no text, no selection and
/// no marked range, and treat the committed string as input to send to the pty.
impl EntityInputHandler for TerminalApp {
    fn text_for_range(
        &mut self,
        _range: std::ops::Range<usize>,
        _adjusted: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    /// The IME committed `text`: send it to the program.
    fn replace_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            return;
        }
        // A bare ASCII character also arrives through this handler (GPUI routes
        // key text to the input handler), but `on_key` has already sent it.
        let mut chars = text.chars();
        if let (Some(c), None) = (chars.next(), chars.next())
            && c.is_ascii()
            && !c.is_control()
        {
            return;
        }
        if stats_enabled() {
            eprintln!("aspi-k ime: commit {text:?}");
        }
        let prepared = self.active().term.prepare_paste(text);
        self.active_mut().write(prepared.as_bytes());
    }

    /// Composition update. The terminal cannot show preedit inside the child's
    /// output, so it is ignored — the text arrives here again once committed.
    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<std::ops::Range<usize>>,
        _new_text: &str,
        _new_selected_range: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        _element_bounds: Bounds<gpui::Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<gpui::Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<gpui::Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Keystroke;

    fn bytes(spec: &'static str) -> Option<Vec<u8>> {
        TerminalApp::encode_key(&Keystroke::parse(spec).expect("valid keystroke"))
    }

    #[test]
    fn printable_characters_pass_through() {
        assert_eq!(bytes("a").as_deref(), Some(b"a".as_slice()));
        assert_eq!(bytes("shift-a").as_deref(), Some(b"A".as_slice()));
    }

    #[test]
    fn enter_sends_carriage_return_not_newline() {
        // A terminal's Enter is CR. Sending LF instead makes shells double-space.
        assert_eq!(bytes("enter").as_deref(), Some(b"\r".as_slice()));
    }

    #[test]
    fn backspace_sends_del() {
        assert_eq!(bytes("backspace").as_deref(), Some([0x7f].as_slice()));
    }

    #[test]
    fn escape_and_arrows_are_csi_sequences() {
        assert_eq!(bytes("escape").as_deref(), Some([0x1b].as_slice()));
        assert_eq!(bytes("up").as_deref(), Some(b"\x1b[A".as_slice()));
        assert_eq!(bytes("left").as_deref(), Some(b"\x1b[D".as_slice()));
    }

    #[test]
    fn ctrl_letters_become_control_codes() {
        assert_eq!(bytes("ctrl-c").as_deref(), Some([0x03].as_slice()));
        assert_eq!(bytes("ctrl-d").as_deref(), Some([0x04].as_slice()));
        assert_eq!(bytes("ctrl-a").as_deref(), Some([0x01].as_slice()));
    }

    #[test]
    fn alt_prefixes_escape() {
        assert_eq!(bytes("alt-b").as_deref(), Some(b"\x1bb".as_slice()));
    }

    #[test]
    fn titles_are_stripped_of_control_characters() {
        assert_eq!(display_title("vi\x07m\nREADME"), "vi m README");
        assert_eq!(display_title("  a   b  "), "a b");
    }

    #[test]
    fn long_titles_are_clamped() {
        let long = "x".repeat(200);
        let shown = display_title(&long);
        assert_eq!(shown.chars().count(), TITLE_MAX_CHARS);
        assert!(shown.ends_with('…'));
    }

    #[test]
    fn short_titles_are_untouched() {
        assert_eq!(display_title("vim README.md"), "vim README.md");
    }

    #[test]
    fn tab_sends_tab() {
        assert_eq!(bytes("tab").as_deref(), Some(b"\t".as_slice()));
    }
}

#[cfg(test)]
mod keymap_tests {
    use super::*;

    fn ks(control: bool, alt: bool, shift: bool, key: &str) -> gpui::Keystroke {
        gpui::Keystroke {
            modifiers: gpui::Modifiers {
                control,
                alt,
                shift,
                platform: false,
                function: false,
            },
            key: key.to_string(),
            key_char: None,
        }
    }

    #[test]
    fn chord_matches_modifiers_and_keys() {
        assert!(chord_matches("ctrl-shift-t", &ks(true, false, true, "t")));
        assert!(!chord_matches("ctrl-shift-t", &ks(true, false, false, "t")));
        assert!(chord_matches("ctrl--", &ks(true, false, false, "-")));
        assert!(chord_matches("ctrl-=", &ks(true, false, false, "=")));
        assert!(chord_matches("alt-shift-up", &ks(false, true, true, "up")));
        assert!(!chord_matches("ctrl-0", &ks(true, false, true, "0")));
        assert!(chord_matches("ctrl-0", &ks(true, false, false, "0")));
    }

    #[test]
    fn every_default_chord_has_a_modifier() {
        for chord in aspi_k_config::default_keys().into_values() {
            if chord.is_empty() {
                continue;
            }
            assert!(
                chord.starts_with("ctrl-")
                    || chord.starts_with("alt-")
                    || chord.starts_with("shift-"),
                "unmodified default chord: {chord}"
            );
        }
    }
}
