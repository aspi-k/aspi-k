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
//! One task on the app's background executor ticks every [`POLL_ACTIVE_INTERVAL`], drains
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

mod buff;
mod cloud_sync;
mod session;
mod split;

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use aspi_k_config::{Config, Trigger, TriggerAction};
use aspi_k_pty::{Exit, Pty, PtyConfig, default_shell};
use aspi_k_view::{LayoutWatcher, RowCache, ShapedCache, TerminalView};
use aspi_k_vt::{
    MouseEncoding, MouseReporting, Palette, Progress, SearchMatch, Snapshot, Terminal,
};
use gpui::{
    App, Bounds, Context, CursorStyle, Decorations, ElementInputHandler, EntityInputHandler,
    FocusHandle, KeyDownEvent, KeyUpEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Render, ResizeEdge, Role, SharedString, Subscription, Toggled, UTF16Selection,
    Window, WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowOptions, canvas, div, prelude::*, px, rgb, size,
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
const FONT: &str = aspi_k_config::DEFAULT_FONT_FAMILY;

/// Active drain cadence: one frame at 120 Hz is 8.3 ms.
const POLL_ACTIVE_INTERVAL: Duration = Duration::from_millis(8);
/// Idle timeout when no PTY/output wake arrives. Output, key input and IPC wake
/// the poll task immediately, so this timer only drives cursor blink, config
/// reload checks, session persistence and tunnel retries (10 wakeups/s).
const POLL_IDLE_INTERVAL: Duration = Duration::from_millis(100);
/// Stay on the active cadence for this long after pty output or user input.
/// Kept short: after a prompt/keystroke burst the poll task drops back to the
/// idle cadence quickly, cutting idle wakeups without adding output latency.
const POLL_BACKOFF_AFTER: Duration = Duration::from_millis(300);
/// User input keeps the fast cadence for this long (echo/rendering latency).
const POLL_INPUT_WINDOW: Duration = Duration::from_millis(300);
/// Session persistence cadence (time-based, not per tick).
const SESSION_INTERVAL: Duration = Duration::from_secs(2);

/// Event-driven wakeup shared by PTY reader threads, serial readers, key input
/// and IPC. The async poll task awaits this signal instead of waking on a fast
/// timer while the terminal is idle.
struct WakeState {
    generation: u64,
    wakers: Vec<(u64, std::task::Waker)>,
}

static NEXT_WAITER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct WakeSignal {
    state: std::sync::Mutex<WakeState>,
}

impl WakeSignal {
    const fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(WakeState {
                generation: 0,
                wakers: Vec::new(),
            }),
        }
    }

    fn notify(&self) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.generation = state.generation.wrapping_add(1);
        for (_, waker) in state.wakers.drain(..) {
            waker.wake();
        }
    }

    fn wait(&self) -> WaitWake<'_> {
        let generation = self.state.lock().map(|state| state.generation).unwrap_or(0);
        WaitWake {
            signal: self,
            id: NEXT_WAITER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            seen: generation,
        }
    }
}

struct WaitWake<'a> {
    signal: &'a WakeSignal,
    id: u64,
    seen: u64,
}

impl std::future::Future for WaitWake<'_> {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        let Ok(mut state) = self.signal.state.lock() else {
            return std::task::Poll::Ready(());
        };
        if state.generation != self.seen {
            self.seen = state.generation;
            std::task::Poll::Ready(())
        } else {
            if let Some((_, waker)) = state.wakers.iter_mut().find(|(id, _)| *id == self.id) {
                *waker = cx.waker().clone();
            } else {
                state.wakers.push((self.id, cx.waker().clone()));
            }
            std::task::Poll::Pending
        }
    }
}

impl Drop for WaitWake<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.signal.state.lock() {
            state.wakers.retain(|(id, _)| *id != self.id);
        }
    }
}

/// Shared wake handle for all panes/windows in this process.
static POLL_WAKE: WakeSignal = WakeSignal::new();

/// Width of the client-side decoration shadow inset, in pixels.
const SHADOW_INSET: f32 = 8.0;

/// Thickness of the border band that shows a resize cursor and starts a resize.
const RESIZE_BAND: f32 = SHADOW_INSET + 6.0;

/// Thickness of split dividers in pixels (must match `render_tree`).
const DIVIDER_SIZE: f32 = 4.0;

/// Upper bound on how much pty output one tick consumes per tab (invariant I7).
const MAX_CHUNKS_PER_TICK: usize = 64;
const MAX_BYTES_PER_TICK: usize = 256 * 1024;

/// Grid size used for the very first frame, before layout has been measured.
/// Set by the single-instance Unix-socket listener when `aspi-k --toggle` runs.
static TOGGLE_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a GPUI window appearance represents a dark system theme.
fn appearance_is_dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// Map an OSC 22 pointer shape name to a GPUI cursor style.
fn pointer_cursor_for_shape(shape: Option<&str>) -> gpui::CursorStyle {
    use gpui::CursorStyle;
    match shape.unwrap_or_default() {
        "text" | "ibeam" => CursorStyle::IBeam,
        "pointer" | "hand" | "hand2" => CursorStyle::PointingHand,
        "crosshair" => CursorStyle::Crosshair,
        "move" | "grab" => CursorStyle::OpenHand,
        "grabbing" | "grabbing-hand" => CursorStyle::ClosedHand,
        "not-allowed" | "no-drop" => CursorStyle::OperationNotAllowed,
        "alias" | "link" => CursorStyle::DragLink,
        "copy" => CursorStyle::DragCopy,
        "ew-resize" | "col-resize" => CursorStyle::ResizeLeftRight,
        "ns-resize" | "row-resize" => CursorStyle::ResizeUpDown,
        "w-resize" => CursorStyle::ResizeLeft,
        "e-resize" => CursorStyle::ResizeRight,
        "n-resize" => CursorStyle::ResizeUp,
        "s-resize" => CursorStyle::ResizeDown,
        "nesw-resize" => CursorStyle::ResizeUpLeftDownRight,
        "nwse-resize" => CursorStyle::ResizeUpRightDownLeft,
        "vertical-text" => CursorStyle::IBeamCursorForVerticalLayout,
        "default" | "auto" | "arrow" => CursorStyle::Arrow,
        // Unrecognized/absent shape falls back to the terminal's text cursor.
        _ => CursorStyle::IBeam,
    }
}

const MAX_TRIGGER_LINE_BYTES: usize = 4096;
const TRIGGER_MAX_TEXT_CHARS: usize = 512;

/// One compiled, enabled output trigger.
struct CompiledTrigger {
    regex: regex::Regex,
    action: TriggerAction,
    title: String,
    body: String,
}

fn compile_triggers(triggers: &[Trigger]) -> Vec<CompiledTrigger> {
    triggers
        .iter()
        .filter(|trigger| trigger.enabled)
        .filter_map(|trigger| {
            let regex = match regex::Regex::new(&trigger.pattern) {
                Ok(regex) => regex,
                Err(err) => {
                    eprintln!("aspi-k: invalid trigger regex {:?}: {err}", trigger.pattern);
                    return None;
                }
            };
            Some(CompiledTrigger {
                regex,
                action: trigger.action,
                title: if trigger.title.is_empty() {
                    "Trigger".to_string()
                } else {
                    trigger.title.clone()
                },
                body: if trigger.body.is_empty() {
                    "$0".to_string()
                } else {
                    trigger.body.clone()
                },
            })
        })
        .collect()
}

/// Interpolate `$0`/`$1`..`$9` captures (and `$$` for a literal `$`) in a
/// trigger title/body template, bounded to [`TRIGGER_MAX_TEXT_CHARS`].
fn expand_trigger_template(template: &str, caps: &regex::Captures<'_>) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && i + 1 < chars.len() {
            let next = chars[i + 1];
            if next == '$' {
                out.push('$');
                i += 2;
                continue;
            }
            if let Some(digit) = next.to_digit(10)
                && let Some(found) = caps.get(digit as usize)
            {
                out.push_str(found.as_str());
                i += 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    if out.chars().count() > TRIGGER_MAX_TEXT_CHARS {
        out.chars().take(TRIGGER_MAX_TEXT_CHARS).collect()
    } else {
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TriggerEvent {
    action: TriggerAction,
    title: String,
    body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum StripState {
    #[default]
    Ground,
    Esc,
    EscSkip,
    Csi,
    Osc,
    OscEsc,
    Dcs,
    DcsEsc,
    Apc,
    ApcEsc,
}

/// Streams terminal bytes into ANSI-stripped lines and matches output triggers
/// with a per-trigger cooldown. State is bounded and per-pane.
#[derive(Debug, Default)]
struct TriggerStream {
    state: StripState,
    line: Vec<u8>,
    last_scanned: Vec<u8>,
    last_fired: Vec<Option<Instant>>,
}

impl TriggerStream {
    fn feed(&mut self, bytes: &[u8], triggers: &[CompiledTrigger], events: &mut Vec<TriggerEvent>) {
        self.feed_at(bytes, triggers, Instant::now(), events);
    }

    fn feed_at(
        &mut self,
        bytes: &[u8],
        triggers: &[CompiledTrigger],
        now: Instant,
        events: &mut Vec<TriggerEvent>,
    ) {
        for &byte in bytes {
            match self.state {
                StripState::Ground => match byte {
                    0x1b => self.state = StripState::Esc,
                    b'\n' => {
                        self.scan_current(triggers, now, events);
                        self.line.clear();
                        self.last_scanned.clear();
                    }
                    b'\r' => {}
                    b'\t' => self.push_text(b' '),
                    0x00..=0x1f | 0x7f => {}
                    _ => self.push_text(byte),
                },
                StripState::Esc => match byte {
                    b'[' => self.state = StripState::Csi,
                    b']' => self.state = StripState::Osc,
                    b'P' => self.state = StripState::Dcs,
                    b'_' | b'^' => self.state = StripState::Apc,
                    b'(' | b')' | b'*' | b'+' => self.state = StripState::EscSkip,
                    0x1b => {}
                    _ => self.state = StripState::Ground,
                },
                StripState::EscSkip => {
                    self.state = if byte == 0x1b {
                        StripState::Esc
                    } else {
                        StripState::Ground
                    };
                }
                StripState::Csi => match byte {
                    0x40..=0x7e => self.state = StripState::Ground,
                    0x1b => self.state = StripState::Esc,
                    _ => {}
                },
                StripState::Osc => match byte {
                    0x07 => self.state = StripState::Ground,
                    0x1b => self.state = StripState::OscEsc,
                    _ => {}
                },
                StripState::OscEsc => {
                    self.state = if byte == b'\\' {
                        StripState::Ground
                    } else if byte == 0x1b {
                        StripState::OscEsc
                    } else {
                        StripState::Osc
                    };
                }
                StripState::Dcs => {
                    if byte == 0x1b {
                        self.state = StripState::DcsEsc;
                    }
                }
                StripState::DcsEsc => {
                    self.state = if byte == b'\\' {
                        StripState::Ground
                    } else if byte == 0x1b {
                        StripState::DcsEsc
                    } else {
                        StripState::Dcs
                    };
                }
                StripState::Apc => {
                    if byte == 0x1b {
                        self.state = StripState::ApcEsc;
                    }
                }
                StripState::ApcEsc => {
                    self.state = if byte == b'\\' {
                        StripState::Ground
                    } else if byte == 0x1b {
                        StripState::ApcEsc
                    } else {
                        StripState::Apc
                    };
                }
            }
        }
        if !self.line.is_empty() && self.line != self.last_scanned {
            self.last_scanned = self.line.clone();
            self.scan_current(triggers, now, events);
        }
    }

    fn push_text(&mut self, byte: u8) {
        if self.line.len() >= MAX_TRIGGER_LINE_BYTES {
            let drop = MAX_TRIGGER_LINE_BYTES / 2;
            self.line.drain(..drop);
        }
        self.line.push(byte);
    }

    fn scan_current(
        &mut self,
        triggers: &[CompiledTrigger],
        now: Instant,
        events: &mut Vec<TriggerEvent>,
    ) {
        if triggers.is_empty() || self.line.is_empty() {
            return;
        }
        if self.last_fired.len() != triggers.len() {
            self.last_fired.resize(triggers.len(), None);
        }
        let text = String::from_utf8_lossy(&self.line);
        for (index, trigger) in triggers.iter().enumerate() {
            let Some(caps) = trigger.regex.captures(&text) else {
                continue;
            };
            if let Some(last) = self.last_fired[index]
                && now.duration_since(last) < Duration::from_secs(2)
            {
                continue;
            }
            self.last_fired[index] = Some(now);
            events.push(TriggerEvent {
                action: trigger.action,
                title: expand_trigger_template(&trigger.title, &caps),
                body: expand_trigger_template(&trigger.body, &caps),
            });
        }
    }
}

/// One-shot launch overrides from the CLI (`-d`, `-e`, `--profile`, `--title`).
#[derive(Debug, Clone, Default)]
struct LaunchOptions {
    profile: Option<String>,
    cwd: Option<std::path::PathBuf>,
    title: Option<String>,
    command: Option<Vec<String>>,
}

impl LaunchOptions {
    fn is_active(&self) -> bool {
        self.profile.is_some()
            || self.cwd.is_some()
            || self.title.is_some()
            || self.command.is_some()
    }
}

static LAUNCH_OPTIONS: std::sync::OnceLock<LaunchOptions> = std::sync::OnceLock::new();

/// Set when a bell should request OS window attention.
static ATTENTION_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Set when the active window should close (after optional confirmation).
static CLOSE_WINDOW_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// One command received over the instance Unix socket plus an optional reply
/// channel written back to the requesting CLI.
struct IpcRequest {
    command: String,
    reply: Option<std::sync::mpsc::SyncSender<String>>,
}

/// Commands received over the instance Unix socket, drained by the poll task.
static IPC_QUEUE: std::sync::Mutex<std::collections::VecDeque<IpcRequest>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

#[cfg(any(unix, windows))]
fn ipc_push(command: String, reply: Option<std::sync::mpsc::SyncSender<String>>) {
    if let Ok(mut queue) = IPC_QUEUE.lock() {
        queue.push_back(IpcRequest { command, reply });
        if queue.len() > 64 {
            queue.pop_front();
        }
    }
    POLL_WAKE.notify();
}

fn ipc_take() -> Vec<IpcRequest> {
    IPC_QUEUE
        .lock()
        .map(|mut queue| queue.drain(..).collect())
        .unwrap_or_default()
}

fn ipc_b64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = ((u32::from(b[0])) << 16) | ((u32::from(b[1])) << 8) | u32::from(b[2]);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn ipc_b64_decode(text: &str) -> Option<Vec<u8>> {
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
        let n = ((u32::from(v0)) << 18)
            | ((u32::from(v1)) << 12)
            | ((u32::from(v2)) << 6)
            | u32::from(v3);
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

const COLS: u16 = 100;
const ROWS: u16 = 30;

fn stats_enabled() -> bool {
    std::env::var_os("ASPI_STATS").is_some()
}

/// Cadence for the background drain/blink/session task.
fn poll_interval(since_activity: Duration) -> Duration {
    if since_activity < POLL_BACKOFF_AFTER {
        POLL_ACTIVE_INTERVAL
    } else {
        POLL_IDLE_INTERVAL
    }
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

/// Sanitize/truncate an OSC 1337 badge for the tab strip.
fn display_badge(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= 18 {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(17).collect();
    out.push('…');
    out
}

/// Split an SSH destination `[user@]host[:port]` into the argument handed to
/// `ssh` and an optional port (`-p`). Handles bracketed IPv6 literals.
fn parse_ssh_target(target: &str) -> (String, Option<String>) {
    let target = target.trim();
    if let Some(rest) = target.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        let host = format!("[{}]", &rest[..end]);
        let after = &rest[end + 1..];
        let port = after
            .strip_prefix(':')
            .map(str::trim)
            .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            .map(str::to_string);
        return (host, port);
    }
    if let Some((host, port)) = target.rsplit_once(':')
        && !host.contains(':')
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
    {
        return (host.to_string(), Some(port.to_string()));
    }
    (target.to_string(), None)
}

/// Parse a shell-like argument string, honouring single/double quotes and
/// backslash escapes. Used by the profile editor for `args` fields.
fn parse_arg_list(raw: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else if ch == '\\' && q == '"' {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => {
                    in_token = true;
                    quote = Some(ch);
                }
                '\\' => {
                    in_token = true;
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                c if c.is_whitespace() => {
                    if in_token {
                        args.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                c => {
                    in_token = true;
                    current.push(c);
                }
            },
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in args".to_string());
    }
    if in_token {
        args.push(current);
    }
    Ok(args)
}

/// Expand a leading `~` for a theme import path preview check.
fn expand_tilde(path: &str) -> String {
    aspi_k_config::expand_home(path)
}

/// Find URL/path-like tokens in a visible row, returning `(start_col, end_col, target)`.
fn scan_row_hints(text: &str) -> Vec<(usize, usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        let token: String = chars[start..i].iter().collect();
        let trimmed =
            token.trim_end_matches([',', '.', ';', ':', '!', '?', ')', ']', '}', '\'', '"']);
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let target = if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("file://")
        {
            Some(trimmed.to_string())
        } else if lower.starts_with("www.") {
            Some(format!("https://{trimmed}"))
        } else if trimmed.starts_with("~/") || trimmed.starts_with('/') {
            let expanded = expand_tilde(trimmed);
            std::path::Path::new(&expanded)
                .exists()
                .then(|| trimmed.to_string())
        } else {
            None
        };
        if let Some(target) = target {
            let end = start + trimmed.chars().count();
            out.push((start, end, target));
        }
    }
    out
}

/// One character per grid column (wide-glyph spacer cells appear as spaces).
fn row_chars(snapshot: &Snapshot, row: usize) -> Vec<char> {
    (0..snapshot.cols)
        .map(|col| snapshot.cell(row, col).map_or(' ', |cell| cell.ch))
        .collect()
}

fn is_smart_token_char(ch: char) -> bool {
    !ch.is_whitespace()
        && !matches!(
            ch,
            '"' | '\'' | '`' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '!'
        )
}

fn looks_like_smart_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("ftp://")
        || lower.starts_with("www.")
    {
        return true;
    }
    if token.contains('@') && token.contains('.') {
        return true;
    }
    if token.contains('/') {
        return true;
    }
    // IPv4 / host:port style tokens.
    token.contains('.')
        && token
            .chars()
            .all(|ch| ch.is_ascii_digit() || matches!(ch, '.' | ':'))
}

fn smart_selection_span(chars: &[char], col: usize) -> (usize, usize) {
    if chars.is_empty() {
        return (0, 0);
    }
    let col = col.min(chars.len() - 1);
    if is_smart_token_char(chars[col]) {
        let mut start = col;
        while start > 0 && is_smart_token_char(chars[start - 1]) {
            start -= 1;
        }
        let mut end = col + 1;
        while end < chars.len() && is_smart_token_char(chars[end]) {
            end += 1;
        }
        let token_start = start;
        let mut token_end = end;
        while token_end > token_start && matches!(chars[token_end - 1], '.' | ':' | '?' | ',') {
            token_end -= 1;
        }
        if token_start < token_end && token_start <= col && col < token_end {
            let token: String = chars[token_start..token_end].iter().collect();
            if looks_like_smart_token(&token) {
                return (token_start, token_end - 1);
            }
        }
    }
    // Fallback: word characters around the click; punctuation selects one cell.
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '-';
    if is_word(chars[col]) {
        let mut ws = col;
        while ws > 0 && is_word(chars[ws - 1]) {
            ws -= 1;
        }
        let mut we = col + 1;
        while we < chars.len() && is_word(chars[we]) {
            we += 1;
        }
        (ws, we - 1)
    } else {
        (col, col)
    }
}

fn line_selection_span(chars: &[char]) -> (usize, usize) {
    let Some(last) = chars.iter().rposition(|ch| *ch != ' ') else {
        return (0, 0);
    };
    (0, last)
}

fn hint_label(index: usize) -> String {
    const ALPHABET: &[u8; 26] = b"abcdefghijklmnopqrstuvwxyz";
    if index < 26 {
        String::from(ALPHABET[index] as char)
    } else {
        let n = index - 26;
        format!(
            "{}{}",
            ALPHABET[(n / 26) % 26] as char,
            ALPHABET[n % 26] as char
        )
    }
}

/// Live validation warning shown under an open settings form before Enter saves.
/// Parse the Font form's symbol-map field: semicolon-separated
/// `U+E0A0-U+E0A3=Symbols Nerd Font; U+2500=DejaVu Sans Mono` entries.
fn parse_symbol_map_form(text: &str) -> Result<std::collections::BTreeMap<String, String>, String> {
    let mut map = std::collections::BTreeMap::new();
    for entry in text.split(';') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((ranges, family)) = entry.split_once('=') else {
            return Err(format!("symbol map entry {entry:?} must be RANGE=Family"));
        };
        let ranges = ranges.trim();
        let family = family.trim();
        if ranges.is_empty() || family.is_empty() {
            return Err(format!(
                "symbol map entry {entry:?} needs both ranges and family"
            ));
        }
        for part in ranges.split(',') {
            if aspi_k_config::parse_unicode_range(part).is_none() {
                return Err(format!("invalid Unicode range {part:?}"));
            }
        }
        map.insert(ranges.to_string(), family.to_string());
    }
    Ok(map)
}

/// Parse the Profile form's startup-commands field (`\n`-separated).
fn parse_startup_commands_form(raw: &str) -> Vec<String> {
    raw.replace("\\n", "\n")
        .lines()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .take(32)
        .map(|command| command.chars().take(1024).collect())
        .collect()
}

fn format_startup_commands_form(commands: &[String]) -> String {
    commands
        .iter()
        .map(|command| command.replace('\n', "\\n"))
        .collect::<Vec<_>>()
        .join("\\n")
}

/// Parse the Triggers form field: entries separated by `;`, each structured as
/// `pattern|action|enabled|title|body` (action/bool/title/body optional).
fn parse_triggers_form(text: &str) -> Result<Vec<Trigger>, String> {
    let mut triggers = Vec::new();
    for entry in text.split(';') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        if triggers.len() >= 32 {
            return Err("too many triggers (max 32)".to_string());
        }
        let parts: Vec<&str> = entry.splitn(5, '|').map(str::trim).collect();
        let pattern = parts.first().copied().unwrap_or("");
        if pattern.is_empty() {
            return Err("trigger pattern cannot be empty".to_string());
        }
        if pattern.len() > 512 {
            return Err("trigger pattern is too long (max 512 bytes)".to_string());
        }
        regex::Regex::new(pattern)
            .map_err(|err| format!("invalid trigger regex {pattern:?}: {err}"))?;
        let action = match parts
            .get(1)
            .copied()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "notify" => TriggerAction::Notify,
            "bell" => TriggerAction::Bell,
            "attention" => TriggerAction::Attention,
            other => {
                return Err(format!(
                    "trigger action {other:?} must be notify, bell or attention"
                ));
            }
        };
        let enabled = match parts
            .get(2)
            .copied()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "true" | "1" | "yes" | "on" => true,
            "false" | "0" | "no" | "off" => false,
            other => return Err(format!("trigger enabled {other:?} must be true or false")),
        };
        let title = parts
            .get(3)
            .copied()
            .filter(|value| !value.is_empty())
            .unwrap_or("Trigger")
            .to_string();
        let body = parts
            .get(4)
            .copied()
            .filter(|value| !value.is_empty())
            .unwrap_or("$0")
            .to_string();
        triggers.push(Trigger {
            pattern: pattern.to_string(),
            action,
            title,
            body,
            enabled,
        });
    }
    Ok(triggers)
}

fn form_warning(form: &ConfigForm, config: &Config) -> Option<String> {
    let field = |index: usize| {
        form.fields
            .get(index)
            .map(|field| field.value.trim())
            .unwrap_or("")
    };
    match &form.kind {
        FormKind::Profile { original } => {
            let name = field(0);
            if !name.is_empty()
                && original.as_deref() != Some(name)
                && config.profiles.contains_key(name)
            {
                return Some(format!("profile {name:?} already exists"));
            }
            if let Err(err) = parse_arg_list(field(4)) {
                return Some(err);
            }
            if let Err(err) = parse_env_list(field(6)) {
                return Some(err);
            }
            let tcp = field(13);
            if !tcp.is_empty()
                && (tcp.chars().any(char::is_whitespace)
                    || tcp.chars().any(char::is_control)
                    || !tcp.contains(':'))
            {
                return Some("TCP target must be host:port without whitespace".to_string());
            }
            let targets = usize::from(!field(2).is_empty())
                + usize::from(!field(7).is_empty())
                + usize::from(!tcp.is_empty());
            if targets > 1 {
                return Some(
                    "set only one of SSH target, serial device, or TCP target".to_string(),
                );
            }
            if !field(8).is_empty() && field(8).parse::<u32>().is_err() {
                return Some("baud must be a positive integer".to_string());
            }
            if field(8).parse::<u32>().is_ok_and(|baud| baud == 0) {
                return Some("baud must be greater than zero".to_string());
            }
            if let Err(err) = parse_forward_specs(field(9)) {
                return Some(err);
            }
            None
        }
        FormKind::Transfer { .. } => {
            if field(0).is_empty() {
                Some("local path cannot be empty".to_string())
            } else if field(1).is_empty() {
                Some("remote path cannot be empty".to_string())
            } else {
                None
            }
        }
        FormKind::Hotkey => {
            let chord = field(0);
            if chord.is_empty() {
                None
            } else if let Err(err) = chord.parse::<global_hotkey::hotkey::HotKey>() {
                Some(format!("invalid global hotkey: {err}"))
            } else {
                None
            }
        }
        FormKind::TabColors => {
            for (index, label) in [(0, "active color"), (1, "inactive color")] {
                let value = field(index);
                if !value.is_empty()
                    && let Err(err) = aspi_k_themes::parse_hex(value)
                {
                    return Some(format!("{label}: {err}"));
                }
            }
            None
        }
        FormKind::Triggers => parse_triggers_form(field(0)).err(),
        FormKind::CloudSync => {
            if let Err(err) = cloud_sync::parse_repo(field(0)) {
                return Some(err);
            }
            let branch = if field(1).is_empty() {
                "main"
            } else {
                field(1)
            };
            if let Err(err) = cloud_sync::validate_branch(branch) {
                return Some(err);
            }
            let token = field(2);
            if token.chars().any(char::is_whitespace) || token.chars().any(char::is_control) {
                return Some("GitHub token cannot contain whitespace".to_string());
            }
            None
        }
        FormKind::Font => {
            let family = field(0);
            if family.is_empty() {
                Some("font family cannot be empty".to_string())
            } else if !field(6).is_empty()
                && field(6)
                    .parse::<f32>()
                    .ok()
                    .is_none_or(|value| !value.is_finite() || !(1.0..=21.0).contains(&value))
            {
                Some("minimum contrast must be between 1.0 and 21.0".to_string())
            } else if let Err(err) = parse_symbol_map_form(field(7)) {
                Some(err)
            } else {
                field(2)
                    .split(',')
                    .map(str::trim)
                    .find(|spec| {
                        !spec.is_empty() && aspi_k_config::parse_font_feature(spec).is_none()
                    })
                    .map(|bad| {
                        format!("invalid font feature {bad:?} (examples: +ss01, -calt, smpl=2)")
                    })
            }
        }
        FormKind::Theme => {
            let import = field(0);
            if !import.is_empty() {
                let path = expand_tilde(import);
                let path = std::path::Path::new(&path);
                if !path.is_file() {
                    return Some(format!("theme import file not found: {import}"));
                }
                if let Err(err) = aspi_k_themes::import(path) {
                    return Some(format!("theme import: {err}"));
                }
            }
            match field(8).to_ascii_lowercase().as_str() {
                "" | "true" | "1" | "yes" | "on" | "false" | "0" | "no" | "off" => {}
                _ => return Some("follow system must be true or false".to_string()),
            }
            for (index, label) in [
                (1, "foreground"),
                (2, "background"),
                (3, "cursor"),
                (4, "selection"),
            ] {
                let value = field(index);
                if !value.is_empty()
                    && let Err(err) = aspi_k_themes::parse_hex(value)
                {
                    return Some(format!("{label}: {err}"));
                }
            }
            match parse_ansi_list(field(5)) {
                Err(err) => return Some(err),
                Ok(Some(colors)) => {
                    for (i, color) in colors.iter().enumerate() {
                        if let Err(err) = aspi_k_themes::parse_hex(color) {
                            return Some(format!("ANSI[{i}]: {err}"));
                        }
                    }
                }
                Ok(None) => {}
            }
            None
        }
    }
}

/// Other actions currently bound to the same chord (case-insensitive).
fn key_conflicts(
    keys: &std::collections::BTreeMap<String, String>,
    action: &str,
    chord: &str,
) -> Vec<String> {
    keys.iter()
        .filter(|(other, bound)| other.as_str() != action && bound.eq_ignore_ascii_case(chord))
        .map(|(other, _)| other.clone())
        .collect()
}

/// Process-wide background tunnel manager entry. Killed when the window closes.
struct TunnelProcess {
    profile: String,
    args: Vec<String>,
    child: Option<std::process::Child>,
    restarts: u8,
    next_retry: Option<Instant>,
}

impl Drop for TunnelProcess {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UpdateInfo {
    tag: String,
    asset_name: String,
    asset_url: String,
    checksum: Option<String>,
}

#[derive(Debug)]
enum UpdateOutcome {
    Checked(Result<Option<UpdateInfo>, String>),
    Installed(Result<String, String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateJobKind {
    ManualCheck,
    AutomaticCheck,
    Install,
}

#[derive(Debug)]
struct UpdateJob {
    kind: UpdateJobKind,
    rx: std::sync::mpsc::Receiver<UpdateOutcome>,
}

type CloudSyncInputs = (String, Vec<(String, Vec<session::SessionNode>)>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloudSyncJobKind {
    Check,
    Push,
    Pull,
}

#[derive(Debug)]
struct CloudCheckUi {
    remote: Option<cloud_sync::RemoteMeta>,
    plan: Option<Box<cloud_sync::ReviewPlan>>,
}

#[derive(Debug)]
enum CloudSyncOutcome {
    Checked {
        local_id: Option<String>,
        result: Result<CloudCheckUi, String>,
    },
    Pushed(Result<(String, cloud_sync::RemoteMeta, cloud_sync::SyncSnapshot), String>),
    PushConflict(Box<cloud_sync::ReviewPlan>),
    Reviewed(Result<Box<cloud_sync::ReviewPlan>, String>),
}

#[derive(Debug)]
struct CloudSyncJob {
    kind: CloudSyncJobKind,
    silent: bool,
    rx: std::sync::mpsc::Receiver<CloudSyncOutcome>,
}

#[derive(Debug)]
enum CloudPushWorker {
    Done {
        local_id: String,
        meta: cloud_sync::RemoteMeta,
        snapshot: Box<cloud_sync::SyncSnapshot>,
    },
    Conflict(Box<cloud_sync::ReviewPlan>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloudReviewPurpose {
    StartupCheck,
    ManualCheck,
    Pull,
    PushConflict,
}

#[derive(Debug, Clone)]
struct CloudReviewUi {
    plan: cloud_sync::ReviewPlan,
    purpose: CloudReviewPurpose,
    error: Option<String>,
}

#[derive(Debug, Clone)]
struct CloseReviewUi {
    lines: Vec<String>,
    can_push: bool,
}

#[derive(Debug)]
enum CloudLoginOutcome {
    CodeReady(cloud_sync::DeviceCode),
    Completed(Result<cloud_sync::LoginSetup, String>),
}

#[derive(Debug)]
struct CloudLoginJob {
    cancel: Arc<std::sync::atomic::AtomicBool>,
    rx: std::sync::mpsc::Receiver<CloudLoginOutcome>,
}

#[derive(Debug, Clone)]
struct CloudLoginUi {
    user_code: String,
    verification_uri: String,
    expires_at: u64,
}

const UPDATE_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
const AUTO_UPDATE_START_DELAY: std::time::Duration = std::time::Duration::from_secs(3);

fn update_check_stamp_path() -> std::path::PathBuf {
    aspi_k_config::default_path().with_file_name("update-check")
}

fn update_auto_check_disabled_by_env() -> bool {
    std::env::var_os("ASPI_NO_UPDATE_CHECK").is_some()
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn read_update_check_stamp(path: &std::path::Path) -> Option<u64> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

fn update_check_is_due(now: u64, last: Option<u64>, interval_secs: u64) -> bool {
    match last {
        None => true,
        Some(last) if last > now => true,
        Some(last) => now.saturating_sub(last) >= interval_secs,
    }
}

fn mark_update_checked(path: &std::path::Path) {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, format!("{}\n", unix_now_secs()));
}

fn update_target_triple() -> Option<&'static str> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("x86_64-unknown-linux-gnu")
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Some("x86_64-apple-darwin")
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some("aarch64-apple-darwin")
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some("x86_64-pc-windows-msvc")
    }
    #[cfg(not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )))]
    {
        None
    }
}

fn update_asset_name() -> Option<String> {
    update_target_triple().map(|triple| {
        #[cfg(windows)]
        {
            format!("aspi-k-{triple}.zip")
        }
        #[cfg(not(windows))]
        {
            format!("aspi-k-{triple}.tar.xz")
        }
    })
}

/// Parse a GitHub release payload and pick the matching aspi-k archive asset.
fn parse_release_for_asset(json: &str, asset_name: &str) -> Result<UpdateInfo, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|err| format!("invalid release JSON: {err}"))?;
    let tag = value
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "release JSON has no tag_name".to_string())?;
    let assets = value
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("release {tag} has no assets list"))?;
    let asset = assets
        .iter()
        .find(|asset| asset.get("name").and_then(serde_json::Value::as_str) == Some(asset_name))
        .ok_or_else(|| format!("release {tag} has no asset {asset_name}"))?;
    let asset_url = asset
        .get("browser_download_url")
        .and_then(serde_json::Value::as_str)
        .filter(|url| !url.is_empty())
        .ok_or_else(|| format!("asset {asset_name} has no download URL"))?
        .to_string();
    let checksum = asset
        .get("digest")
        .and_then(serde_json::Value::as_str)
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .map(|digest| digest.trim().to_ascii_lowercase())
        .filter(|digest| digest.len() == 64);
    Ok(UpdateInfo {
        tag,
        asset_name: asset_name.to_string(),
        asset_url,
        checksum,
    })
}

fn parse_checksum_text(text: &str) -> Option<String> {
    let first = text.split_whitespace().next()?;
    let lower = first.to_ascii_lowercase();
    (lower.len() == 64 && lower.chars().all(|c| c.is_ascii_hexdigit())).then_some(lower)
}

fn sha256_file(path: &std::path::Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path)
        .map_err(|err| format!("could not open {}: {err}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|err| format!("could not read {}: {err}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn run_capture(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|err| format!("could not run {program}: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "{program} exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(output.stdout)
}

fn find_file_named(root: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.file_name().and_then(|n| n.to_str()) == Some(name) && path.is_file() {
            return Some(path);
        }
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.into_iter().find_map(|dir| find_file_named(&dir, name))
}

/// Home directory used for the user-local update fallback.
fn home_dir() -> Option<std::path::PathBuf> {
    aspi_k_config::home_dir()
}

/// Root of the user-local aspi-k copy (`~/.local/aspi-k` on Unix,
/// `%LOCALAPPDATA%\aspi-k` on Windows). Used when the running executable is not
/// writable by the current user.
fn user_local_install_root() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA")
            && !local.is_empty()
        {
            return Some(std::path::PathBuf::from(local).join("aspi-k"));
        }
    }
    home_dir().map(|home| home.join(".local").join("aspi-k"))
}

fn user_local_binary_path(root: &std::path::Path) -> std::path::PathBuf {
    let name = if cfg!(windows) {
        "aspi-k.exe"
    } else {
        "aspi-k"
    };
    root.join("bin").join(name)
}

fn user_local_version_path(root: &std::path::Path) -> std::path::PathBuf {
    root.join("VERSION")
}

/// Whether a new file can be created in the directory containing `path`.
/// Used to decide between replacing the running binary in place (user-local
/// shell installer, AppImage etc.) and installing into `~/.local/aspi-k`.
fn executable_dir_is_writable(path: &std::path::Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let probe = parent.join(format!(".aspi-k-write-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Decide whether a launch from `current` should hand over to an updated
/// user-local binary. Returns `None` when the current binary is already the
/// user-local copy, the installed user-local copy is missing, or its version
/// is not newer than `current_version` (so an `apt` upgrade can take over).
fn user_local_reexec_binary(
    root: &std::path::Path,
    current: &std::path::Path,
    current_version: &str,
) -> Option<std::path::PathBuf> {
    let root_norm = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let current_norm = std::fs::canonicalize(current).unwrap_or_else(|_| current.to_path_buf());
    if current_norm.starts_with(&root_norm) {
        return None;
    }
    let tag = std::fs::read_to_string(user_local_version_path(root)).ok()?;
    if !version_is_newer(tag.trim(), current_version) {
        return None;
    }
    let binary = user_local_binary_path(root);
    binary.is_file().then_some(binary)
}

/// If the running binary is a non-writable system install and a newer
/// user-local update exists, replace this process with that binary. This makes
/// a `.deb`'s desktop entry / `/usr/bin/aspi-k` launch the latest user-local
/// copy without root.
#[cfg(unix)]
fn maybe_reexec_user_local() {
    if std::env::var_os("ASPI_K_REEXEC").is_some() {
        return;
    }
    let Ok(current) = std::env::current_exe() else {
        return;
    };
    // Dev builds (`target/...`) and user-writable installs should run
    // themselves, not be hijacked by an updated installed copy.
    if executable_dir_is_writable(&current) {
        return;
    }
    let Some(root) = user_local_install_root() else {
        return;
    };
    let Some(binary) = user_local_reexec_binary(&root, &current, env!("CARGO_PKG_VERSION")) else {
        return;
    };
    let invoked_as_buff = std::env::args_os().next().is_some_and(|arg0| {
        std::path::Path::new(&arg0)
            .file_name()
            .and_then(|name| name.to_str())
            == Some("buff")
    });
    let mut command = std::process::Command::new(&binary);
    command.args(std::env::args_os().skip(1));
    command.env("ASPI_K_REEXEC", "1");
    if invoked_as_buff {
        command.env("ASPI_K_INVOKED_AS_BUFF", "1");
    }
    use std::os::unix::process::CommandExt;
    let err = command.exec();
    eprintln!(
        "aspi-k: could not start updated binary {}: {err}",
        binary.display()
    );
}

#[cfg(windows)]
fn maybe_reexec_user_local() {
    if std::env::var_os("ASPI_K_REEXEC").is_some() {
        return;
    }
    let Ok(current) = std::env::current_exe() else {
        return;
    };
    if executable_dir_is_writable(&current) {
        return;
    }
    let Some(root) = user_local_install_root() else {
        return;
    };
    let Some(binary) = user_local_reexec_binary(&root, &current, env!("CARGO_PKG_VERSION")) else {
        return;
    };
    let invoked_as_buff = std::env::args_os().next().is_some_and(|arg0| {
        std::path::Path::new(&arg0)
            .file_name()
            .and_then(|name| name.to_str())
            == Some("buff")
    });
    let mut command = std::process::Command::new(&binary);
    command.args(std::env::args_os().skip(1));
    command.env("ASPI_K_REEXEC", "1");
    if invoked_as_buff {
        command.env("ASPI_K_INVOKED_AS_BUFF", "1");
    }
    match command.spawn() {
        Ok(_) => std::process::exit(0),
        Err(err) => eprintln!(
            "aspi-k: could not start updated binary {}: {err}",
            binary.display()
        ),
    }
}

#[cfg(not(any(unix, windows)))]
fn maybe_reexec_user_local() {}

/// Stage a Windows update and let a hidden PowerShell helper swap it in after
/// the current process exits (Windows cannot overwrite a running `.exe`).
#[cfg(windows)]
fn replace_running_executable(
    current: &std::path::Path,
    binary: &std::path::Path,
) -> Result<(), String> {
    let staged = current.with_file_name(format!(".aspi-k-update-{}.exe", std::process::id()));
    let _ = std::fs::remove_file(&staged);
    std::fs::copy(binary, &staged)
        .map_err(|err| format!("could not stage update at {}: {err}", staged.display()))?;
    let pid = std::process::id();
    let script = format!(
        "$p = Get-Process -Id {pid} -ErrorAction SilentlyContinue; \
         if ($p) {{ try {{ $p.WaitForExit() }} catch {{ }} }}; \
         Start-Sleep -Milliseconds 250; \
         Move-Item -LiteralPath {} -Destination {} -Force",
        powershell_quote(&staged.to_string_lossy()),
        powershell_quote(&current.to_string_lossy())
    );
    windows_powershell(&script)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("could not start update helper: {err}"))
}

/// Replace `current` atomically with `binary` in the same directory.
#[cfg(not(windows))]
fn replace_executable_at(
    current: &std::path::Path,
    binary: &std::path::Path,
) -> Result<(), String> {
    let staged = current.with_file_name(format!(".aspi-k-update-{}", std::process::id()));
    let _ = std::fs::remove_file(&staged);
    std::fs::copy(binary, &staged)
        .map_err(|err| format!("could not stage update at {}: {err}", staged.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .map_err(|err| format!("could not chmod staged update: {err}"))?;
    }
    std::fs::rename(&staged, current).map_err(|err| {
        let _ = std::fs::remove_file(&staged);
        format!("could not replace {}: {err}", current.display())
    })
}

/// Install an extracted release binary into the user-local directory, write
/// its version marker and update a `~/.local/bin/aspi-k` symlink when possible.
fn install_to_user_local(
    root: &std::path::Path,
    binary: &std::path::Path,
    tag: &str,
) -> Result<std::path::PathBuf, String> {
    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&bin_dir)
        .map_err(|err| format!("could not create {}: {err}", bin_dir.display()))?;
    let dest = user_local_binary_path(root);
    let staged = bin_dir.join(format!(".aspi-k-update-{}", std::process::id()));
    let _ = std::fs::remove_file(&staged);
    std::fs::copy(binary, &staged)
        .map_err(|err| format!("could not stage update at {}: {err}", staged.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .map_err(|err| format!("could not chmod staged update: {err}"))?;
    }
    std::fs::rename(&staged, &dest).map_err(|err| {
        let _ = std::fs::remove_file(&staged);
        format!("could not replace {}: {err}", dest.display())
    })?;
    let version_tmp = root.join(format!(".VERSION-{}", std::process::id()));
    std::fs::write(&version_tmp, format!("{}\n", tag.trim()))
        .map_err(|err| format!("could not write {}: {err}", version_tmp.display()))?;
    std::fs::rename(&version_tmp, user_local_version_path(root)).map_err(|err| {
        let _ = std::fs::remove_file(&version_tmp);
        format!("could not write version marker: {err}")
    })?;
    Ok(dest)
}

/// Update the convenience `~/.local/bin/aspi-k` symlink after a user-local
/// install (never overwrites an unrelated real file).
fn update_user_bin_link(dest: &std::path::Path) {
    if let Some(home) = home_dir() {
        install_user_bin_link_at(&home.join(".local").join("bin"), dest);
    }
}

/// Create/update `local_bin/aspi-k -> dest` unless a real file already exists
/// there (never overwrite an unrelated user file).
fn install_user_bin_link_at(local_bin: &std::path::Path, dest: &std::path::Path) {
    #[cfg(unix)]
    {
        let link = local_bin.join("aspi-k");
        let existing = std::fs::symlink_metadata(&link).ok();
        let is_symlink = existing
            .as_ref()
            .is_some_and(|meta| meta.file_type().is_symlink());
        if existing.is_some() && !is_symlink {
            return;
        }
        if std::fs::create_dir_all(local_bin).is_err() {
            return;
        }
        if is_symlink {
            let _ = std::fs::remove_file(&link);
        }
        let _ = std::os::unix::fs::symlink(dest, &link);
    }
    #[cfg(not(unix))]
    {
        let _ = (local_bin, dest);
    }
}

/// Download, verify (SHA-256), extract and atomically install the release
/// binary. Uses the running binary's directory when writable, otherwise the
/// user-local `~/.local/aspi-k` copy (system `.deb` installs).
fn install_update(info: &UpdateInfo) -> Result<String, String> {
    let tmp = std::env::temp_dir().join(format!("aspi-k-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)
        .map_err(|err| format!("could not create {}: {err}", tmp.display()))?;
    let result = (|| -> Result<String, String> {
        let archive = tmp.join(&info.asset_name);
        let archive_arg = archive.to_string_lossy().into_owned();
        run_capture(
            "curl",
            &[
                "-fsSL",
                "--max-time",
                "120",
                "-o",
                &archive_arg,
                &info.asset_url,
            ],
        )?;
        let expected = match &info.checksum {
            Some(checksum) => checksum.clone(),
            None => {
                let checksum_url = format!("{}.sha256", info.asset_url);
                let text = run_capture("curl", &["-fsSL", "--max-time", "15", &checksum_url])?;
                parse_checksum_text(&String::from_utf8_lossy(&text))
                    .ok_or_else(|| "could not parse release checksum".to_string())?
            }
        };
        let actual = sha256_file(&archive)?;
        if actual != expected {
            return Err(format!(
                "checksum mismatch for {}: expected {expected}, got {actual}",
                info.asset_name
            ));
        }
        let extract = tmp.join("extract");
        std::fs::create_dir_all(&extract)
            .map_err(|err| format!("could not create {}: {err}", extract.display()))?;
        let archive_arg = archive.to_string_lossy().into_owned();
        let extract_arg = extract.to_string_lossy().into_owned();
        #[cfg(windows)]
        {
            let tar_result = run_capture("tar", &["-xf", &archive_arg, "-C", &extract_arg]);
            if tar_result.is_err() {
                let script = format!(
                    "Expand-Archive -LiteralPath {} -DestinationPath {} -Force",
                    powershell_quote(&archive_arg),
                    powershell_quote(&extract_arg)
                );
                run_capture("powershell.exe", &["-NoProfile", "-Command", &script])?;
            }
        }
        #[cfg(not(windows))]
        run_capture("tar", &["-xJf", &archive_arg, "-C", &extract_arg])?;
        let binary_name = if cfg!(windows) {
            "aspi-k.exe"
        } else {
            "aspi-k"
        };
        let binary = find_file_named(&extract, binary_name)
            .ok_or_else(|| format!("release archive has no {binary_name} binary"))?;
        let current = std::env::current_exe()
            .map_err(|err| format!("could not locate running executable: {err}"))?;
        if executable_dir_is_writable(&current) {
            #[cfg(windows)]
            replace_running_executable(&current, &binary)?;
            #[cfg(not(windows))]
            replace_executable_at(&current, &binary)?;
            Ok(format!("Installed {} — restart aspi-k to use it", info.tag))
        } else {
            let root = user_local_install_root().ok_or_else(|| {
                "could not determine ~/.local/aspi-k for the user-local update".to_string()
            })?;
            let dest = install_to_user_local(&root, &binary, &info.tag)?;
            update_user_bin_link(&dest);
            Ok(format!(
                "Installed {} to {} (system package untouched) — restart aspi-k; the launcher will use the updated copy automatically",
                info.tag.trim(),
                dest.display()
            ))
        }
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

fn parse_version_parts(value: &str) -> (Vec<u64>, bool) {
    let trimmed = value.trim().trim_start_matches(['v', 'V']);
    let (core, suffix) = trimmed
        .split_once('+')
        .map_or((trimmed, ""), |(core, build)| (core, build));
    let _ = suffix;
    let (core, prerelease) = core.split_once('-').unwrap_or((core, ""));
    let parts = core
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect();
    (parts, !prerelease.is_empty())
}

/// True when `latest` is a newer semantic version than `current` (numeric
/// comparison; release beats prerelease of the same core version).
fn version_is_newer(latest: &str, current: &str) -> bool {
    let (a, a_pre) = parse_version_parts(latest);
    let (b, b_pre) = parse_version_parts(current);
    let len = a.len().max(b.len());
    for index in 0..len {
        match a
            .get(index)
            .copied()
            .unwrap_or(0)
            .cmp(&b.get(index).copied().unwrap_or(0))
        {
            std::cmp::Ordering::Greater => return true,
            std::cmp::Ordering::Less => return false,
            std::cmp::Ordering::Equal => {}
        }
    }
    !a_pre && b_pre
}

/// Parse `tag_name` from a GitHub release JSON response.
#[cfg(test)]
fn latest_release_tag(json: &str) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|err| format!("invalid release JSON: {err}"))?;
    value
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "release JSON has no tag_name".to_string())
}

#[cfg(unix)]
fn instance_socket_path() -> std::path::PathBuf {
    let config = aspi_k_config::default_path();
    config
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("aspi-k.sock")
}

#[cfg(unix)]
fn start_instance_listener() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    let path = instance_socket_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(&path);
    match UnixListener::bind(&path) {
        Ok(listener) => {
            std::thread::spawn(move || {
                use std::io::Write;
                for stream in listener.incoming().flatten() {
                    let mut stream = stream;
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut buf = [0_u8; 2048];
                    let mut text = String::new();
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                text.push_str(&String::from_utf8_lossy(&buf[..n]));
                                if text.len() >= 64 * 1024 || text.contains('\n') {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let command = text.trim();
                    if command.is_empty() {
                        continue;
                    }
                    let (tx, rx) = std::sync::mpsc::sync_channel(1);
                    ipc_push(command.to_string(), Some(tx));
                    let response = rx
                        .recv_timeout(Duration::from_secs(2))
                        .unwrap_or_else(|_| "error\tno response\n".to_string());
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
            });
        }
        Err(err) => eprintln!("aspi-k: could not bind {}: {err}", path.display()),
    }
}

#[cfg(unix)]
fn send_instance_command(command: &str) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    let path = instance_socket_path();
    let mut stream = UnixStream::connect(&path)
        .map_err(|err| format!("no running instance at {}: {err}", path.display()))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|err| err.to_string())?;
    stream
        .write_all(command.as_bytes())
        .and_then(|()| stream.write_all(b"\n"))
        .map_err(|err| format!("could not send command: {err}"))?;
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .map_err(|err| format!("could not read reply: {err}"))?;
    Ok(response)
}

#[cfg(windows)]
fn instance_endpoint_path() -> std::path::PathBuf {
    let config = aspi_k_config::default_path();
    config
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("aspi-k.ipc")
}

#[cfg(windows)]
fn instance_token() -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(std::process::id().to_le_bytes());
    if let Ok(elapsed) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        hasher.update(elapsed.as_nanos().to_le_bytes());
    }
    hasher.update(aspi_k_config::default_path().to_string_lossy().as_bytes());
    hasher
        .finalize()
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(windows)]
fn start_instance_listener() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let endpoint_path = instance_endpoint_path();
    if let Some(parent) = endpoint_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(&endpoint_path);
    let listener = match TcpListener::bind(("127.0.0.1", 0)) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!(
                "aspi-k: could not bind local IPC endpoint {}: {err}",
                endpoint_path.display()
            );
            return;
        }
    };
    let Ok(addr) = listener.local_addr() else {
        return;
    };
    let token = instance_token();
    if let Err(err) = std::fs::write(&endpoint_path, format!("{}\n{token}\n", addr.port())) {
        eprintln!(
            "aspi-k: could not write IPC endpoint {}: {err}",
            endpoint_path.display()
        );
        return;
    }
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut buf = [0_u8; 2048];
            let mut text = String::new();
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        text.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if text.len() >= 64 * 1024 || text.contains('\n') {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let trimmed = text.trim();
            let Some((auth, command)) = trimmed.split_once('\t') else {
                let _ = stream.write_all(b"error\tunauthorized\n");
                continue;
            };
            if auth != token || command.trim().is_empty() {
                let _ = stream.write_all(b"error\tunauthorized\n");
                let _ = stream.flush();
                continue;
            }
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            ipc_push(command.trim().to_string(), Some(tx));
            let response = rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_else(|_| "error\tno response\n".to_string());
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
}

#[cfg(windows)]
fn send_instance_command(command: &str) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    let path = instance_endpoint_path();
    let text = std::fs::read_to_string(&path).map_err(|err| {
        format!(
            "no running instance (could not read {}: {err})",
            path.display()
        )
    })?;
    let mut lines = text.lines();
    let port: u16 = lines
        .next()
        .and_then(|line| line.trim().parse().ok())
        .ok_or_else(|| "invalid IPC endpoint file".to_string())?;
    let token = lines
        .next()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| "invalid IPC endpoint token".to_string())?;
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|err| {
        let _ = std::fs::remove_file(&path);
        format!("no running instance on local port {port}: {err}")
    })?;
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|err| err.to_string())?;
    stream
        .write_all(format!("{token}\t{command}\n").as_bytes())
        .map_err(|err| format!("could not send command: {err}"))?;
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .map_err(|err| format!("could not read reply: {err}"))?;
    Ok(response)
}

#[cfg(not(any(unix, windows)))]
fn start_instance_listener() {}

#[cfg(not(any(unix, windows)))]
fn send_instance_command(_command: &str) -> Result<String, String> {
    Err("instance commands are not supported on this platform".to_string())
}

/// Best-effort audible bell via desktop sound tools.
fn play_audible_bell() {
    #[cfg(target_os = "linux")]
    {
        for (program, args) in [
            ("canberra-gtk-play", vec!["-i", "bell"]),
            (
                "paplay",
                vec!["/usr/share/sounds/freedesktop/stereo/bell.oga"],
            ),
        ] {
            if std::process::Command::new(program)
                .args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .is_ok()
            {
                return;
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("osascript")
            .args(["-e", "beep"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = windows_powershell("[console]::beep()").spawn();
    }
}

/// Arguments for plain `ssh` invocations (args/options + port + destination).
fn ssh_base_args(profile: &aspi_k_config::Profile) -> Option<Vec<String>> {
    let target = profile.ssh.as_deref()?.trim();
    if target.is_empty() {
        return None;
    }
    let (destination, port) = parse_ssh_target(target);
    let mut args = profile.args.clone();
    if let Some(jump) = profile
        .jump
        .as_deref()
        .map(str::trim)
        .filter(|jump| !jump.is_empty())
    {
        args.push("-J".to_string());
        args.push(jump.to_string());
    }
    if let Some(port) = port {
        args.push("-p".to_string());
        args.push(port);
    }
    args.push(destination);
    Some(args)
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Shell expression for a remote path, preserving leading `~` expansion.
fn remote_path_expr(path: &str) -> String {
    let path = path.trim();
    if path == "~" || path == "~/" {
        return "\"$HOME\"".to_string();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return format!("~/{}", shell_quote(rest));
    }
    shell_quote(path)
}

/// Arguments for a non-interactive connectivity test (`ssh -o BatchMode=yes`).
fn ssh_test_args(profile: &aspi_k_config::Profile) -> Option<Vec<String>> {
    let target = profile.ssh.as_deref()?.trim();
    if target.is_empty() {
        return None;
    }
    let (destination, port) = parse_ssh_target(target);
    let mut args = profile.args.clone();
    if let Some(jump) = profile
        .jump
        .as_deref()
        .map(str::trim)
        .filter(|jump| !jump.is_empty())
    {
        args.push("-J".to_string());
        args.push(jump.to_string());
    }
    if let Some(port) = port {
        args.push("-p".to_string());
        args.push(port);
    }
    args.extend([
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "ConnectTimeout=5".to_string(),
        destination,
        "true".to_string(),
    ]);
    Some(args)
}

/// Quote a value for fish shell single-quoted strings.
fn fish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Ensure embedded shell integration scripts + launch wrappers exist under `dir`.
fn write_shell_integration_files(dir: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|err| format!("could not create {}: {err}", dir.display()))?;
    for (name, contents) in [
        ("aspi-k.bash", include_str!("../../../shell/aspi-k.bash")),
        ("aspi-k.zsh", include_str!("../../../shell/aspi-k.zsh")),
        ("aspi-k.fish", include_str!("../../../shell/aspi-k.fish")),
        ("aspi-k.ps1", include_str!("../../../shell/aspi-k.ps1")),
    ] {
        std::fs::write(dir.join(name), contents)
            .map_err(|err| format!("could not write {name}: {err}"))?;
    }
    let bash_script = dir.join("aspi-k.bash");
    let bash_rc = format!(
        "# generated by aspi-k; sources your ~/.bashrc then shell integration\n\
         if [ -f \"$HOME/.bashrc\" ]; then . \"$HOME/.bashrc\"; fi\n\
         if [ -f {} ]; then . {}; fi\n",
        shell_quote(&bash_script.to_string_lossy()),
        shell_quote(&bash_script.to_string_lossy()),
    );
    std::fs::write(dir.join("bash-init.sh"), bash_rc)
        .map_err(|err| format!("could not write bash-init.sh: {err}"))?;
    let zsh_dir = dir.join("zsh-zdotdir");
    std::fs::create_dir_all(&zsh_dir)
        .map_err(|err| format!("could not create {}: {err}", zsh_dir.display()))?;
    let zsh_script = dir.join("aspi-k.zsh");
    let source_real = |file: &str| {
        format!(
            "if [ -n \"${{ASPI_K_REAL_ZDOTDIR:-}}\" ] && [ -f \"$ASPI_K_REAL_ZDOTDIR/{file}\" ]; then\n\
             \x20 __aspi_k_wrapper_zdotdir=\"$ZDOTDIR\"\n\
             \x20 ZDOTDIR=\"$ASPI_K_REAL_ZDOTDIR\"\n\
             \x20 . \"$ASPI_K_REAL_ZDOTDIR/{file}\"\n\
             \x20 if [ \"$ZDOTDIR\" = \"$ASPI_K_REAL_ZDOTDIR\" ]; then ZDOTDIR=\"$__aspi_k_wrapper_zdotdir\"; fi\n\
             \x20 unset __aspi_k_wrapper_zdotdir\n\
             fi\n"
        )
    };
    std::fs::write(zsh_dir.join(".zshenv"), source_real(".zshenv"))
        .map_err(|err| format!("could not write .zshenv wrapper: {err}"))?;
    std::fs::write(zsh_dir.join(".zprofile"), source_real(".zprofile"))
        .map_err(|err| format!("could not write .zprofile wrapper: {err}"))?;
    let zsh_rc = format!(
        "{}if [ -f {} ]; then . {}; fi\n",
        source_real(".zshrc"),
        shell_quote(&zsh_script.to_string_lossy()),
        shell_quote(&zsh_script.to_string_lossy()),
    );
    std::fs::write(zsh_dir.join(".zshrc"), zsh_rc)
        .map_err(|err| format!("could not write .zshrc wrapper: {err}"))?;
    std::fs::write(zsh_dir.join(".zlogin"), source_real(".zlogin"))
        .map_err(|err| format!("could not write .zlogin wrapper: {err}"))?;
    std::fs::write(zsh_dir.join(".zlogout"), source_real(".zlogout"))
        .map_err(|err| format!("could not write .zlogout wrapper: {err}"))?;
    Ok(())
}

/// Inject shell integration for bash/zsh/fish by adjusting launch args/env.
/// Returns environment overrides, or `None` when the shell/args are not eligible.
fn inject_shell_integration(
    dir: &std::path::Path,
    shell: &str,
    args: &mut Vec<String>,
    profile_env: &std::collections::BTreeMap<String, String>,
) -> Option<Vec<(String, String)>> {
    let base = shell_base_name(shell);
    let base = base.as_str();
    let has_short_flag = |flag: char| {
        args.iter().any(|arg| {
            arg.starts_with('-')
                && !arg.starts_with("--")
                && arg.chars().skip(1).any(|ch| ch == flag)
        })
    };
    if base == "fish" {
        if has_short_flag('c') || args.iter().any(|a| a == "-C" || a == "--init-command") {
            return None;
        }
        write_shell_integration_files(dir).ok()?;
        let script = dir.join("aspi-k.fish");
        let cmd = format!("source {}", fish_quote(&script.to_string_lossy()));
        args.insert(0, "-C".to_string());
        args.insert(1, cmd);
        Some(Vec::new())
    } else if base == "bash" {
        if has_short_flag('c')
            || has_short_flag('l')
            || args.iter().any(|a| a == "--rcfile" || a == "--login")
        {
            return None;
        }
        write_shell_integration_files(dir).ok()?;
        let wrapper = dir.join("bash-init.sh");
        args.insert(0, wrapper.to_string_lossy().into_owned());
        args.insert(0, "--rcfile".to_string());
        Some(Vec::new())
    } else if base == "zsh" {
        if has_short_flag('c') {
            return None;
        }
        write_shell_integration_files(dir).ok()?;
        let real = profile_env
            .get("ZDOTDIR")
            .cloned()
            .or_else(|| std::env::var("ZDOTDIR").ok())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| {
                home_dir()
                    .unwrap_or_else(|| std::path::PathBuf::from("."))
                    .to_string_lossy()
                    .into_owned()
            });
        Some(vec![
            (
                "ZDOTDIR".to_string(),
                dir.join("zsh-zdotdir").to_string_lossy().into_owned(),
            ),
            ("ASPI_K_REAL_ZDOTDIR".to_string(), real),
        ])
    } else if base == "pwsh" || base == "powershell" {
        let has_command = args.iter().any(|arg| {
            matches!(
                arg.to_ascii_lowercase().as_str(),
                "-command" | "-c" | "-file" | "-f" | "-encodedcommand" | "-e" | "-ec"
            )
        });
        if has_command {
            return None;
        }
        write_shell_integration_files(dir).ok()?;
        let script = dir.join("aspi-k.ps1");
        let init = format!(
            "try {{ . {} }} catch {{ }}",
            powershell_quote(&script.to_string_lossy())
        );
        args.push("-NoLogo".to_string());
        args.push("-NoExit".to_string());
        args.push("-Command".to_string());
        args.push(init);
        Some(Vec::new())
    } else {
        None
    }
}

/// Resolve the transfer form's local path field into one or more paths. A raw
/// existing path wins (spaces allowed); otherwise shell-style quoting splits a
/// list of paths.
fn resolve_transfer_local_paths(raw: &str) -> Result<Vec<std::path::PathBuf>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Local path cannot be empty".to_string());
    }
    let direct = std::path::PathBuf::from(expand_tilde(raw));
    if direct.exists() {
        return Ok(vec![direct]);
    }
    let tokens = parse_arg_list(raw)?;
    let paths: Vec<std::path::PathBuf> = tokens
        .into_iter()
        .map(|token| std::path::PathBuf::from(expand_tilde(token.trim())))
        .filter(|path| !path.as_os_str().is_empty())
        .collect();
    if paths.is_empty() {
        Err("Local path cannot be empty".to_string())
    } else {
        Ok(paths)
    }
}

/// Copy one or more local paths (or a remote directory/file) over system `ssh`.
/// Single files use `cat` streaming; directories/multiple paths use tar streams.
fn sftp_transfer(
    profile: &aspi_k_config::Profile,
    upload: bool,
    locals: &[std::path::PathBuf],
    remote: &str,
) -> Result<String, String> {
    let args = ssh_base_args(profile).ok_or_else(|| "profile has no SSH target".to_string())?;
    let remote_expr = remote_path_expr(remote);
    if upload {
        if locals.len() == 1 && locals[0].is_file() {
            let local = &locals[0];
            let remote_cmd = format!("cat > {remote_expr}");
            let file = std::fs::File::open(local)
                .map_err(|err| format!("could not open {}: {err}", local.display()))?;
            let output = std::process::Command::new("ssh")
                .args(&args)
                .arg(remote_cmd)
                .stdin(std::process::Stdio::from(file))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .output()
                .map_err(|err| format!("could not run ssh: {err}"))?;
            if !output.status.success() {
                return Err(format!(
                    "ssh upload failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            return Ok(format!("Uploaded {} to {remote}", local.display()));
        }
        // Recursive/multi upload: tar each basename from its parent and extract
        // into the remote destination directory.
        let mut tar = std::process::Command::new("tar");
        tar.arg("-cf").arg("-");
        for path in locals {
            if !path.exists() {
                return Err(format!("{} does not exist", path.display()));
            }
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."));
            let name = path
                .file_name()
                .ok_or_else(|| format!("invalid local path {}", path.display()))?;
            tar.arg("-C").arg(parent).arg(name);
        }
        tar.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut tar_child = tar
            .spawn()
            .map_err(|err| format!("could not run tar: {err}"))?;
        let tar_stdout = tar_child
            .stdout
            .take()
            .ok_or_else(|| "could not capture tar output".to_string())?;
        let remote_cmd = format!("mkdir -p -- {remote_expr} && tar -xf - -C {remote_expr}");
        let ssh_child = std::process::Command::new("ssh")
            .args(&args)
            .arg(remote_cmd)
            .stdin(std::process::Stdio::from(tar_stdout))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|err| format!("could not run ssh: {err}"))?;
        let ssh_output = ssh_child
            .wait_with_output()
            .map_err(|err| format!("could not wait for ssh: {err}"))?;
        let tar_output = tar_child
            .wait_with_output()
            .map_err(|err| format!("could not wait for tar: {err}"))?;
        if !tar_output.status.success() {
            return Err(format!(
                "tar failed: {}",
                String::from_utf8_lossy(&tar_output.stderr).trim()
            ));
        }
        if !ssh_output.status.success() {
            return Err(format!(
                "ssh upload failed ({}): {}",
                ssh_output.status,
                String::from_utf8_lossy(&ssh_output.stderr).trim()
            ));
        }
        Ok(format!("Uploaded {} path(s) to {remote}", locals.len()))
    } else {
        let local = &locals[0];
        let remote_cmd = format!(
            "if [ -d {remote_expr} ]; then printf D; tar -C {remote_expr} -cf - .; else printf F; tar -C \"$(dirname -- {remote_expr})\" -cf - \"$(basename -- {remote_expr})\"; fi"
        );
        let mut child = std::process::Command::new("ssh")
            .args(&args)
            .arg(remote_cmd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|err| format!("could not run ssh: {err}"))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| "could not capture ssh output".to_string())?;
        let mut prefix = [0_u8; 1];
        if std::io::Read::read_exact(&mut stdout, &mut prefix).is_err() {
            let output = child
                .wait_with_output()
                .map_err(|err| format!("could not wait for ssh: {err}"))?;
            return Err(format!(
                "ssh download failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        match prefix[0] {
            b'D' => {
                std::fs::create_dir_all(local)
                    .map_err(|err| format!("could not create {}: {err}", local.display()))?;
                let tar_output = std::process::Command::new("tar")
                    .arg("-xf")
                    .arg("-")
                    .arg("-C")
                    .arg(local)
                    .stdin(std::process::Stdio::from(stdout))
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::piped())
                    .output()
                    .map_err(|err| format!("could not run tar: {err}"))?;
                let ssh_output = child
                    .wait_with_output()
                    .map_err(|err| format!("could not wait for ssh: {err}"))?;
                if !ssh_output.status.success() {
                    return Err(format!(
                        "ssh download failed ({}): {}",
                        ssh_output.status,
                        String::from_utf8_lossy(&ssh_output.stderr).trim()
                    ));
                }
                if !tar_output.status.success() {
                    return Err(format!(
                        "tar failed: {}",
                        String::from_utf8_lossy(&tar_output.stderr).trim()
                    ));
                }
                Ok(format!(
                    "Downloaded directory {remote} to {}",
                    local.display()
                ))
            }
            b'F' => {
                let tmp = std::env::temp_dir().join(format!(
                    "aspi-k-transfer-{}-{}",
                    std::process::id(),
                    Instant::now().elapsed().as_nanos()
                ));
                std::fs::create_dir_all(&tmp)
                    .map_err(|err| format!("could not create {}: {err}", tmp.display()))?;
                let tar_output = std::process::Command::new("tar")
                    .arg("-xf")
                    .arg("-")
                    .arg("-C")
                    .arg(&tmp)
                    .stdin(std::process::Stdio::from(stdout))
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::piped())
                    .output()
                    .map_err(|err| format!("could not run tar: {err}"))?;
                let ssh_output = child
                    .wait_with_output()
                    .map_err(|err| format!("could not wait for ssh: {err}"))?;
                if !ssh_output.status.success() {
                    let _ = std::fs::remove_dir_all(&tmp);
                    return Err(format!(
                        "ssh download failed ({}): {}",
                        ssh_output.status,
                        String::from_utf8_lossy(&ssh_output.stderr).trim()
                    ));
                }
                if !tar_output.status.success() {
                    let _ = std::fs::remove_dir_all(&tmp);
                    return Err(format!(
                        "tar failed: {}",
                        String::from_utf8_lossy(&tar_output.stderr).trim()
                    ));
                }
                let entry = std::fs::read_dir(&tmp)
                    .ok()
                    .and_then(|mut entries| entries.next())
                    .and_then(|entry| entry.ok())
                    .map(|entry| entry.path())
                    .ok_or_else(|| "downloaded archive was empty".to_string())?;
                let target = if local.is_dir() {
                    let name = entry
                        .file_name()
                        .ok_or_else(|| "invalid downloaded file name".to_string())?;
                    local.join(name)
                } else {
                    local.clone()
                };
                if let Some(parent) = target.parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::remove_file(&target);
                if std::fs::rename(&entry, &target).is_err() {
                    let copy_result = if entry.is_dir() {
                        Err("cannot overwrite directory target".to_string())
                    } else {
                        std::fs::copy(&entry, &target)
                            .map(|_| ())
                            .map_err(|err| format!("could not save {}: {err}", target.display()))
                    };
                    let _ = std::fs::remove_dir_all(&tmp);
                    copy_result?;
                } else {
                    let _ = std::fs::remove_dir_all(&tmp);
                }
                Ok(format!("Downloaded {remote} to {}", target.display()))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                Err("unexpected ssh transfer prefix".to_string())
            }
        }
    }
}

/// Convert OSC 9;4 progress into a 0.0..=1.0 taskbar fraction.
fn taskbar_progress(progress: Option<&Progress>) -> Option<f64> {
    let progress = progress?;
    if progress.state == 0 {
        return None;
    }
    let value = progress.value.unwrap_or(0);
    Some(f64::from(value.min(100)) / 100.0)
}

/// Best-effort taskbar/dock progress reporter. Linux emits Unity LauncherEntry
/// `Update` signals (supported by dash-to-dock, Plank, etc.); other platforms
/// are currently no-ops because GPUI has no dock-progress API.
struct ProgressReporter {
    #[cfg(target_os = "linux")]
    tx: Option<std::sync::mpsc::Sender<Option<f64>>>,
    last: Option<u8>,
}

impl ProgressReporter {
    fn new() -> Self {
        #[cfg(target_os = "linux")]
        let tx = {
            let (tx, rx) = std::sync::mpsc::channel::<Option<f64>>();
            std::thread::spawn(move || {
                use std::collections::HashMap;
                let Ok(connection) = zbus::block_on(zbus::Connection::session()) else {
                    return;
                };
                let emit = |value: Option<f64>| {
                    let mut props: HashMap<&str, zbus::Variant<'_>> = HashMap::new();
                    match value {
                        Some(progress) => {
                            props.insert("progress", zbus::Variant::F64(progress));
                            props.insert("progress-visible", zbus::Variant::Bool(true));
                        }
                        None => {
                            props.insert("progress", zbus::Variant::F64(0.0));
                            props.insert("progress-visible", zbus::Variant::Bool(false));
                        }
                    }
                    let _ = zbus::block_on(connection.emit_signal(
                        None::<&str>,
                        "/com/canonical/Unity/LauncherEntry",
                        "com.canonical.Unity.LauncherEntry",
                        "Update",
                        &("application://aspi-k.desktop", props),
                    ));
                };
                while let Ok(value) = rx.recv() {
                    emit(value);
                }
                emit(None);
            });
            Some(tx)
        };
        #[cfg(target_os = "linux")]
        let reporter = Self { tx, last: None };
        #[cfg(not(target_os = "linux"))]
        let reporter = Self { last: None };
        reporter
    }

    fn report(&mut self, progress: Option<&Progress>) {
        let fraction = taskbar_progress(progress);
        let key = fraction.map(|value| (value * 100.0).round().clamp(0.0, 100.0) as u8);
        // Represent "visible indeterminate/none" distinctly: None => 255, Some => 0..=100.
        let key = key.or(Some(255));
        if self.last == key {
            return;
        }
        self.last = key;
        #[cfg(target_os = "linux")]
        if let Some(tx) = &self.tx {
            let _ = tx.send(fraction);
        }
    }
}

/// Best-effort desktop notification for OSC 99 / 777 / 9 requests.
fn send_desktop_notification(title: &str, body: &str) {
    let title: String = title.replace('\0', "").chars().take(120).collect();
    let body: String = body.replace('\0', "").chars().take(512).collect();
    let title = if title.trim().is_empty() {
        "aspi-k".to_string()
    } else {
        title
    };
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("notify-send")
            .args(["--app-name", "aspi-k", &title, &body])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let script = "on run argv\n display notification (item 2 of argv) with title (item 1 of argv)\n end run";
        let _ = std::process::Command::new("osascript")
            .args(["-e", script, "--", &title, &body])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let script = format!(
            r#"try {{
  [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null;
  [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null;
  $xml = New-Object Windows.Data.Xml.Dom.XmlDocument;
  $t = [System.Security.SecurityElement]::Escape({title});
  $b = [System.Security.SecurityElement]::Escape({body});
  $xml.LoadXml("<toast><visual><binding template='ToastGeneric'><text>$t</text><text>$b</text></binding></visual></toast>");
  $toast = [Windows.UI.Notifications.ToastNotification]::new($xml);
  [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('aspi-k').Show($toast);
}} catch {{}}"#,
            title = powershell_quote(&title),
            body = powershell_quote(&body)
        );
        let _ = windows_powershell(&script).spawn();
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (title, body);
    }
}

#[cfg(any(target_os = "linux", test))]
const DESKTOP_TEMPLATE: &str = include_str!("../../../packaging/aspi-k.desktop");
#[cfg(target_os = "linux")]
const DESKTOP_ICONS: [(u32, &[u8]); 9] = [
    (16, include_bytes!("../../../packaging/aspi-k-16.png")),
    (24, include_bytes!("../../../packaging/aspi-k-24.png")),
    (32, include_bytes!("../../../packaging/aspi-k-32.png")),
    (48, include_bytes!("../../../packaging/aspi-k-48.png")),
    (64, include_bytes!("../../../packaging/aspi-k-64.png")),
    (128, include_bytes!("../../../packaging/aspi-k-128.png")),
    (256, include_bytes!("../../../packaging/aspi-k-256.png")),
    (512, include_bytes!("../../../packaging/aspi-k.png")),
    (1024, include_bytes!("../../../packaging/aspi-k-1024.png")),
];

#[cfg(any(target_os = "linux", test))]
fn desktop_exec_value(path: &str) -> String {
    if path
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '"' | '\\' | '$' | '`' | '\'' | ';'))
    {
        format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        path.to_string()
    }
}

#[cfg(any(target_os = "linux", test))]
fn desktop_entry_content(exec_path: &str) -> String {
    let exec = format!("Exec={}", desktop_exec_value(exec_path));
    DESKTOP_TEMPLATE
        .lines()
        .map(|line| {
            if line.starts_with("Exec=") {
                exec.as_str()
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

/// Install a per-user Linux `.desktop` entry and hicolor icons (for the
/// cargo-dist shell installer, which only installs the binary).
fn install_desktop_integration() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::var_os("HOME").ok_or_else(|| "HOME is not set".to_string())?;
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(home).join(".local/share"));
        let executable =
            std::env::current_exe().map_err(|err| format!("could not locate executable: {err}"))?;
        let executable = executable.to_string_lossy();
        let applications = data.join("applications");
        std::fs::create_dir_all(&applications)
            .map_err(|err| format!("could not create {}: {err}", applications.display()))?;
        let desktop_path = applications.join("aspi-k.desktop");
        std::fs::write(&desktop_path, desktop_entry_content(&executable))
            .map_err(|err| format!("could not write {}: {err}", desktop_path.display()))?;
        let _ = std::fs::set_permissions(&desktop_path, std::fs::Permissions::from_mode(0o644));
        let icon_root = data.join("icons/hicolor");
        for (size, bytes) in DESKTOP_ICONS {
            let dir = icon_root.join(format!("{size}x{size}/apps"));
            std::fs::create_dir_all(&dir)
                .map_err(|err| format!("could not create {}: {err}", dir.display()))?;
            std::fs::write(dir.join("aspi-k.png"), bytes)
                .map_err(|err| format!("could not write icon {size}: {err}"))?;
        }
        for (program, args) in [
            (
                "update-desktop-database",
                vec![applications.to_string_lossy().into_owned()],
            ),
            (
                "gtk-update-icon-cache",
                vec![
                    "-q".to_string(),
                    "-t".to_string(),
                    "-f".to_string(),
                    icon_root.to_string_lossy().into_owned(),
                ],
            ),
        ] {
            let _ = std::process::Command::new(program)
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        Ok(format!(
            "Installed desktop entry {} and icons under {}",
            desktop_path.display(),
            icon_root.display()
        ))
    }
    #[cfg(target_os = "windows")]
    {
        let home = home_dir().ok_or_else(|| "USERPROFILE is not set".to_string())?;
        let appdata = std::env::var_os("APPDATA")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .ok_or_else(|| "APPDATA is not set".to_string())?;
        let programs = appdata
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        std::fs::create_dir_all(&programs)
            .map_err(|err| format!("could not create {}: {err}", programs.display()))?;
        let shortcut = programs.join("aspi-k.lnk");
        let executable =
            std::env::current_exe().map_err(|err| format!("could not locate executable: {err}"))?;
        let script = format!(
            "$ws = New-Object -ComObject WScript.Shell; \
             $s = $ws.CreateShortcut({shortcut}); \
             $s.TargetPath = {target}; \
             $s.WorkingDirectory = {workdir}; \
             $s.Description = 'aspi-k terminal'; \
             $s.Save()",
            shortcut = powershell_quote(&shortcut.to_string_lossy()),
            target = powershell_quote(&executable.to_string_lossy()),
            workdir = powershell_quote(&home.to_string_lossy())
        );
        let status = windows_powershell(&script)
            .status()
            .map_err(|err| format!("could not run shortcut helper: {err}"))?;
        if !status.success() {
            return Err(format!("shortcut helper exited with {status}"));
        }
        Ok(format!(
            "Installed Start Menu shortcut {}",
            shortcut.display()
        ))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err("per-user desktop entry installation is not supported on this platform".to_string())
    }
}

/// Embedded application icon for X11 windows and tray pixmaps.
fn app_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    static ICON: std::sync::OnceLock<Option<std::sync::Arc<image::RgbaImage>>> =
        std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        image::load_from_memory_with_format(
            include_bytes!("../../../packaging/aspi-k-256.png"),
            image::ImageFormat::Png,
        )
        .ok()
        .map(|img| std::sync::Arc::new(img.to_rgba8()))
    })
    .clone()
}

#[cfg(target_os = "linux")]
fn tray_icon_pixmaps() -> &'static Vec<(i32, i32, Vec<u8>)> {
    static PIXMAPS: std::sync::OnceLock<Vec<(i32, i32, Vec<u8>)>> = std::sync::OnceLock::new();
    PIXMAPS.get_or_init(|| {
        let Some(icon) = app_icon() else {
            return Vec::new();
        };
        let mut pixmaps = Vec::new();
        for size in [32_u32, 64_u32, 256_u32] {
            let resized = if icon.width() == size && icon.height() == size {
                icon.as_ref().clone()
            } else {
                image::imageops::resize(
                    icon.as_ref(),
                    size,
                    size,
                    image::imageops::FilterType::Lanczos3,
                )
            };
            let raw = resized.into_raw();
            let mut argb = Vec::with_capacity(raw.len());
            for px in raw.as_chunks::<4>().0 {
                // StatusNotifierItem IconPixmap uses ARGB32 network byte order.
                argb.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
            }
            pixmaps.push((size as i32, size as i32, argb));
        }
        pixmaps
    })
}

/// Minimal Linux StatusNotifierItem tray icon (left click toggles the window).
#[cfg(target_os = "linux")]
fn start_tray() {
    use zbus::{Connection, OwnedObjectPath, Proxy};

    struct TrayItem;

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl TrayItem {
        #[zbus(property)]
        fn id(&self) -> &str {
            "aspi-k"
        }

        #[zbus(property)]
        fn title(&self) -> &str {
            "aspi-k"
        }

        #[zbus(property)]
        fn status(&self) -> &str {
            "Active"
        }

        #[zbus(property)]
        fn category(&self) -> &str {
            "ApplicationStatus"
        }

        #[zbus(property)]
        fn icon_name(&self) -> &str {
            "aspi-k"
        }

        #[zbus(property)]
        fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
            tray_icon_pixmaps().clone()
        }

        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn menu(&self) -> OwnedObjectPath {
            "/StatusNotifierItem/Menu"
                .try_into()
                .unwrap_or_else(|_| OwnedObjectPath::default())
        }

        fn activate(&self, _x: i32, _y: i32) {
            TOGGLE_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        fn secondary_activate(&self, _x: i32, _y: i32) {}

        fn context_menu(&self, _x: i32, _y: i32) {}
    }

    std::thread::spawn(|| {
        let result: Result<(), String> = zbus::block_on(async {
            let connection = Connection::session().await.map_err(|err| err.to_string())?;
            connection
                .object_server()
                .at("/StatusNotifierItem", TrayItem)
                .await
                .map_err(|err| err.to_string())?;
            let watcher = Proxy::new(
                &connection,
                "org.kde.StatusNotifierWatcher",
                "/StatusNotifierWatcher",
                "org.kde.StatusNotifierWatcher",
            )
            .await
            .map_err(|err| err.to_string())?;
            let service = connection
                .unique_name()
                .map(ToString::to_string)
                .unwrap_or_else(|| "org.kde.StatusNotifierItem".to_string());
            let _: () = watcher
                .call("RegisterStatusNotifierItem", &(service.as_str(),))
                .await
                .map_err(|err| err.to_string())?;
            if stats_enabled() {
                eprintln!("aspi-k: tray icon registered");
            }
            std::future::pending::<()>().await;
            Ok(())
        });
        if let Err(err) = result
            && stats_enabled()
        {
            eprintln!("aspi-k: tray unavailable: {err}");
        }
    });
}

#[cfg(target_os = "windows")]
fn start_tray() {
    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    let exe = powershell_quote(&executable.to_string_lossy());
    let pid = std::process::id();
    let script = format!(
        r#"try {{
  Add-Type -AssemblyName System.Windows.Forms;
  Add-Type -AssemblyName System.Drawing;
  $icon = New-Object System.Windows.Forms.NotifyIcon;
  try {{ $icon.Icon = [System.Drawing.Icon]::ExtractAssociatedIcon({exe}) }} catch {{}}
  if ($null -eq $icon.Icon) {{ $icon.Icon = [System.Drawing.SystemIcons]::Application }}
  $icon.Text = 'aspi-k';
  $icon.Visible = $true;
  $icon.add_Click({{ try {{ Start-Process -FilePath {exe} -ArgumentList '--toggle' -WindowStyle Hidden }} catch {{}} }});
  while (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 1000 }}
  $icon.Visible = $false;
  $icon.Dispose();
}} catch {{}}"#,
        exe = exe,
        pid = pid
    );
    if let Err(err) = windows_powershell(&script).spawn()
        && stats_enabled()
    {
        eprintln!("aspi-k: tray unavailable: {err}");
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn start_tray() {}

/// Whether the current Linux session is Wayland (where X11 global-hotkey
/// registration is unreliable or unavailable).
#[cfg(target_os = "linux")]
fn session_is_wayland() -> bool {
    std::env::var("XDG_SESSION_TYPE").is_ok_and(|value| value.eq_ignore_ascii_case("wayland"))
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty())
}

/// Translate a global-hotkey chord (e.g. `ctrl+Backquote`, `Super+Space`) into
/// the XDG shortcuts-spec trigger syntax used by the GlobalShortcuts portal
/// (`CTRL+grave`, `LOGO+space`).
#[cfg(target_os = "linux")]
fn chord_to_xdg_trigger(chord: &str) -> Option<String> {
    fn key_name(token: &str) -> Option<String> {
        let normalized = token.trim().to_ascii_lowercase();
        let mapped = match normalized.as_str() {
            "backquote" | "grave" | "`" => "grave",
            "minus" | "-" => "minus",
            "equal" | "=" => "equal",
            "bracketleft" | "[" => "bracketleft",
            "bracketright" | "]" => "bracketright",
            "backslash" | "\\" => "backslash",
            "semicolon" | ";" => "semicolon",
            "quote" | "apostrophe" | "'" => "apostrophe",
            "comma" | "," => "comma",
            "period" | "dot" | "." => "period",
            "slash" | "/" => "slash",
            "space" | "spacebar" => "space",
            "tab" => "Tab",
            "enter" | "return" => "Return",
            "escape" | "esc" => "Escape",
            "backspace" => "BackSpace",
            "delete" | "del" => "Delete",
            "insert" | "ins" => "Insert",
            "home" => "Home",
            "end" => "End",
            "pageup" | "pgup" => "Prior",
            "pagedown" | "pgdn" => "Next",
            "arrowup" | "up" => "Up",
            "arrowdown" | "down" => "Down",
            "arrowleft" | "left" => "Left",
            "arrowright" | "right" => "Right",
            "printscreen" | "snapshot" => "Print",
            "pause" => "Pause",
            "contextmenu" | "menu" => "Menu",
            "capslock" => "Caps_Lock",
            "numlock" => "Num_Lock",
            "scrolllock" => "Scroll_Lock",
            other => {
                if let Some(digit) = other.strip_prefix("numpad")
                    && digit.len() == 1
                    && digit.as_bytes()[0].is_ascii_digit()
                {
                    return Some(format!("KP_{digit}"));
                }
                if let Some(number) = other.strip_prefix('f')
                    && let Ok(number) = number.parse::<u8>()
                    && (1..=24).contains(&number)
                {
                    return Some(format!("F{number}"));
                }
                if other.len() == 1 {
                    let ch = other.as_bytes()[0];
                    if ch.is_ascii_alphanumeric() {
                        return Some(other.to_string());
                    }
                }
                return None;
            }
        };
        Some(mapped.to_string())
    }

    let mut modifiers: Vec<&'static str> = Vec::new();
    let mut key: Option<String> = None;
    for part in chord
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let lower = part.to_ascii_lowercase();
        let modifier = match lower.as_str() {
            "ctrl" | "control" | "ctrlleft" | "ctrlright" | "cmdorctrl" | "commandorcontrol" => {
                Some("CTRL")
            }
            "alt" | "option" | "altleft" | "altright" => Some("ALT"),
            "shift" | "shiftleft" | "shiftright" => Some("SHIFT"),
            "super" | "meta" | "win" | "cmd" | "command" | "logo" => Some("LOGO"),
            _ => None,
        };
        if let Some(modifier) = modifier {
            if !modifiers.contains(&modifier) {
                modifiers.push(modifier);
            }
        } else {
            if key.is_some() {
                return None;
            }
            key = Some(key_name(part)?);
        }
    }
    let key = key?;
    let mut parts: Vec<String> = ["CTRL", "ALT", "SHIFT", "LOGO"]
        .into_iter()
        .filter(|modifier| modifiers.contains(modifier))
        .map(str::to_string)
        .collect();
    parts.push(key);
    Some(parts.join("+"))
}

/// Register the toggle hotkey through the XDG GlobalShortcuts portal
/// (Wayland). Runs the consent dialog and event loop on a background thread so
/// the UI never blocks; the portal session stays alive for the thread lifetime.
#[cfg(target_os = "linux")]
fn start_wayland_portal_hotkey(chord: String, trigger: String) -> bool {
    std::thread::Builder::new()
        .name("aspi-portal-hotkey".into())
        .spawn(move || {
            use ashpd::AppID;
            use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
            use futures_lite::StreamExt as _;
            let result = zbus::block_on(async {
                let connection = zbus::Connection::session().await?;
                if let Ok(app_id) = "com.aspik.terminal".parse::<AppID>()
                    && let Err(err) = ashpd::register_host_app_with_connection(
                        connection.clone(),
                        app_id,
                    )
                    .await
                    && stats_enabled()
                {
                    eprintln!("aspi-k: portal host app registration failed: {err}");
                }
                let shortcuts = GlobalShortcuts::with_connection(connection).await?;
                let session = shortcuts.create_session(Default::default()).await?;
                let mut activated = Box::pin(shortcuts.receive_activated().await?);
                let shortcut = NewShortcut::new("toggle-window", "Show or hide aspi-k")
                    .preferred_trigger(Some(trigger.as_str()));
                let request = shortcuts
                    .bind_shortcuts(&session, &[shortcut], None, Default::default())
                    .await?;
                let bound = request.response()?;
                if stats_enabled() {
                    let bound_list: Vec<String> = bound
                        .shortcuts()
                        .iter()
                        .map(|item| {
                            format!("{} ({})", item.id(), item.trigger_description())
                        })
                        .collect();
                    eprintln!(
                        "aspi-k: Wayland portal hotkey bound for {chord:?}: {}",
                        bound_list.join(", ")
                    );
                }
                while let Some(event) = activated.next().await {
                    if event.shortcut_id() == "toggle-window" {
                        TOGGLE_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                Ok::<(), ashpd::Error>(())
            });
            if let Err(err) = result {
                eprintln!(
                    "aspi-k: Wayland global shortcut portal failed ({err}); bind a compositor shortcut to `aspi-k --toggle`"
                );
            }
        })
        .is_ok()
}

/// Register the configured global hotkey (if any) and bridge presses to the
/// single-instance toggle flag. The returned manager must be kept alive.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn start_global_hotkey() -> Option<global_hotkey::GlobalHotKeyManager> {
    use global_hotkey::GlobalHotKeyEvent;
    use global_hotkey::hotkey::HotKey;
    let config = aspi_k_config::load(&aspi_k_config::default_path()).ok()?;
    let chord = config.window.hotkey?;
    let hotkey: HotKey = match chord.parse() {
        Ok(hotkey) => hotkey,
        Err(err) => {
            eprintln!("aspi-k: invalid global hotkey {chord:?}: {err}");
            return None;
        }
    };
    #[cfg(target_os = "linux")]
    if session_is_wayland() {
        let trigger = match chord_to_xdg_trigger(&chord) {
            Some(trigger) => trigger,
            None => {
                eprintln!(
                    "aspi-k: global hotkey {chord:?} cannot be translated for the Wayland portal; bind a compositor shortcut to `aspi-k --toggle`"
                );
                return None;
            }
        };
        if start_wayland_portal_hotkey(chord, trigger) {
            return None;
        }
        eprintln!("aspi-k: could not start Wayland portal hotkey thread");
        return None;
    }
    let manager = match global_hotkey::GlobalHotKeyManager::new() {
        Ok(manager) => manager,
        Err(err) => {
            eprintln!("aspi-k: global hotkey unavailable: {err}");
            return None;
        }
    };
    if let Err(err) = manager.register(hotkey) {
        eprintln!("aspi-k: could not register global hotkey {chord:?}: {err}");
        return None;
    }
    if stats_enabled() {
        eprintln!("aspi-k: registered global hotkey {chord:?}");
    }
    std::thread::spawn(move || {
        let receiver = GlobalHotKeyEvent::receiver();
        while let Ok(event) = receiver.recv() {
            if event.state() == global_hotkey::HotKeyState::Pressed {
                TOGGLE_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
    });
    Some(manager)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn start_global_hotkey() -> Option<global_hotkey::GlobalHotKeyManager> {
    None
}

/// Human summary of a profile's command for the picker/settings lists.
fn profile_command_preview(profile: &aspi_k_config::Profile) -> String {
    let mut summary = if profile.is_serial() {
        format!(
            "serial {} @ {} baud",
            profile.serial.as_deref().unwrap_or_default().trim(),
            profile.baud.unwrap_or(115200)
        )
    } else if profile.is_tcp() {
        format!("tcp {}", profile.tcp.as_deref().unwrap_or_default().trim())
    } else if profile.is_ssh() {
        format!("ssh {}", profile.ssh.as_deref().unwrap_or_default().trim())
    } else {
        profile
            .shell
            .clone()
            .unwrap_or_else(|| "(default shell)".to_string())
    };
    if !profile.args.is_empty() {
        summary.push(' ');
        summary.push_str(&profile.args.join(" "));
    }
    if let Some(jump) = &profile.jump
        && !jump.trim().is_empty()
    {
        summary.push_str(" · via ");
        summary.push_str(jump.trim());
    }
    if let Some(command) = &profile.remote_command
        && !command.trim().is_empty()
    {
        summary.push_str(" · ");
        summary.push_str(command.trim());
    }
    if !profile.forwards.is_empty() {
        summary.push_str(&format!(" · {} tunnel(s)", profile.forwards.len()));
    }
    summary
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
    rows: RowCache,
    exit: Option<Exit>,
    shell: String,
    /// Visual bell indicator until the tab is focused.
    bell: bool,
    /// SSH destination for panes spawned with an SSH profile.
    ssh_target: Option<String>,
    /// Open serial port for serial profiles (no pty).
    serial: Option<serial2::SerialPort>,
    serial_device: Option<String>,
    serial_baud: Option<u32>,
    /// Raw TCP stream for TCP profiles (no pty).
    tcp: Option<std::net::TcpStream>,
    tcp_target: Option<String>,
    /// Title shown in the tab strip: the application's OSC 0/2 title when set,
    /// otherwise the shell's name.
    display_title: String,
    /// Default title when the child has not sent OSC 0/2 (shell/command/remote).
    base_title: String,
    cursor_on: bool,
    last_blink: Instant,
    /// Profile this pane was spawned with, for session restore.
    profile: Option<String>,
    /// Working directory requested at spawn (profile cwd or restored cwd).
    spawn_cwd: Option<std::path::PathBuf>,
    /// Optional raw output log file for this pane.
    log_file: Option<std::fs::File>,
    log_path: Option<std::path::PathBuf>,
    /// ANSI-stripped line stream for output triggers.
    trigger_stream: TriggerStream,
    /// Commands queued until the shell prompt is ready (or fallback timer).
    pending_startup: Vec<String>,
    startup_at: Instant,
    /// Stable pane id linking persisted scrollback and shell state.
    session_id: String,
    /// True for a local interactive shell where sending `exit` flushes history.
    graceful_shell: bool,
}

/// Parsed active conda/venv state reported by shell integration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ShellEnvState {
    conda: Option<String>,
    venv: Option<String>,
}

fn valid_conda_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/'))
}

fn valid_venv_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > 4096
        || path
            .chars()
            .any(|ch| ch.is_control() || ('\u{80}'..='\u{9f}').contains(&ch))
    {
        return false;
    }
    if path.starts_with('/') {
        return true;
    }
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || path.starts_with("\\\\")
}

/// Parse `"conda=<name>;venv=<path>"` emitted by shell integration. Returns
/// `Some(default)` for a valid empty state (environment deactivated).
fn parse_shell_env_spec(spec: &str) -> Option<ShellEnvState> {
    let (conda_part, venv_part) = spec.split_once(';')?;
    let conda_raw = conda_part.strip_prefix("conda=")?;
    let venv_raw = venv_part.strip_prefix("venv=")?;
    if !conda_raw.is_empty() && !valid_conda_env_name(conda_raw) {
        return None;
    }
    if !venv_raw.is_empty() && !valid_venv_path(venv_raw) {
        return None;
    }
    Some(ShellEnvState {
        conda: (!conda_raw.is_empty()).then(|| conda_raw.to_string()),
        venv: (!venv_raw.is_empty()).then(|| venv_raw.to_string()),
    })
}

/// Serialise validated shell env state for the session leaf.
fn format_shell_env_spec(state: &ShellEnvState) -> Option<String> {
    if state.conda.is_none() && state.venv.is_none() {
        return None;
    }
    Some(format!(
        "conda={};venv={}",
        state.conda.as_deref().unwrap_or(""),
        state.venv.as_deref().unwrap_or("")
    ))
}

/// Lowercase shell basename without `.exe`, for cross-platform shell dispatch.
fn shell_base_name(shell: &str) -> String {
    let base = shell.rsplit(['/', '\\']).next().unwrap_or(shell);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

/// Quote a PowerShell literal string (single-quoted; `'` doubled).
fn powershell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Quote a cmd.exe argument for safe literal use.
fn cmd_quote(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

/// Build the startup command that re-activates the saved environment. Values
/// are re-validated and shell-quoted because OSC 1337 can be emitted by any
/// program running in the terminal, not just our shell integration.
fn shell_env_activation_command(state: &ShellEnvState, shell_name: &str) -> Option<String> {
    let base = shell_base_name(shell_name);
    let fish = base == "fish";
    let powershell = base == "pwsh" || base == "powershell";
    let cmd = base == "cmd";
    let quote = |value: &str| {
        if fish {
            fish_quote(value)
        } else if powershell {
            powershell_quote(value)
        } else if cmd {
            cmd_quote(value)
        } else {
            shell_quote(value)
        }
    };
    if let Some(conda) = &state.conda {
        if !valid_conda_env_name(conda) {
            return None;
        }
        return Some(format!("conda activate {}", quote(conda)));
    }
    let venv = state.venv.as_ref()?.trim_end_matches(['\\', '/']);
    if !valid_venv_path(venv) {
        return None;
    }
    if powershell {
        let script = format!("{venv}\\Scripts\\Activate.ps1");
        return Some(format!("& {}", quote(&script)));
    }
    if cmd {
        if venv.contains(['"', '%', '!', '^', '&', '|', '<', '>']) {
            return None;
        }
        let script = format!("{venv}\\Scripts\\activate.bat");
        return Some(quote(&script));
    }
    let script = if fish {
        format!("{venv}/bin/activate.fish")
    } else {
        format!("{venv}/bin/activate")
    };
    Some(format!("source {}", quote(&script)))
}

fn spawn_serial_reader(port: serial2::SerialPort) -> Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0_u8; 4096];
        loop {
            match port.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                    POLL_WAKE.notify();
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    eprintln!("aspi-k: serial read failed: {err}");
                    break;
                }
            }
        }
        POLL_WAKE.notify();
    });
    rx
}

fn connect_tcp(target: &str) -> Result<std::net::TcpStream, String> {
    use std::net::{TcpStream, ToSocketAddrs};
    let addrs: Vec<_> = target
        .to_socket_addrs()
        .map_err(|err| format!("could not resolve {target}: {err}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("{target} resolved to no addresses"));
    }
    let timeout = Duration::from_secs(3);
    let mut last_error = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(err) => last_error = Some(err),
        }
    }
    Err(format!(
        "could not connect to {target}: {}",
        last_error
            .map(|err| err.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

fn spawn_tcp_reader(mut stream: std::net::TcpStream) -> Receiver<Vec<u8>> {
    use std::io::Read;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0_u8; 4096];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                    POLL_WAKE.notify();
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    eprintln!("aspi-k: tcp read failed: {err}");
                    break;
                }
            }
        }
        POLL_WAKE.notify();
    });
    rx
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
        Self::spawn_at_command(palette, config, profile_name, cwd, None, None, None)
    }

    /// Restore a pane from a saved session leaf, reusing its persisted pane id
    /// and optionally re-activating its conda/venv environment.
    fn spawn_restored(
        palette: &Palette,
        config: &Config,
        profile_name: Option<&str>,
        cwd: Option<&std::path::Path>,
        pane_id: Option<&str>,
        shell_env: Option<&str>,
    ) -> Self {
        Self::spawn_at_command(palette, config, profile_name, cwd, None, pane_id, shell_env)
    }

    fn spawn_launch(palette: &Palette, config: &Config, launch: &LaunchOptions) -> Self {
        Self::spawn_at_command(
            palette,
            config,
            launch.profile.as_deref(),
            launch.cwd.as_deref(),
            launch.command.as_deref(),
            None,
            None,
        )
    }

    fn spawn_at_command(
        palette: &Palette,
        config: &Config,
        profile_name: Option<&str>,
        cwd: Option<&std::path::Path>,
        command: Option<&[String]>,
        pane_id: Option<&str>,
        shell_env: Option<&str>,
    ) -> Self {
        let profile = aspi_k_config::profile_named(config, profile_name);
        let restored_id = pane_id
            .filter(|id| session::valid_pane_id(id))
            .map(str::to_string);
        let session_id = restored_id.clone().unwrap_or_else(session::new_pane_id);
        let persisted_scrollback = if config.persist_scrollback && restored_id.is_some() {
            session::load_scrollback_in(&session::scrollback_dir(), &session_id)
        } else {
            None
        };
        if command.is_none()
            && let Some(device) = profile
                .serial
                .as_deref()
                .map(str::trim)
                .filter(|device| !device.is_empty())
                .map(str::to_string)
        {
            let baud = profile.baud.unwrap_or(115200);
            let (serial, rx) = match serial2::SerialPort::open(&device, baud) {
                Ok(port) => match port.try_clone() {
                    Ok(reader) => (Some(port), spawn_serial_reader(reader)),
                    Err(err) => {
                        eprintln!("aspi-k: could not clone serial reader for {device}: {err}");
                        let (_tx, rx) = std::sync::mpsc::channel();
                        (Some(port), rx)
                    }
                },
                Err(err) => {
                    eprintln!("aspi-k: could not open serial {device} at {baud} baud: {err}");
                    let (_tx, rx) = std::sync::mpsc::channel();
                    (None, rx)
                }
            };
            let mut term = Terminal::new(COLS, ROWS, config.scrollback);
            term.set_palette(*palette);
            term.set_min_contrast(config.font.minimum_contrast);
            if let Some(text) = persisted_scrollback.as_deref() {
                term.restore_scrollback(text, config.scrollback.max(1));
            }
            let snapshot = Arc::new(term.snapshot(palette));
            let display_title = display_title(&device);
            let base_title = display_title.clone();
            let pending_startup = profile.startup_commands.clone();
            return Self {
                pty: None,
                serial,
                tcp: None,
                tcp_target: None,
                rx,
                term,
                snapshot,
                layout: LayoutWatcher::new(),
                cache: ShapedCache::new(),
                rows: RowCache::new(),
                exit: None,
                shell: format!("serial {device}"),
                bell: false,
                ssh_target: None,
                serial_device: Some(device),
                serial_baud: Some(baud),
                display_title,
                base_title,
                cursor_on: true,
                last_blink: Instant::now(),
                profile: profile_name.map(str::to_string),
                spawn_cwd: None,
                log_file: None,
                log_path: None,
                trigger_stream: TriggerStream::default(),
                pending_startup,
                startup_at: Instant::now(),
                session_id: session_id.clone(),
                graceful_shell: false,
            };
        }
        if command.is_none()
            && let Some(target) = profile
                .tcp
                .as_deref()
                .map(str::trim)
                .filter(|target| !target.is_empty())
                .map(str::to_string)
        {
            let (tcp, rx) = match connect_tcp(&target) {
                Ok(stream) => match stream.try_clone() {
                    Ok(reader) => (Some(stream), spawn_tcp_reader(reader)),
                    Err(err) => {
                        eprintln!("aspi-k: could not clone tcp reader for {target}: {err}");
                        let (_tx, rx) = std::sync::mpsc::channel();
                        (Some(stream), rx)
                    }
                },
                Err(err) => {
                    eprintln!("aspi-k: {err}");
                    let (_tx, rx) = std::sync::mpsc::channel();
                    (None, rx)
                }
            };
            let mut term = Terminal::new(COLS, ROWS, config.scrollback);
            term.set_palette(*palette);
            term.set_min_contrast(config.font.minimum_contrast);
            if let Some(text) = persisted_scrollback.as_deref() {
                term.restore_scrollback(text, config.scrollback.max(1));
            }
            let snapshot = Arc::new(term.snapshot(palette));
            let display_title = display_title(&format!("tcp {target}"));
            let base_title = display_title.clone();
            let pending_startup = profile.startup_commands.clone();
            return Self {
                pty: None,
                serial: None,
                tcp,
                tcp_target: Some(target.clone()),
                rx,
                term,
                snapshot,
                layout: LayoutWatcher::new(),
                cache: ShapedCache::new(),
                rows: RowCache::new(),
                exit: None,
                shell: format!("tcp {target}"),
                bell: false,
                ssh_target: None,
                serial_device: None,
                serial_baud: None,
                display_title,
                base_title,
                cursor_on: true,
                last_blink: Instant::now(),
                profile: profile_name.map(str::to_string),
                spawn_cwd: None,
                log_file: None,
                log_path: None,
                trigger_stream: TriggerStream::default(),
                pending_startup,
                startup_at: Instant::now(),
                session_id: session_id.clone(),
                graceful_shell: false,
            };
        }
        let local_shell = profile
            .shell
            .as_ref()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(default_shell);
        let shell_name = local_shell.display().to_string();
        let ssh_target = if command.is_some() {
            None
        } else {
            profile
                .ssh
                .as_deref()
                .map(str::trim)
                .filter(|target| !target.is_empty())
                .map(str::to_string)
        };

        let mut pending_startup = if command.is_some() {
            Vec::new()
        } else if !profile.startup_commands.is_empty() {
            profile.startup_commands.clone()
        } else if ssh_target.is_none() {
            config.startup_commands.clone()
        } else {
            Vec::new()
        };
        if config.restore_shell_env
            && command.is_none()
            && ssh_target.is_none()
            && let Some(state) = shell_env.and_then(parse_shell_env_spec)
            && let Some(activation) = shell_env_activation_command(&state, &shell_name)
        {
            pending_startup.insert(0, activation);
        }
        let (program, mut args, initial_title) =
            if let Some(command) = command.filter(|cmd| !cmd.is_empty()) {
                let program = command[0].clone();
                let title = std::path::Path::new(&program)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(&program)
                    .to_string();
                (program, command[1..].to_vec(), title)
            } else if let Some(target) = &ssh_target {
                let (destination, port) = parse_ssh_target(target);
                let mut args = profile.args.clone();
                if let Some(jump) = profile
                    .jump
                    .as_deref()
                    .map(str::trim)
                    .filter(|jump| !jump.is_empty())
                {
                    args.push("-J".to_string());
                    args.push(jump.to_string());
                }
                if let Some(port) = port {
                    args.push("-p".to_string());
                    args.push(port);
                }
                args.push(destination);
                if let Some(command) = profile
                    .remote_command
                    .as_deref()
                    .map(str::trim)
                    .filter(|cmd| !cmd.is_empty())
                {
                    args.push(command.to_string());
                }
                let program = std::env::current_exe().map_or_else(
                    |_| "ssh".to_string(),
                    |path| path.to_string_lossy().into_owned(),
                );
                let mut helper_args = vec!["buff".to_string(), "ssh".to_string()];
                helper_args.extend(args);
                (program, helper_args, target.clone())
            } else {
                let title = std::path::Path::new(&shell_name)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(&shell_name);
                let title = title
                    .strip_suffix(".exe")
                    .or_else(|| title.strip_suffix(".EXE"))
                    .unwrap_or(title)
                    .to_string();
                (shell_name.clone(), profile.args.clone(), title)
            };

        let mut injection_env: Vec<(String, String)> = Vec::new();
        if command.is_none() && ssh_target.is_none() {
            let shell_dir = aspi_k_config::default_path()
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join("shell");
            if let Some(envs) =
                inject_shell_integration(&shell_dir, &shell_name, &mut args, &profile.env)
            {
                injection_env = envs;
            }
        }
        let mut pty_config = PtyConfig::new(program.clone());
        for arg in &args {
            pty_config = pty_config.with_arg(arg.clone());
        }
        // A restored cwd wins over the profile's for local shells, if it exists.
        // SSH profiles keep only their configured local working directory; a
        // remote OSC 7 cwd is not a valid path on this machine.
        let spawn_cwd = if ssh_target.is_some() {
            profile.resolved_cwd()
        } else {
            cwd.filter(|path| path.is_dir())
                .map(std::path::Path::to_path_buf)
                .or_else(|| profile.resolved_cwd())
        };
        if let Some(cwd) = &spawn_cwd {
            pty_config = pty_config.with_cwd(cwd.clone());
        }
        for (key, value) in &profile.env {
            pty_config = pty_config.with_env(key.clone(), value.clone());
        }
        for (key, value) in &injection_env {
            pty_config = pty_config.with_env(key.clone(), value.clone());
        }
        let has_synced_history =
            session::load_synced_history_in(&session::history_dir(), &session_id).is_some();
        if (config.separate_pane_history || has_synced_history)
            && command.is_none()
            && ssh_target.is_none()
        {
            let base = shell_base_name(&shell_name);
            let base = base.as_str();
            let home = aspi_k_config::home_dir();
            match base {
                "bash" | "zsh" => {
                    let (extension, seed_name) = if base == "bash" {
                        ("bash_history", ".bash_history")
                    } else {
                        ("zsh_history", ".zsh_history")
                    };
                    let seed = home.as_ref().map(|home| home.join(seed_name));
                    match session::prepare_history_file_in(
                        &session::history_dir(),
                        &session_id,
                        extension,
                        seed.as_deref(),
                    ) {
                        Ok(path) => {
                            let path = path.to_string_lossy().into_owned();
                            pty_config = pty_config.with_env("HISTFILE", path.clone());
                            pty_config = pty_config.with_env("ASPI_K_HISTORY_FILE", path);
                        }
                        Err(err) => eprintln!("aspi-k: could not prepare pane history: {err}"),
                    }
                }
                "fish" => {
                    let _ = cloud_sync::prepare_fish_history_for_pane(&session_id);
                    let history_session = format!("aspi_k_{}", session_id.replace('-', "_"));
                    pty_config =
                        pty_config.with_env("ASPI_K_HISTORY_SESSION", history_session.clone());
                    pty_config = pty_config.with_env("fish_history", history_session);
                }
                "pwsh" | "powershell" => {
                    let seed = std::env::var_os("APPDATA")
                        .filter(|value| !value.is_empty())
                        .map(std::path::PathBuf::from)
                        .or_else(|| {
                            home.as_ref().map(|home| {
                                home.join("AppData")
                                    .join("Roaming")
                                    .join("Microsoft")
                                    .join("Windows")
                                    .join("PowerShell")
                                    .join("PSReadLine")
                            })
                        })
                        .map(|dir| dir.join("ConsoleHost_history.txt"));
                    match session::prepare_history_file_in(
                        &session::history_dir(),
                        &session_id,
                        "ps_history",
                        seed.as_deref(),
                    ) {
                        Ok(path) => {
                            let path = path.to_string_lossy().into_owned();
                            pty_config = pty_config.with_env("ASPI_K_HISTORY_FILE", path);
                        }
                        Err(err) => eprintln!("aspi-k: could not prepare pane history: {err}"),
                    }
                }
                _ => {}
            }
        }
        pty_config = pty_config.with_env(
            "ASPI_CONFIG",
            aspi_k_config::default_path().to_string_lossy().into_owned(),
        );

        let (pty, rx) = match Pty::spawn(&pty_config) {
            Ok(mut pty) => match pty.spawn_reader_with_wake(|| POLL_WAKE.notify()) {
                Ok(rx) => (Some(pty), rx),
                Err(err) => {
                    eprintln!("aspi-k: could not start pty reader: {err:#}");
                    let (_tx, rx) = std::sync::mpsc::channel();
                    (Some(pty), rx)
                }
            },
            Err(err) => {
                eprintln!("aspi-k: could not spawn {program}: {err:#}");
                let (_tx, rx) = std::sync::mpsc::channel();
                (None, rx)
            }
        };

        let mut term = Terminal::new(COLS, ROWS, config.scrollback);
        term.set_palette(*palette);
        term.set_min_contrast(config.font.minimum_contrast);
        if let Some(text) = persisted_scrollback.as_deref() {
            term.restore_scrollback(text, config.scrollback.max(1));
        }
        let snapshot = Arc::new(term.snapshot(palette));

        let display_title = display_title(&initial_title);
        let base_title = display_title.clone();
        let graceful_shell = command.is_none() && ssh_target.is_none();

        Self {
            pty,
            rx,
            term,
            snapshot,
            layout: LayoutWatcher::new(),
            cache: ShapedCache::new(),
            rows: RowCache::new(),
            exit: None,
            shell: shell_name,
            bell: false,
            ssh_target,
            serial: None,
            serial_device: None,
            serial_baud: None,
            tcp: None,
            tcp_target: None,
            display_title,
            base_title,
            cursor_on: true,
            last_blink: Instant::now(),
            profile: profile_name.map(str::to_string),
            spawn_cwd,
            log_file: None,
            log_path: None,
            trigger_stream: TriggerStream::default(),
            pending_startup,
            startup_at: Instant::now(),
            session_id,
            graceful_shell,
        }
    }

    /// Last observed conda/venv environment spec, validated for session storage.
    fn shell_env_state(&self) -> Option<String> {
        let raw = self.term.user_var("aspi_shell_env")?;
        format_shell_env_spec(&parse_shell_env_spec(raw)?)
    }

    /// Persist this pane's scrollback text (with colours as safe SGR) next to
    /// the session.
    fn save_scrollback(&self, palette: Palette) {
        let text = self.term.scrollback_styled_text(&palette);
        if let Err(err) =
            session::save_scrollback_in(&session::scrollback_dir(), &self.session_id, &text)
            && stats_enabled()
        {
            eprintln!(
                "aspi-k: could not save scrollback for {}: {err}",
                self.session_id
            );
        }
    }

    /// Close the PTY cleanly: at a local shell prompt send `exit` so bash/zsh
    /// flush history, wait briefly, then drop/kill whatever remains.
    fn shutdown_gracefully(&mut self) {
        if self.exit.is_none()
            && self.graceful_shell
            && self.pty.is_some()
            && !self.has_running_job()
        {
            self.write(b"exit\r");
            let deadline = Instant::now() + Duration::from_millis(300);
            while Instant::now() < deadline {
                let Some(pty) = self.pty.as_mut() else { break };
                match pty.try_wait() {
                    Ok(Some(exit)) => {
                        self.exit = Some(exit);
                        break;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                    Err(_) => break,
                }
            }
        }
        if let Some(mut pty) = self.pty.take() {
            if self.exit.is_none() {
                let _ = pty.kill();
            }
            drop(pty);
        }
        self.serial = None;
        self.tcp = None;
    }

    /// Best-effort check for a running foreground/background job in this pane.
    fn has_running_job(&self) -> bool {
        if self.exit.is_some() {
            return false;
        }
        if self.tcp.is_some() || self.serial.is_some() {
            return true;
        }
        if let Some(command) = self.term.last_command()
            && command.output_end.is_none()
        {
            return true;
        }
        #[cfg(target_os = "linux")]
        if let Some(pid) = self.pty.as_ref().and_then(Pty::pid) {
            let path = format!("/proc/{pid}/task/{pid}/children");
            if let Ok(children) = std::fs::read_to_string(path)
                && !children.trim().is_empty()
            {
                return true;
            }
        }
        false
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

    fn default_title(&self) -> String {
        self.base_title.clone()
    }

    /// Re-read the title the application set (OSC 0/2). Returns true if it changed.
    fn sync_title(&mut self) -> bool {
        let next = display_title(&self.term.title().unwrap_or_else(|| self.default_title()));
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
    /// Returns `(alive, changed, trigger_events)`.
    fn drain(
        &mut self,
        palette: &Palette,
        triggers: &[CompiledTrigger],
    ) -> (bool, bool, Vec<TriggerEvent>) {
        let mut got_data = false;
        let mut chunks = 0_usize;
        let mut bytes = 0_usize;
        let mut events = Vec::new();

        loop {
            match self.rx.try_recv() {
                Ok(chunk) => {
                    bytes += chunk.len();
                    chunks += 1;
                    if let Some(file) = self.log_file.as_mut() {
                        let _ = std::io::Write::write_all(file, &chunk);
                    }
                    self.trigger_stream.feed(&chunk, triggers, &mut events);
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
                    self.serial = None;
                    self.tcp = None;
                    if got_data {
                        self.refresh(palette);
                        self.flush_replies();
                    }
                    let title_changed = self.sync_title();
                    return (false, got_data || title_changed, events);
                }
            }
        }

        if got_data {
            self.refresh(palette);
            self.flush_replies();
        }
        self.maybe_send_startup();

        let title_changed = self.sync_title();
        (true, got_data || title_changed, events)
    }

    /// Send queued startup commands once a shell-integration prompt appears, or
    /// after an 800 ms fallback for shells without integration.
    fn maybe_send_startup(&mut self) {
        if self.pending_startup.is_empty() {
            return;
        }
        let prompt_seen = !self.term.prompt_lines().is_empty();
        if !prompt_seen && self.startup_at.elapsed() < Duration::from_millis(800) {
            return;
        }
        let commands = std::mem::take(&mut self.pending_startup);
        for command in commands {
            if stats_enabled() {
                eprintln!("aspi-k startup: {command:?}");
            }
            let mut bytes = command.into_bytes();
            bytes.push(b'\r');
            self.write(&bytes);
        }
    }

    /// Forward replies queued by the emulator for the child. Only called when
    /// input was fed (or the pane is closing): on an idle tick there is nothing
    /// to flush, so we avoid three listener locks per pane per wakeup.
    fn flush_replies(&mut self) {
        let replies = self.term.take_replies();
        for reply in replies {
            self.write(reply.as_bytes());
        }
        if let Some(geometry) = self.layout.geometry() {
            let cell_width = geometry.cell_w.round().clamp(1.0, f32::from(u16::MAX)) as u16;
            let cell_height = geometry.cell_h.round().clamp(1.0, f32::from(u16::MAX)) as u16;
            let replies = self.term.take_size_request_replies(cell_width, cell_height);
            for reply in replies {
                self.write(reply.as_bytes());
            }
            let replies = self
                .term
                .take_cell_size_request_replies(cell_width, cell_height);
            for reply in replies {
                self.write(reply.as_bytes());
            }
        }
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
        if !self.term.cursor_visible() || self.term.cursor_shape() == aspi_k_vt::CursorShape::Hidden
        {
            return false;
        }
        if self.last_blink.elapsed() >= Duration::from_millis(530) {
            self.last_blink = Instant::now();
            self.cursor_on = !self.cursor_on;
            return true;
        }
        false
    }

    fn refresh(&mut self, palette: &Palette) {
        let damage = self.term.take_damage();
        if let Some(snapshot) = Arc::get_mut(&mut self.snapshot) {
            self.term.update_snapshot(palette, snapshot, &damage);
        } else {
            let mut snapshot = (*self.snapshot).clone();
            self.term.update_snapshot(palette, &mut snapshot, &damage);
            self.snapshot = Arc::new(snapshot);
        }
        self.rows.invalidate(&damage);
    }

    /// Force a complete snapshot + row-cache rebuild (palette/theme change).
    fn refresh_full(&mut self, palette: &Palette, min_contrast: f32) {
        self.term.set_palette(*palette);
        self.term.set_min_contrast(min_contrast);
        let _ = self.term.take_damage();
        self.snapshot = Arc::new(self.term.snapshot(palette));
        self.rows.clear();
    }

    fn cell_at(&self, position: gpui::Point<gpui::Pixels>) -> Option<(usize, usize)> {
        self.layout
            .geometry()?
            .cell_at(f32::from(position.x), f32::from(position.y))
    }

    /// Send a mouse event to the application if it asked for mouse reporting.
    fn report_mouse(
        &mut self,
        row: usize,
        col: usize,
        button: u8,
        press: bool,
        pixel: Option<(f32, f32)>,
    ) -> bool {
        if self.term.mouse_reporting() == MouseReporting::Off {
            return false;
        }
        let encoding = self.term.mouse_encoding();
        let (cell_x, cell_y) = (col + 1, row + 1);
        let (pixel_x, pixel_y) = pixel
            .and_then(|(x, y)| {
                self.layout.geometry().map(|g| {
                    (
                        ((x - g.origin_x).max(0.0) as usize) + 1,
                        ((y - g.origin_y).max(0.0) as usize) + 1,
                    )
                })
            })
            .unwrap_or((cell_x, cell_y));
        let release = !press && matches!(encoding, MouseEncoding::Sgr | MouseEncoding::SgrPixels);
        let seq = match encoding {
            MouseEncoding::Sgr => {
                let final_byte = if press { 'M' } else { 'm' };
                format!("\x1b[<{button};{cell_x};{cell_y}{final_byte}")
            }
            MouseEncoding::SgrPixels => {
                let final_byte = if press { 'M' } else { 'm' };
                format!("\x1b[<{button};{pixel_x};{pixel_y}{final_byte}")
            }
            MouseEncoding::Urxvt => {
                let cb = if press { button } else { 3 } + 32;
                format!("\x1b[{cb};{cell_x};{cell_y}M")
            }
            MouseEncoding::Utf8 => {
                let cb = if press { button } else { 3 } + 32;
                let ch = |v: usize| char::from_u32((32 + v.min(2014)) as u32).unwrap_or('\u{7f}');
                format!("\x1b[M{}{}{}", ch(cb as usize), ch(cell_x), ch(cell_y))
            }
            MouseEncoding::Default => {
                let cb = if press { button } else { 3 } + 32;
                format!(
                    "\x1b[M{}{}{}",
                    char::from_u32(u32::from(cb)).unwrap_or('\u{7f}'),
                    char::from_u32(32 + cell_x.min(223) as u32).unwrap_or('\u{7f}'),
                    char::from_u32(32 + cell_y.min(223) as u32).unwrap_or('\u{7f}')
                )
            }
        };
        if stats_enabled() {
            eprintln!("aspi-k mouse: {seq:?}");
        }
        self.write(seq.as_bytes());
        let _ = release;
        true
    }

    fn write(&mut self, bytes: &[u8]) {
        if let Some(pty) = self.pty.as_mut() {
            if let Err(err) = pty.write(bytes) {
                eprintln!("aspi-k: write to pty failed: {err}");
            }
        } else if let Some(serial) = self.serial.as_ref()
            && let Err(err) = serial.write_all(bytes)
        {
            eprintln!("aspi-k: write to serial failed: {err}");
        } else if let Some(tcp) = self.tcp.as_mut()
            && let Err(err) = std::io::Write::write_all(tcp, bytes)
        {
            eprintln!("aspi-k: write to tcp failed: {err}");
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

/// Destructive actions awaiting confirmation.
#[derive(Debug, Clone)]
enum ConfirmAction {
    ResetConfig,
    OverwriteWorkspace(String),
    CloudPush,
    CloudPushForce,
    CloudSignOut,
    Paste(String),
    CloseTab(usize),
    ClosePane { tab: usize, pane: usize },
    CloseWindow,
}

#[derive(Debug, Clone)]
struct ConfirmPrompt {
    action: ConfirmAction,
    message: String,
}

/// Export/import configuration prompt mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigIoKind {
    Export,
    Import,
    WorkspacesExport,
    WorkspacesImport,
    ProfilesExport,
    ProfilesImport,
    ScrollbackExport,
}

#[derive(Debug, Clone)]
struct ConfigIoPrompt {
    kind: ConfigIoKind,
    value: String,
    error: Option<String>,
}

/// Monospace font family picker state.
#[derive(Debug, Clone)]
struct FontPickerState {
    names: Vec<String>,
    selected: usize,
}

/// Command palette state: query text and highlighted row.
struct PaletteState {
    query: String,
    selected: usize,
}

/// Which page of the settings panel is visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    General,
    Workspaces,
    CloudSync,
    Appearance,
    Profiles,
    Keys,
}

/// Which form the modal editor is currently editing.
#[derive(Debug, Clone)]
enum FormKind {
    Profile { original: Option<String> },
    Font,
    Theme,
    Transfer { profile: String, upload: bool },
    Hotkey,
    TabColors,
    Triggers,
    CloudSync,
}

#[derive(Debug, Clone)]
struct FormField {
    label: &'static str,
    value: String,
}

/// A simple keyboard-driven multi-field editor opened from the settings panel.
#[derive(Debug, Clone)]
struct ConfigForm {
    kind: FormKind,
    title: String,
    fields: Vec<FormField>,
    active: usize,
    error: Option<String>,
}

/// Parse comma-separated `KEY=VALUE` entries into the profile env map.
fn parse_forward_specs(raw: &str) -> Result<Vec<String>, String> {
    let mut specs = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let kind = part.chars().next().unwrap_or_default().to_ascii_uppercase();
        if !matches!(kind, 'L' | 'R' | 'D') {
            return Err(format!("forward {part:?} must start with L, R or D"));
        }
        let rest = part[1..].trim_start_matches([' ', ':']).trim();
        if rest.is_empty() {
            return Err(format!("forward {part:?} is missing its target"));
        }
        specs.push(format!("{kind} {rest}"));
    }
    Ok(specs)
}

/// Build the argument list for `ssh -N` port forwards from an SSH profile.
fn ssh_tunnel_args(profile: &aspi_k_config::Profile) -> Option<Vec<String>> {
    let target = profile.ssh.as_deref()?.trim();
    if target.is_empty() || profile.forwards.is_empty() {
        return None;
    }
    let (destination, port) = parse_ssh_target(target);
    let mut args = profile.args.clone();
    if let Some(jump) = profile
        .jump
        .as_deref()
        .map(str::trim)
        .filter(|jump| !jump.is_empty())
    {
        args.push("-J".to_string());
        args.push(jump.to_string());
    }
    args.push("-N".to_string());
    if let Some(port) = port {
        args.push("-p".to_string());
        args.push(port);
    }
    let mut forwards = 0_usize;
    for spec in &profile.forwards {
        let spec = spec.trim();
        let kind = spec.chars().next().unwrap_or_default().to_ascii_uppercase();
        if !matches!(kind, 'L' | 'R' | 'D') {
            continue;
        }
        let rest = spec[1..].trim_start_matches([' ', ':']).trim();
        if rest.is_empty() {
            continue;
        }
        args.push(format!("-{kind}"));
        args.push(rest.to_string());
        forwards += 1;
    }
    if forwards == 0 {
        return None;
    }
    args.push(destination);
    Some(args)
}

fn parse_env_list(raw: &str) -> Result<std::collections::BTreeMap<String, String>, String> {
    let mut env = std::collections::BTreeMap::new();
    for item in raw.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let Some((key, value)) = item.split_once('=') else {
            return Err(format!("env entry {item:?} is not KEY=VALUE"));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("env entry {item:?} has an empty key"));
        }
        env.insert(key.to_string(), value.trim().to_string());
    }
    Ok(env)
}

/// Parse a comma/whitespace-separated list of 16 ANSI hex colours.
fn parse_ansi_list(raw: &str) -> Result<Option<Vec<String>>, String> {
    let values: Vec<String> = raw
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .collect();
    if values.is_empty() {
        return Ok(None);
    }
    if values.len() != 16 {
        return Err(format!("ANSI colours: expected 16, got {}", values.len()));
    }
    Ok(Some(values))
}

fn format_env(env: &std::collections::BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// One command palette entry.
#[derive(Clone)]
enum Command {
    NewWindow,
    ReopenTab,
    RenameTab,
    ChooseFont,
    DuplicateTab,
    TogglePaneMaximize,
    SwapPaneNext,
    SwapPanePrev,
    GrowPane,
    ShrinkPane,
    RotateSplit,
    ClearScrollback,
    SelectAll,
    ResetTerminal,
    CopyScreen,
    ClearSelection,
    OpenSettingsPage(SettingsPage),
    CopyLastCmd,
    CopyLastOutput,
    ScrollToLastCommandOutput,
    SaveProfile,
    SaveWorkspace,
    LoadWorkspace(String),
    DefaultWorkspace(Option<String>),
    RenameWorkspace(String),
    DeleteWorkspace(String),
    ReloadConfig,
    OpenConfigFile,
    ExportConfig,
    ImportConfig,
    ExportWorkspaces,
    ImportWorkspaces,
    ExportProfiles,
    ImportProfiles,
    ResetConfig,
    OpenConfigFolder,
    CopyConfigPath,
    OpenWorkspacesFolder,
    CopyWorkspacesPath,
    OpenSessionFolder,
    CopySessionPath,
    CopyCurrentLine,
    InstallShellIntegration,
    InstallDesktopEntry,
    StartTunnels(String),
    StopTunnels,
    TestSsh(String),
    CheckUpdates,
    InstallUpdate,
    SftpDownload,
    SftpUpload,
    SetHotkey,
    LinkHints,
    CopyMode,
    SelectLastOutput,
    PromptUp,
    PromptDown,
    CycleTabBarPosition,
    EditTabColors,
    EditTriggers,
    ToggleBroadcast,
    ApplyLayoutPreset(split::LayoutPreset),
    ToggleLogging,
    ExportScrollback,
    WindowMinimize,
    WindowZoom,
    WindowFullscreen,
    Tab(usize),
    Profile(Option<String>),
    Split(split::Direction),
    ClosePane,
    Theme(String),
    ToggleFollowSystemTheme,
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

/// Pixel span of the split containing `geometries`, measured from the outer
/// edges of its leaves. Interior dividers are already part of that extent; the
/// dragged split's own divider is excluded because flex-grow shares only the
/// remaining content box.
fn divider_axis_span(
    geometries: &[aspi_k_view::GridGeometry],
    direction: split::Direction,
) -> Option<f32> {
    let first = geometries.first()?;
    let (min, max) = match direction {
        split::Direction::Horizontal => {
            let min = geometries
                .iter()
                .map(|g| g.origin_x)
                .fold(first.origin_x, f32::min);
            let max = geometries
                .iter()
                .map(|g| g.origin_x + g.width)
                .fold(first.origin_x + first.width, f32::max);
            (min, max)
        }
        split::Direction::Vertical => {
            let min = geometries
                .iter()
                .map(|g| g.origin_y)
                .fold(first.origin_y, f32::min);
            let max = geometries
                .iter()
                .map(|g| g.origin_y + g.height)
                .fold(first.origin_y + first.height, f32::max);
            (min, max)
        }
    };
    Some((max - min - DIVIDER_SIZE).max(1.0))
}

#[derive(Debug, Clone)]
struct HintTarget {
    label: String,
    row: usize,
    start: usize,
    target: String,
}

#[derive(Debug, Clone)]
struct HintsState {
    targets: Vec<HintTarget>,
    typed: String,
}

#[derive(Debug, Clone)]
struct CopyModeState {
    anchor: (usize, usize),
    cursor: (usize, usize),
}

struct SearchState {
    query: String,
    matches: Vec<SearchMatch>,
    current: usize,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    history_pos: Option<usize>,
}

/// A tab: a tree of panes, one of which has focus.
struct Tab {
    panes: std::collections::BTreeMap<usize, Pane>,
    tree: split::SplitTree,
    focused: usize,
    /// When set, only this pane is rendered (pane maximize/zoom).
    maximized: Option<usize>,
    /// User-chosen tab title; overrides the focused pane's OSC/shell title.
    custom_title: Option<String>,
}

impl Tab {
    fn new(palette: &Palette, config: &Config) -> Self {
        Self::new_with_profile(palette, config, None)
    }

    fn new_with_profile(palette: &Palette, config: &Config, profile: Option<&str>) -> Self {
        Self::new_with_profile_at(palette, config, profile, None)
    }

    fn new_with_profile_at(
        palette: &Palette,
        config: &Config,
        profile: Option<&str>,
        cwd: Option<&std::path::Path>,
    ) -> Self {
        let mut panes = std::collections::BTreeMap::new();
        panes.insert(0, Pane::spawn_at(palette, config, profile, cwd));
        Self {
            panes,
            tree: split::SplitTree::new(),
            focused: 0,
            maximized: None,
            custom_title: None,
        }
    }

    fn new_with_launch(palette: &Palette, config: &Config, launch: &LaunchOptions) -> Self {
        let mut panes = std::collections::BTreeMap::new();
        panes.insert(0, Pane::spawn_launch(palette, config, launch));
        Self {
            panes,
            tree: split::SplitTree::new(),
            focused: 0,
            maximized: None,
            custom_title: launch.title.clone(),
        }
    }

    /// Rebuild a tab from a saved session node; pane ids are assigned in order.
    fn from_session(palette: &Palette, config: &Config, node: &session::SessionNode) -> Self {
        let (custom_title, content) = match node {
            session::SessionNode::Titled { title, node } => (Some(title.clone()), node.as_ref()),
            other => (None, other),
        };
        let mut panes = std::collections::BTreeMap::new();
        let mut next_id = 0;
        let root = Self::build_session_node(content, palette, config, &mut panes, &mut next_id);
        let tree = split::SplitTree::from_root(root);
        let focused = tree.leaves().first().copied().unwrap_or(0);
        Self {
            panes,
            tree,
            focused,
            maximized: None,
            custom_title,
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
            session::SessionNode::Titled { node, .. } => {
                Self::build_session_node(node, palette, config, panes, next_id)
            }
            session::SessionNode::Leaf {
                profile,
                cwd,
                pane_id,
                shell_env,
            } => {
                let id = *next_id;
                *next_id += 1;
                let pane = Pane::spawn_restored(
                    palette,
                    config,
                    profile.as_deref(),
                    cwd.as_deref().map(std::path::Path::new),
                    pane_id.as_deref(),
                    shell_env.as_deref(),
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

    fn has_running_job(&self) -> bool {
        self.panes.values().any(Pane::has_running_job)
    }

    /// This tab as a session node, with each pane's live cwd and optional title.
    fn session_node(&self) -> session::SessionNode {
        let content = Self::node_to_session(self.tree.root(), &self.panes);
        match &self.custom_title {
            Some(title) => session::SessionNode::Titled {
                title: title.clone(),
                node: Box::new(content),
            },
            None => content,
        }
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
                    pane_id: Some(pane.session_id.clone()),
                    shell_env: pane.shell_env_state(),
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
        self.custom_title
            .clone()
            .unwrap_or_else(|| self.focused().title())
    }

    /// Split the focused pane. Returns the new pane id.
    fn split(
        &mut self,
        palette: &Palette,
        config: &Config,
        direction: split::Direction,
    ) -> Option<usize> {
        let new_id = self.tree.split(self.focused, direction)?;
        // New panes inherit the focused pane's profile, so splitting an SSH
        // session opens another session for the same target (not a local shell).
        let profile = self.focused().profile.clone();
        self.panes
            .insert(new_id, Pane::spawn(palette, config, profile.as_deref()));
        self.focused = new_id;
        self.maximized = None;
        Some(new_id)
    }

    fn focus(&mut self, id: usize) {
        if let Some(pane) = self.panes.get_mut(&id) {
            pane.bell = false;
            if self.focused != id {
                self.maximized = None;
            }
            self.focused = id;
        }
    }

    fn toggle_maximize(&mut self) {
        if self.maximized.take().is_none() && self.tree.len() > 1 {
            self.maximized = Some(self.focused);
        }
    }

    /// Close the focused pane. Returns false when it was the last one.
    fn close_focused(&mut self) -> bool {
        if self.tree.len() <= 1 {
            return false;
        }
        let closing = self.focused;
        let next = self.tree.neighbour(closing, true).unwrap_or(0);
        if self.maximized == Some(closing) {
            self.maximized = None;
        }
        self.tree.remove(closing);
        if let Some(mut pane) = self.panes.remove(&closing) {
            pane.shutdown_gracefully();
        }
        self.focused = next;
        true
    }
}

/// Scroll a specific pane (the one under the pointer) by `lines`; returns true
/// when the pane actually scrolled. Mouse-reporting panes receive wheel events
/// instead and are handled by the caller.
fn scroll_pane_by(tab: &mut Tab, id: usize, lines: i32, palette: &Palette) -> bool {
    let Some(pane) = tab.panes.get_mut(&id) else {
        return false;
    };
    if lines == 0 || pane.term.mouse_reporting() != MouseReporting::Off {
        return false;
    }
    pane.term.scroll(lines);
    pane.refresh(palette);
    true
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
    /// Open tab context menu: (tab index, selected item, screen x, screen y).
    tab_menu: Option<(usize, usize, f32, f32)>,
    settings_open: bool,
    settings_page: SettingsPage,
    /// Last config load/save/validation error, shown in the settings panel.
    config_error: Option<String>,
    /// Informational status (update check, tunnel manager) shown in settings.
    notice: Option<String>,
    /// Local cloud sync configuration and last-known remote metadata.
    cloud_sync_state: cloud_sync::SyncState,
    /// Current background cloud sync job (check/push/pull).
    cloud_sync_job: Option<CloudSyncJob>,
    /// Content id of the local snapshot computed by the latest cloud check/pull.
    cloud_sync_local_id: Option<String>,
    /// Last cloud sync error shown in the Cloud Sync settings page.
    cloud_sync_error: Option<String>,
    /// In-progress GitHub OAuth Device Flow job.
    cloud_sync_login_job: Option<CloudLoginJob>,
    /// Device code modal state while waiting for GitHub authorization.
    cloud_sync_login_modal: Option<CloudLoginUi>,
    /// Selective cloud review popup (startup check, manual check, Pull, Push conflict).
    cloud_review: Option<CloudReviewUi>,
    /// Delayed check for cloud changes after startup.
    cloud_sync_check_due: Option<Instant>,
    /// When a close review triggers Push, quit after the push succeeds.
    quit_after_push: bool,
    /// Pre-close review popup for unpushed local changes/deletions.
    close_review: Option<CloseReviewUi>,
    /// Background update check/install job.
    update_job: Option<UpdateJob>,
    /// Latest release info found by the update check, ready to install.
    pending_update: Option<UpdateInfo>,
    /// Update tag dismissed from the lightweight tab-strip chip this session.
    dismissed_update_tag: Option<String>,
    /// When the primary window should start its automatic 24h update check.
    auto_update_due: Option<Instant>,
    /// Background remote transfer result channel.
    transfer_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// Background SSH diagnostic result channel.
    ssh_test_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// Taskbar/dock progress reporter.
    progress_reporter: ProgressReporter,
    /// Background SSH port-forward processes owned by this window.
    tunnels: Vec<TunnelProcess>,
    /// Modal multi-field editor (profile, font, theme) when open.
    form: Option<ConfigForm>,
    /// Action currently waiting for a key chord to rebind.
    key_capture: Option<String>,
    commands: Option<PaletteState>,
    /// Last session text written, so the poll task only writes on change.
    last_session: Option<String>,
    /// Named workspace this primary window is currently auto-saving into.
    active_workspace: Option<String>,
    /// Last (workspace name, encoded tabs) written, to skip unchanged saves.
    last_workspace: Option<(String, String)>,
    /// Path of this window's session file (primary uses `session`; secondary
    /// windows use `windows/window-N`).
    session_path: std::path::PathBuf,
    /// True for the primary window (it also restores `default_workspace`/`session`
    /// and exits the app when its last tab/window closes).
    persist_session: bool,
    /// Last applied platform window background mode (0 opaque, 1 transparent, 2 blurred).
    window_bg_mode: u8,
    /// Latest observed window geometry, persisted with the session.
    window_geometry: Option<session::WindowGeometry>,
    /// Geometry last written to disk, so saves skip unchanged geometry.
    last_geometry: Option<session::WindowGeometry>,
    /// Timestamp of the last user input, so the poll loop stays on the fast
    /// cadence briefly after typing.
    last_input: Instant,
    /// Recently closed tabs (session trees) for Reopen closed tab.
    closed_tabs: Vec<session::SessionNode>,
    /// Recent Find queries (oldest first, capped).
    search_history: Vec<String>,
    /// Resolved keymap: action name -> chord, from config defaults + [keys].
    keys: std::collections::BTreeMap<String, String>,
    /// Compiled output triggers from the current config.
    compiled_triggers: Arc<Vec<CompiledTrigger>>,
    /// When set, keyboard/paste/IME input goes to every pane in the active tab.
    broadcast: bool,
    /// Left button is dragging the scrollbar thumb/track.
    scrollbar_drag: bool,
    /// Index of the tab being dragged to a new position, if any.
    tab_drag: Option<usize>,
    /// Set when a drag reordered tabs, so the trailing click is swallowed.
    tab_dragged: bool,
    /// Workspace-name prompt while saving the current workspace.
    workspace_prompt: Option<String>,
    /// Profile-name prompt while saving the focused pane's shell/cwd.
    profile_prompt: Option<String>,
    /// Rename-tab prompt: target tab index + title text.
    rename_tab_prompt: Option<(usize, String)>,
    /// Rename-workspace prompt: (old name, edited name).
    rename_workspace_prompt: Option<(String, String)>,
    /// Export/import config path prompt.
    config_io_prompt: Option<ConfigIoPrompt>,
    /// Destructive-action confirmation dialog.
    confirm: Option<ConfirmPrompt>,
    /// Monospace font family picker overlay.
    font_picker: Option<FontPickerState>,
    /// Split divider being dragged, if any.
    divider_drag: Option<DividerDrag>,
    /// Keyboard link/path hints overlay.
    hints: Option<HintsState>,
    /// Vi-style keyboard copy/selection mode.
    copy_mode: Option<CopyModeState>,
    /// When synchronized output started being held back from painting.
    sync_hold_since: Option<Instant>,
    /// Window focus in/out subscriptions for DEC mode 1004 reporting.
    focus_subs: Vec<Subscription>,
    /// Last observed OS appearance (used for `[theme] follow_system`).
    system_dark: bool,
    /// Keeps the window appearance observer alive for this window.
    _appearance_sub: Option<Subscription>,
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

/// Open a path/URI with the platform handler, detached.
fn open_external(target: &str) {
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = if target.contains("://") {
            let mut command = std::process::Command::new("rundll32");
            command.args(["url.dll,FileProtocolHandler", target]);
            command
        } else if std::path::Path::new(target).exists() {
            let mut command = std::process::Command::new("explorer");
            command.arg(target);
            command
        } else {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "start", "", target]);
            command
        };
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command
            .arg(target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command
            .arg(target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command
    };
    if let Err(err) = command.spawn() {
        eprintln!("aspi-k: could not open {target}: {err}");
    }
}

/// Build a hidden, non-interactive Windows PowerShell command. Used for
/// best-effort tray/notifications/bell/shortcut helpers without console flicker.
#[cfg(target_os = "windows")]
fn windows_powershell(script: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = std::process::Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    command
}

/// Open a URI with the platform handler, detached.
fn open_uri(uri: &str) {
    if stats_enabled() {
        eprintln!("aspi-k: open hyperlink {uri}");
    }
    open_external(uri);
}

/// Convert `0xRRGGBB` + alpha into GPUI `Hsla`.
fn bg_hsla(color: u32, alpha: f32) -> gpui::Hsla {
    let mut color: gpui::Hsla = gpui::rgb(color).into();
    color.a *= alpha.clamp(0.0, 1.0);
    color
}

/// Convert saved geometry into GPUI `WindowBounds`. Returns `None` if nothing was
/// saved so callers can fall back to a centered default.
fn saved_window_bounds(geometry: Option<&session::WindowGeometry>) -> Option<WindowBounds> {
    let geometry = geometry?;
    let bounds = Bounds {
        origin: gpui::point(px(geometry.x), px(geometry.y)),
        size: size(px(geometry.width), px(geometry.height)),
    };
    Some(if geometry.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    })
}

/// Items in the pane context menu, in order.
const MENU_ITEMS: [&str; 4] = ["Split Right", "Split Down", "Close Pane", "New Tab Here"];
/// Items in the tab context menu, in order.
const TAB_MENU_ITEMS: [&str; 4] = ["Rename Tab…", "Duplicate Tab", "New Tab", "Close Tab"];

/// How a window should be initialised/session-managed.
enum WindowMode {
    /// The primary window: restores `default_workspace` or `session` and owns it.
    Primary,
    /// A fresh secondary window with its own per-window session file.
    NewWindow,
    /// A secondary window restored from a saved per-window session file.
    Restored {
        path: std::path::PathBuf,
        tabs: Vec<session::SessionNode>,
    },
}

impl TerminalApp {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(window, cx, WindowMode::Primary)
    }

    /// A fresh window: same config, no session restore or session ownership.
    fn new_window(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(window, cx, WindowMode::NewWindow)
    }

    /// A secondary window restored from a saved per-window session file.
    fn restored_window(
        window: &mut Window,
        cx: &mut Context<Self>,
        path: std::path::PathBuf,
        tabs: Vec<session::SessionNode>,
    ) -> Self {
        Self::build(window, cx, WindowMode::Restored { path, tabs })
    }

    /// Open another window with its own tabs, sharing config on disk.
    fn open_new_window(&mut self, cx: &mut Context<Self>) {
        let primary_geometry = session::load_with_bounds(&session::default_path()).1;
        let primary_bounds = saved_window_bounds(primary_geometry.as_ref()).unwrap_or_else(|| {
            WindowBounds::Windowed(Bounds::centered(None, size(px(900.0), px(560.0)), cx))
        });
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(primary_bounds),
                window_background: WindowBackgroundAppearance::Opaque,
                window_decorations: Some(WindowDecorations::Client),
                app_id: Some("aspi-k".to_string()),
                icon: app_icon(),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| TerminalApp::new_window(window, cx)),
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

    fn build(window: &mut Window, cx: &mut Context<Self>, mode: WindowMode) -> Self {
        let config_path = aspi_k_config::default_path();
        let (config, config_error) = match aspi_k_config::load(&config_path) {
            Ok(config) => (config, None),
            Err(err) => {
                eprintln!("aspi-k: config error, using defaults: {err}");
                (Config::default(), Some(format!("Config error: {err}")))
            }
        };
        let system_dark = appearance_is_dark(window.appearance());
        let palette = aspi_k_config::resolve_theme_with_appearance(&config, system_dark)
            .unwrap_or_else(|err| {
                eprintln!("aspi-k: theme error, using one-dark: {err}");
                Palette::one_dark()
            });
        let appearance_sub = Some(cx.observe_window_appearance(window, |app, window, cx| {
            let dark = appearance_is_dark(window.appearance());
            if app.system_dark == dark {
                return;
            }
            app.system_dark = dark;
            if app.config.theme.follow_system {
                app.apply_live(cx);
            }
        }));
        let config_mtime = aspi_k_config::modified(&config_path);
        let launch = match &mode {
            WindowMode::Primary => LAUNCH_OPTIONS.get().cloned(),
            WindowMode::NewWindow | WindowMode::Restored { .. } => None,
        }
        .filter(LaunchOptions::is_active);
        let (session_path, persist_session, mut restored, mut restored_from) = match mode {
            WindowMode::Primary => (session::default_path(), true, Vec::new(), "last session"),
            WindowMode::NewWindow => (session::next_window_path(), false, Vec::new(), "new window"),
            WindowMode::Restored { path, tabs } => (path, false, tabs, "window session"),
        };
        let mut active_workspace: Option<String> = None;
        if persist_session && launch.is_none() {
            let workspaces = session::load_workspace_store();
            let mut loaded_workspace = false;
            if let Some(name) = config.default_workspace.clone()
                && let Some((_, nodes)) = workspaces.iter().find(|(existing, _)| existing == &name)
            {
                restored = nodes.clone();
                restored_from = "default workspace";
                active_workspace = Some(name);
                loaded_workspace = true;
            }
            if !loaded_workspace {
                let (nodes, _, stored_workspace) =
                    session::load_with_bounds_and_workspace(&session::default_path());
                restored = nodes;
                active_workspace = stored_workspace
                    .filter(|name| workspaces.iter().any(|(existing, _)| existing == name));
            }
        }
        let tabs: Vec<Tab> = if let Some(launch) = &launch {
            vec![Tab::new_with_launch(&palette, &config, launch)]
        } else if restored.is_empty() {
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
        let compiled_triggers = Arc::new(compile_triggers(&config.triggers));
        let auto_update_due = if persist_session
            && config.auto_update_check
            && !update_auto_check_disabled_by_env()
            && update_asset_name().is_some()
            && update_check_is_due(
                unix_now_secs(),
                read_update_check_stamp(&update_check_stamp_path()),
                UPDATE_CHECK_INTERVAL_SECS,
            ) {
            Some(Instant::now() + AUTO_UPDATE_START_DELAY)
        } else {
            None
        };
        let mut app = Self {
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
            tab_menu: None,
            settings_open: false,
            settings_page: SettingsPage::General,
            config_error,
            notice: None,
            cloud_sync_state: cloud_sync::load_state(),
            cloud_sync_job: None,
            cloud_sync_local_id: None,
            cloud_sync_error: None,
            cloud_sync_login_job: None,
            cloud_sync_login_modal: None,
            cloud_review: None,
            cloud_sync_check_due: None,
            quit_after_push: false,
            close_review: None,
            update_job: None,
            pending_update: None,
            dismissed_update_tag: None,
            auto_update_due,
            transfer_rx: None,
            ssh_test_rx: None,
            progress_reporter: ProgressReporter::new(),
            tunnels: Vec::new(),
            form: None,
            key_capture: None,
            commands: None,
            last_session: None,
            active_workspace,
            last_workspace: None,
            session_path,
            persist_session,
            window_bg_mode: 0,
            window_geometry: None,
            last_geometry: None,
            last_input: Instant::now(),
            closed_tabs: Vec::new(),
            search_history: Vec::new(),
            keys,
            compiled_triggers,
            broadcast: false,
            scrollbar_drag: false,
            tab_drag: None,
            tab_dragged: false,
            workspace_prompt: None,
            profile_prompt: None,
            rename_tab_prompt: None,
            rename_workspace_prompt: None,
            config_io_prompt: None,
            confirm: None,
            font_picker: None,
            divider_drag: None,
            hints: None,
            copy_mode: None,
            sync_hold_since: None,
            focus_subs: Vec::new(),
            system_dark,
            _appearance_sub: appearance_sub,
        };

        if app.persist_session && app.cloud_sync_state.configured() {
            app.cloud_sync_check_due = Some(Instant::now() + std::time::Duration::from_secs(2));
        }
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_window, cx| {
            let mut allow = true;
            let _ = weak.update(cx, |app, cx| {
                if !app.persist_session || app.close_review.is_some() {
                    if app.close_review.is_some() {
                        allow = false;
                    }
                    return;
                }
                if let Some(ui) = app.prepare_close_review() {
                    app.close_review = Some(ui);
                    cx.notify();
                    allow = false;
                }
            });
            allow
        });
        Self::spawn_poll_task(cx);
        app
    }

    /// Persist this window's session and, for the primary window, the active
    /// named workspace's latest live state.
    fn save_session(&mut self) {
        let nodes: Vec<session::SessionNode> = self.tabs.iter().map(Tab::session_node).collect();
        let text = session::encode_with_bounds_and_workspace(
            &nodes,
            self.window_geometry.as_ref(),
            self.active_workspace.as_deref(),
        );
        if self.last_session.as_deref() != Some(text.as_str())
            || self.last_geometry != self.window_geometry
        {
            match session::save_with_bounds_and_workspace(
                &self.session_path,
                &nodes,
                self.window_geometry.as_ref(),
                self.active_workspace.as_deref(),
            ) {
                Ok(()) => {
                    self.last_session = Some(text);
                    self.last_geometry = self.window_geometry;
                }
                Err(err) => eprintln!("aspi-k: could not save session: {err}"),
            }
        }
        if self.persist_session {
            self.save_active_workspace(&nodes);
        }
    }

    /// Write the active named workspace entry, preserving all other workspaces.
    fn save_active_workspace(&mut self, nodes: &[session::SessionNode]) {
        let Some(name) = self.active_workspace.clone() else {
            return;
        };
        let encoded = session::encode(nodes);
        if self
            .last_workspace
            .as_ref()
            .is_some_and(|(saved_name, saved)| saved_name == &name && saved == &encoded)
        {
            return;
        }
        let mut workspaces = session::load_workspace_store();
        if let Some(entry) = workspaces
            .iter_mut()
            .find(|(existing, _)| existing == &name)
        {
            entry.1 = nodes.to_vec();
        } else {
            workspaces.push((name.clone(), nodes.to_vec()));
        }
        match session::save_workspace_store(&workspaces) {
            Ok(()) => self.last_workspace = Some((name, encoded)),
            Err(err) => eprintln!("aspi-k: could not save workspace {name:?}: {err}"),
        }
    }

    /// Persist every pane's scrollback under the config directory.
    fn save_scrollbacks(&self) {
        if !self.config.persist_scrollback {
            return;
        }
        for tab in &self.tabs {
            for pane in tab.panes.values() {
                pane.save_scrollback(self.palette);
            }
        }
    }

    /// Panes currently owned by this window, for orphan scrollback cleanup.
    fn pane_ids(&self) -> Vec<String> {
        self.tabs
            .iter()
            .flat_map(|tab| tab.panes.values().map(|pane| pane.session_id.clone()))
            .collect()
    }

    /// Close all PTYs cleanly; used on app quit and secondary-window close.
    fn shutdown_all_panes(&mut self) {
        for tab in &mut self.tabs {
            for pane in tab.panes.values_mut() {
                pane.shutdown_gracefully();
            }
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

    fn write_input(&mut self, bytes: &[u8]) {
        if self.broadcast {
            if let Some(tab) = self.tabs.get_mut(self.active) {
                for pane in tab.panes.values_mut() {
                    pane.write(bytes);
                }
            }
        } else {
            self.active_mut().write(bytes);
        }
    }

    fn write_text_input(&mut self, text: &str) {
        if self.broadcast {
            if let Some(tab) = self.tabs.get_mut(self.active) {
                for pane in tab.panes.values_mut() {
                    let prepared = pane.term.prepare_paste(text);
                    pane.write(prepared.as_bytes());
                }
            }
        } else {
            let prepared = self.active().term.prepare_paste(text);
            self.active_mut().write(prepared.as_bytes());
        }
    }

    fn toggle_broadcast(&mut self, cx: &mut Context<Self>) {
        self.broadcast = !self.broadcast;
        self.notice = Some(if self.broadcast {
            "Broadcast input ON — typing goes to all panes in this tab".to_string()
        } else {
            "Broadcast input OFF".to_string()
        });
        if stats_enabled() {
            eprintln!("aspi-k broadcast: {}", self.broadcast);
        }
        cx.notify();
    }

    fn apply_layout_preset(&mut self, preset: split::LayoutPreset, cx: &mut Context<Self>) {
        let palette = self.palette;
        let config = self.config.clone();
        let applied = {
            let tab = self.active_tab_mut();
            if preset == split::LayoutPreset::MainStack && tab.tree.len() == 1 {
                let original = tab.focused;
                let profile = tab.pane(original).profile.clone();
                if let Some(new_id) = tab.tree.split(original, split::Direction::Horizontal) {
                    tab.panes
                        .insert(new_id, Pane::spawn(&palette, &config, profile.as_deref()));
                    tab.focused = original;
                }
            }
            let applied = tab.tree.arrange(preset);
            if applied {
                tab.maximized = None;
            }
            applied
        };
        if applied {
            if stats_enabled() {
                eprintln!("aspi-k pane arrangement: {}", preset.label());
            }
            self.notice = Some(format!("Applied pane arrangement: {}", preset.label()));
        } else {
            self.notice = Some(format!(
                "Pane arrangement {} needs at least two panes",
                preset.label()
            ));
        }
        cx.notify();
    }

    /// One task drives everything for every tab: drain, resize, blink.
    fn spawn_poll_task(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut ticks: u64 = 0;
            let mut last_activity = Instant::now();
            let mut last_session_save = Instant::now();
            loop {
                let interval = poll_interval(last_activity.elapsed());
                if interval == POLL_ACTIVE_INTERVAL {
                    cx.background_executor().timer(interval).await;
                } else {
                    // Idle: sleep until output/input/IPC wakes us, or the slow
                    // housekeeping timer fires (blink/config/session).
                    let timer = cx.background_executor().timer(interval);
                    let mut timer = std::pin::pin!(timer);
                    let mut wake = std::pin::pin!(POLL_WAKE.wait());
                    std::future::poll_fn(|task_cx| {
                        if wake.as_mut().poll(task_cx).is_ready() {
                            return std::task::Poll::Ready(());
                        }
                        match timer.as_mut().poll(task_cx) {
                            std::task::Poll::Ready(()) => std::task::Poll::Ready(()),
                            std::task::Poll::Pending => std::task::Poll::Pending,
                        }
                    })
                    .await;
                }
                ticks += 1;
                let save_session = last_session_save.elapsed() >= SESSION_INTERVAL;
                if save_session {
                    last_session_save = Instant::now();
                }

                if TOGGLE_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    cx.update(|cx| {
                        let handles: Vec<_> = cx
                            .windows()
                            .into_iter()
                            .filter_map(|handle| handle.downcast::<TerminalApp>())
                            .collect();
                        if let Some(handle) = handles.first().copied() {
                            let _ = handle.update(cx, |_app, window, _cx| {
                                if window.is_window_active() {
                                    window.minimize_window();
                                } else {
                                    window.activate_window();
                                }
                            });
                        }
                    });
                }

                if ATTENTION_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    cx.update(|cx| {
                        let handles: Vec<_> = cx
                            .windows()
                            .into_iter()
                            .filter_map(|handle| handle.downcast::<TerminalApp>())
                            .collect();
                        if let Some(handle) = handles.first().copied() {
                            let _ = handle.update(cx, |_app, window, _cx| {
                                if !window.is_window_active() {
                                    window.request_attention();
                                }
                            });
                        }
                    });
                }
                if CLOSE_WINDOW_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    cx.update(|cx| {
                        let handles: Vec<_> = cx
                            .windows()
                            .into_iter()
                            .filter_map(|handle| handle.downcast::<TerminalApp>())
                            .collect();
                        if let Some(handle) = handles.first().copied() {
                            let _ = handle.update(cx, |view, window, cx| {
                                view.request_close(window, cx);
                            });
                        }
                    });
                }

                let outcome = this.update(cx, |app, cx| {
                    let palette = app.palette;
                    let triggers = Arc::clone(&app.compiled_triggers);
                    let audible_bell = app.config.audible_bell;
                    let mut changed = app.poll_cloud_login(cx);
                    changed |= app.poll_cloud_sync(cx);
                    changed |= app.poll_updates();
                    changed |= app.poll_transfer();
                    changed |= app.poll_ssh_test();
                    if app.auto_update_due.is_some_and(|due| Instant::now() >= due) {
                        app.auto_update_due = None;
                        let enabled =
                            app.config.auto_update_check && !update_auto_check_disabled_by_env();
                        let still_due = update_check_is_due(
                            unix_now_secs(),
                            read_update_check_stamp(&update_check_stamp_path()),
                            UPDATE_CHECK_INTERVAL_SECS,
                        );
                        if enabled
                            && still_due
                            && app.update_job.is_none()
                            && app.pending_update.is_none()
                        {
                            app.start_update_check(true, cx);
                            changed = true;
                        }
                    }
                    if app
                        .cloud_sync_check_due
                        .is_some_and(|due| Instant::now() >= due)
                    {
                        app.cloud_sync_check_due = None;
                        if app.cloud_sync_state.configured()
                            && app.cloud_sync_job.is_none()
                            && app.cloud_review.is_none()
                        {
                            app.start_cloud_check(cx, true);
                            changed = true;
                        }
                    }
                    changed |= app.handle_ipc_commands(cx);
                    changed |= app.poll_tunnels();
                    let mut any_alive = false;
                    let mut pty_activity = false;
                    for tab in &mut app.tabs {
                        for pane in tab.panes.values_mut() {
                            let (alive, dirty, trigger_events) = pane.drain(&palette, &triggers);
                            any_alive |= alive;
                            pty_activity |= dirty;
                            changed |= dirty;
                            for event in trigger_events {
                                changed = true;
                                match event.action {
                                    TriggerAction::Notify => {
                                        send_desktop_notification(&event.title, &event.body);
                                    }
                                    TriggerAction::Bell => {
                                        pane.bell = true;
                                        if audible_bell {
                                            play_audible_bell();
                                        }
                                        ATTENTION_REQUESTED
                                            .store(true, std::sync::atomic::Ordering::SeqCst);
                                    }
                                    TriggerAction::Attention => {
                                        ATTENTION_REQUESTED
                                            .store(true, std::sync::atomic::Ordering::SeqCst);
                                    }
                                }
                            }
                            if pane.term.take_bells() > 0 {
                                pane.bell = true;
                                changed = true;
                                if app.config.audible_bell {
                                    play_audible_bell();
                                }
                                ATTENTION_REQUESTED
                                    .store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                            if pane.term.take_attention_request() {
                                changed = true;
                                ATTENTION_REQUESTED
                                    .store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                        }
                    }
                    let mut notifications = Vec::new();
                    for tab in &mut app.tabs {
                        for pane in tab.panes.values_mut() {
                            notifications.extend(pane.term.take_notifications());
                        }
                    }
                    for notification in notifications {
                        send_desktop_notification(&notification.title, &notification.body);
                    }
                    for tab in &mut app.tabs {
                        for pane in tab.panes.values_mut() {
                            changed |= pane.sync_grid(&palette);
                        }
                    }
                    let clipboard_read = app.config.clipboard_read;
                    for tab in &mut app.tabs {
                        for pane in tab.panes.values_mut() {
                            for text in pane.term.take_clipboard_stores() {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                            }
                            if pane.term.clipboard_loads_pending() {
                                let clipboard = if clipboard_read {
                                    Some(
                                        cx.read_from_clipboard()
                                            .and_then(|item| item.text())
                                            .unwrap_or_default(),
                                    )
                                } else {
                                    None
                                };
                                let replies = pane.term.take_clipboard_loads(clipboard.as_deref());
                                for reply in replies {
                                    pane.write(reply.as_bytes());
                                }
                            }
                        }
                    }
                    let active = app.active;
                    let active_progress = app
                        .tabs
                        .get(active)
                        .and_then(|tab| tab.focused().term.progress());
                    app.progress_reporter.report(active_progress.as_ref());
                    if let Some(tab) = app.tabs.get_mut(active) {
                        let focused = tab.focused;
                        if let Some(pane) = tab.panes.get_mut(&focused) {
                            changed |= pane.blink();
                        }
                    }
                    changed |= app.reload_config_if_changed(cx);
                    if save_session {
                        app.save_session();
                    }
                    let sync_active = app
                        .tabs
                        .get(app.active)
                        .is_some_and(|tab| tab.focused().term.synchronized_output());
                    if sync_active {
                        if let Some(since) = app.sync_hold_since {
                            if since.elapsed() >= Duration::from_millis(120) {
                                cx.notify();
                                app.sync_hold_since = Some(Instant::now());
                            }
                        } else if changed {
                            app.sync_hold_since = Some(Instant::now());
                        }
                    } else {
                        app.sync_hold_since = None;
                        if changed {
                            cx.notify();
                        }
                    }
                    let recent_input = app.last_input.elapsed() < POLL_INPUT_WINDOW;
                    (any_alive, pty_activity || recent_input)
                });

                match outcome {
                    Ok((true, activity)) => {
                        if activity {
                            last_activity = Instant::now();
                        }
                    }
                    Ok((false, _)) => {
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

    /// Apply an already-parsed config (shared by hot reload and manual reload).
    fn apply_config(&mut self, config: Config, cx: &mut Context<Self>) {
        let palette = match aspi_k_config::resolve_theme_with_appearance(&config, self.system_dark)
        {
            Ok(palette) => palette,
            Err(err) => {
                eprintln!("aspi-k: theme error, keeping the current palette: {err}");
                self.palette
            }
        };
        self.palette = palette;
        self.config = config;
        self.config_error = None;
        self.keys = aspi_k_config::resolve_keys(&self.config);
        self.rebuild_triggers();
        let palette = self.palette;
        let min_contrast = self.config.font.minimum_contrast;
        for tab in &mut self.tabs {
            for pane in tab.panes.values_mut() {
                pane.refresh_full(&palette, min_contrast);
            }
        }
        if stats_enabled() {
            eprintln!("aspi-k: config reloaded");
        }
        cx.notify();
    }

    fn open_config_io_prompt(&mut self, kind: ConfigIoKind, cx: &mut Context<Self>) {
        self.config_io_prompt = Some(ConfigIoPrompt {
            kind,
            value: String::new(),
            error: None,
        });
        cx.notify();
    }

    fn confirm_accept(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.confirm.take() else {
            return;
        };
        match prompt.action {
            ConfirmAction::ResetConfig => {
                self.apply_config(Config::default(), cx);
                self.persist_config();
                if stats_enabled() {
                    eprintln!("aspi-k config: reset to defaults");
                }
            }
            ConfirmAction::OverwriteWorkspace(name) => {
                self.save_workspace_named(&name, cx);
            }
            ConfirmAction::CloudPush => self.start_cloud_push(cx, false),
            ConfirmAction::CloudPushForce => self.start_cloud_push(cx, true),
            ConfirmAction::CloudSignOut => self.sign_out_github(cx),
            ConfirmAction::Paste(text) => {
                self.paste_text_now(&text, cx);
            }
            ConfirmAction::CloseTab(index) => {
                self.close_tab_force(index, cx);
            }
            ConfirmAction::ClosePane { tab, pane } => {
                if let Some(tab_ref) = self.tabs.get_mut(tab)
                    && tab_ref.panes.contains_key(&pane)
                {
                    tab_ref.focus(pane);
                    self.active = tab;
                    self.close_active_pane_force(cx);
                }
            }
            ConfirmAction::CloseWindow => {
                CLOSE_WINDOW_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        cx.notify();
    }

    fn submit_config_io_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(mut prompt) = self.config_io_prompt.take() else {
            return;
        };
        let raw = prompt.value.trim().to_string();
        if raw.is_empty() {
            prompt.error = Some("Path cannot be empty".to_string());
            self.config_io_prompt = Some(prompt);
            cx.notify();
            return;
        }
        let path = std::path::PathBuf::from(expand_tilde(&raw));
        match prompt.kind {
            ConfigIoKind::Export => match aspi_k_config::save(&path, &self.config) {
                Ok(()) => {
                    if stats_enabled() {
                        eprintln!("aspi-k config: exported to {}", path.display());
                    }
                    cx.notify();
                }
                Err(err) => {
                    prompt.error = Some(err);
                    self.config_io_prompt = Some(prompt);
                    cx.notify();
                }
            },
            ConfigIoKind::Import => {
                if !path.is_file() {
                    prompt.error = Some(format!("file not found: {raw}"));
                    self.config_io_prompt = Some(prompt);
                    cx.notify();
                    return;
                }
                match aspi_k_config::load(&path) {
                    Ok(config) => {
                        if let Err(err) =
                            aspi_k_config::resolve_theme_with_appearance(&config, self.system_dark)
                        {
                            prompt.error = Some(format!("theme: {err}"));
                            self.config_io_prompt = Some(prompt);
                            cx.notify();
                            return;
                        }
                        self.apply_config(config, cx);
                        self.persist_config();
                        if stats_enabled() {
                            eprintln!("aspi-k config: imported from {}", path.display());
                        }
                    }
                    Err(err) => {
                        prompt.error = Some(err);
                        self.config_io_prompt = Some(prompt);
                        cx.notify();
                    }
                }
            }
            ConfigIoKind::WorkspacesExport => {
                let mut workspaces = session::load_workspace_store();
                if workspaces.is_empty() {
                    prompt.error = Some("no saved workspaces to export".to_string());
                    self.config_io_prompt = Some(prompt);
                    cx.notify();
                    return;
                }
                // Exported workspaces are portable snapshots: never leak local
                // pane ids or conda/venv environment state.
                session::strip_workspaces_runtime_state(&mut workspaces);
                match session::save_workspaces(&path, &workspaces) {
                    Ok(()) => {
                        if stats_enabled() {
                            eprintln!(
                                "aspi-k workspaces: exported {} to {}",
                                workspaces.len(),
                                path.display()
                            );
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        prompt.error = Some(err);
                        self.config_io_prompt = Some(prompt);
                        cx.notify();
                    }
                }
            }
            ConfigIoKind::WorkspacesImport => {
                if !path.is_file() {
                    prompt.error = Some(format!("file not found: {raw}"));
                    self.config_io_prompt = Some(prompt);
                    cx.notify();
                    return;
                }
                let mut imported = session::load_workspaces(&path);
                if imported.is_empty() {
                    prompt.error = Some("no workspaces found in file".to_string());
                    self.config_io_prompt = Some(prompt);
                    cx.notify();
                    return;
                }
                session::strip_workspaces_runtime_state(&mut imported);
                let existing = session::load_workspace_store();
                let merged = session::merge_workspaces(&existing, &imported);
                match session::save_workspace_store(&merged) {
                    Ok(()) => {
                        if stats_enabled() {
                            eprintln!(
                                "aspi-k workspaces: imported {} from {}",
                                imported.len(),
                                path.display()
                            );
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        prompt.error = Some(err);
                        self.config_io_prompt = Some(prompt);
                        cx.notify();
                    }
                }
            }
            ConfigIoKind::ProfilesExport => {
                if self.config.profiles.is_empty() {
                    prompt.error = Some("no profiles to export".to_string());
                    self.config_io_prompt = Some(prompt);
                    cx.notify();
                    return;
                }
                match aspi_k_config::export_profiles(&path, &self.config.profiles) {
                    Ok(()) => {
                        if stats_enabled() {
                            eprintln!(
                                "aspi-k profiles: exported {} to {}",
                                self.config.profiles.len(),
                                path.display()
                            );
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        prompt.error = Some(err);
                        self.config_io_prompt = Some(prompt);
                        cx.notify();
                    }
                }
            }
            ConfigIoKind::ScrollbackExport => {
                let text = self.active().term.scrollback_text();
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::write(&path, text) {
                    Ok(()) => {
                        self.notice = Some(format!("Exported scrollback to {}", path.display()));
                        cx.notify();
                    }
                    Err(err) => {
                        prompt.error = Some(format!("could not write {}: {err}", path.display()));
                        self.config_io_prompt = Some(prompt);
                        cx.notify();
                    }
                }
            }
            ConfigIoKind::ProfilesImport => {
                if !path.is_file() {
                    prompt.error = Some(format!("file not found: {raw}"));
                    self.config_io_prompt = Some(prompt);
                    cx.notify();
                    return;
                }
                match aspi_k_config::import_profiles(&path) {
                    Ok(imported) => {
                        if imported.is_empty() {
                            prompt.error = Some("no profiles found in file".to_string());
                            self.config_io_prompt = Some(prompt);
                            cx.notify();
                            return;
                        }
                        let count = imported.len();
                        for (name, profile) in imported {
                            self.config.profiles.insert(name, profile);
                        }
                        self.config.normalize();
                        self.persist_config();
                        if stats_enabled() {
                            eprintln!("aspi-k profiles: imported {count} from {}", path.display());
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        prompt.error = Some(err);
                        self.config_io_prompt = Some(prompt);
                        cx.notify();
                    }
                }
            }
        }
    }

    /// Re-read the config now (command palette / manual action).
    fn reload_config_now(&mut self, cx: &mut Context<Self>) {
        self.last_config_check = Instant::now();
        self.config_mtime = aspi_k_config::modified(&self.config_path);
        match aspi_k_config::load(&self.config_path) {
            Ok(config) => self.apply_config(config, cx),
            Err(err) => {
                eprintln!("aspi-k: config error, keeping previous settings: {err}");
                self.config_error = Some(format!("Config reload failed: {err}"));
                cx.notify();
            }
        }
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
                self.apply_config(config, cx);
                true
            }
            Err(err) => {
                eprintln!("aspi-k: config error, keeping previous settings: {err}");
                self.config_error = Some(format!("Config reload failed: {err}"));
                cx.notify();
                true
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
                let divider_id = if drag_path.is_empty() {
                    "split-divider-root".to_string()
                } else {
                    let suffix: String = drag_path
                        .iter()
                        .map(|second| if *second { '1' } else { '0' })
                        .collect();
                    format!("split-divider-{suffix}")
                };
                let divider = div()
                    .id(SharedString::from(divider_id))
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
                        .child(divider.w(px(DIVIDER_SIZE)).h_full())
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
                        .child(divider.w_full().h(px(DIVIDER_SIZE)))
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
        let Some(tree) = self.tabs.get(tab).map(|tab| &tab.tree) else {
            return;
        };
        // Measure the whole split allocation from every leaf below it. Using only
        // the first leaf's pane width/height was wrong for nested same-direction
        // splits (e.g. four columns), making the divider jump at 2x pointer speed.
        let Some(leaves) = tree.leaves_under(path) else {
            return;
        };
        let geometries: Vec<_> = leaves
            .iter()
            .filter_map(|id| self.tabs[tab].panes.get(id)?.layout.geometry())
            .collect();
        let Some(span) = divider_axis_span(&geometries, direction) else {
            return;
        };
        let start = match direction {
            split::Direction::Horizontal => f32::from(position.x),
            split::Direction::Vertical => f32::from(position.y),
        };
        if span <= 0.0 || ratio <= 0.0 {
            return;
        }
        self.divider_drag = Some(DividerDrag {
            tab,
            path: path.to_vec(),
            direction,
            start,
            start_ratio: ratio,
            span,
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
        let geometry = pane.layout.geometry();
        let hints = if focused {
            self.hints.clone().zip(geometry)
        } else {
            None
        };
        let copy_mode_active = focused && self.copy_mode.is_some();
        let pointer_cursor = pointer_cursor_for_shape(pane.term.mouse_pointer());
        let cache = pane.cache.clone();
        let rows_cache = pane.rows.clone();
        let cursor_on = pane.cursor_on;
        let highlights = self
            .search
            .as_ref()
            .map_or_else(Vec::new, |s| pane.term.visible_matches(&s.matches));

        div()
            .id(SharedString::from(format!("pane-{id}")))
            .relative()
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
                MouseButton::Middle,
                cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                    this.active_tab_mut().focus(id);
                    if this.active().term.mouse_reporting() != MouseReporting::Off {
                        return;
                    }
                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    let item = cx.read_from_primary().or_else(|| cx.read_from_clipboard());
                    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
                    let item = cx.read_from_clipboard();
                    if let Some(text) = item.and_then(|item| item.text()) {
                        this.request_paste(text, cx);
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
                    let pixel = Some((f32::from(event.position.x), f32::from(event.position.y)));
                    if let Some((row, col)) = tab.cell_at(event.position)
                        && !tab.report_mouse(row, col, 0, true, pixel)
                    {
                        if event.modifiers.control
                            && let Some(uri) = tab.term.hyperlink_at(row, col)
                        {
                            open_uri(uri);
                        } else {
                            let chars = row_chars(&tab.snapshot, row);
                            if event.click_count >= 3 {
                                let (start_col, end_col) = line_selection_span(&chars);
                                tab.term.select_range((row, start_col), (row, end_col));
                            } else if event.click_count == 2 {
                                let (start_col, end_col) = smart_selection_span(&chars, col);
                                tab.term.select_range((row, start_col), (row, end_col));
                            } else {
                                tab.term.selection_start(row, col);
                            }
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
                            tab.report_mouse(
                                row,
                                col,
                                32,
                                true,
                                Some((f32::from(event.position.x), f32::from(event.position.y))),
                            );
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
                cx.listener(move |this, event: &MouseUpEvent, _window, cx| {
                    this.scrollbar_drag = false;
                    let copy_on_select = this.config.copy_on_select;
                    let selection = {
                        let tab = this.active_mut();
                        if let Some((row, col)) = tab.cell_at(event.position)
                            && tab.report_mouse(
                                row,
                                col,
                                0,
                                false,
                                Some((f32::from(event.position.x), f32::from(event.position.y))),
                            )
                        {
                            return;
                        }
                        tab.term.selection_text()
                    };
                    if let Some(text) = selection {
                        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                        cx.write_to_primary(gpui::ClipboardItem::new_string(text.clone()));
                        if copy_on_select {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                        }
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
                    let tab = this.active_tab_mut();
                    let mouse_claimed = tab
                        .panes
                        .get(&id)
                        .is_some_and(|pane| pane.term.mouse_reporting() != MouseReporting::Off);
                    if mouse_claimed {
                        let button = if lines > 0 { 64 } else { 65 };
                        if let Some(pane) = tab.panes.get_mut(&id)
                            && let Some((row, col)) = pane.cell_at(event.position)
                        {
                            pane.report_mouse(
                                row,
                                col,
                                button,
                                true,
                                Some((f32::from(event.position.x), f32::from(event.position.y))),
                            );
                        }
                        return;
                    }
                    if scroll_pane_by(tab, id, lines, &palette) {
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
                    .element_id(format!("terminal-{id}"))
                    .on_layout(layout)
                    .with_cache(cache)
                    .with_row_cache(rows_cache)
                    .show_cursor(cursor_on)
                    .font_family(self.config.font.family.clone())
                    .font_fallbacks(self.config.font.fallbacks.clone())
                    .font_style_families(
                        self.config.font.bold_family.clone(),
                        self.config.font.italic_family.clone(),
                        self.config.font.bold_italic_family.clone(),
                    )
                    .symbol_map(aspi_k_config::parse_symbol_map(&self.config.font))
                    .font_size(px(self.config.font.size * self.zoom))
                    .ligatures(self.config.font.ligatures)
                    .font_feature_list(
                        self.config
                            .font
                            .features
                            .iter()
                            .filter_map(|spec| aspi_k_config::parse_font_feature(spec))
                            .collect(),
                    )
                    .transparent_background(self.config.window.opacity < 0.999)
                    .pointer_cursor(pointer_cursor)
                    .highlights(highlights),
            )
            .when(copy_mode_active, |pane| {
                pane.child(
                    div()
                        .absolute()
                        .bottom(px(8.0))
                        .left(px(8.0))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(4.0))
                        .bg(rgb(0x001f_3548))
                        .text_color(rgb(0x009e_d8ff))
                        .font_family(FONT)
                        .text_xs()
                        .child(
                            "COPY: h/j/k/l · 0/$ · w/b · v anchor · y copy · q keep · Esc clear",
                        ),
                )
            })
            .when_some(hints, |pane, (hints, geometry)| {
                let typed = hints.typed.clone();
                let labels: Vec<_> = hints
                    .targets
                    .iter()
                    .filter(|target| target.label.starts_with(&typed))
                    .map(|target| {
                        div()
                            .absolute()
                            .left(px(geometry.origin_x + target.start as f32 * geometry.cell_w))
                            .top(px(geometry.origin_y + target.row as f32 * geometry.cell_h))
                            .px(px(4.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .bg(rgb(0x00f5_9e0b))
                            .text_color(rgb(0x0011_1827))
                            .font_family(FONT)
                            .text_xs()
                            .child(SharedString::from(target.label.clone()))
                    })
                    .collect();
                pane.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .children(labels),
                )
            })
    }

    /// The profile picker overlay: a centred list of profiles with one highlighted.
    /// Every entry the command palette can run, in a stable order.
    fn command_items(&self) -> Vec<(String, Command)> {
        let mut items = vec![("New window".to_string(), Command::NewWindow)];
        if !self.closed_tabs.is_empty() {
            items.push(("Reopen closed tab".to_string(), Command::ReopenTab));
        }
        items.push(("Rename current tab…".to_string(), Command::RenameTab));
        items.push(("Choose font…".to_string(), Command::ChooseFont));
        items.push(("Duplicate tab".to_string(), Command::DuplicateTab));
        items.push((
            "Toggle pane maximize".to_string(),
            Command::TogglePaneMaximize,
        ));
        if self.active_tab().tree.len() > 1 {
            items.push(("Swap pane with next".to_string(), Command::SwapPaneNext));
            items.push(("Swap pane with previous".to_string(), Command::SwapPanePrev));
            items.push(("Grow pane".to_string(), Command::GrowPane));
            items.push(("Shrink pane".to_string(), Command::ShrinkPane));
            items.push(("Rotate split direction".to_string(), Command::RotateSplit));
        }
        items.extend([
            (
                "Save profile from this tab…".to_string(),
                Command::SaveProfile,
            ),
            ("Save workspace as…".to_string(), Command::SaveWorkspace),
        ]);
        for (name, tabs) in session::load_workspace_store() {
            let active = if self.active_workspace.as_deref() == Some(name.as_str()) {
                " · active"
            } else {
                ""
            };
            items.push((
                format!("Switch workspace: {name} ({} tabs){active}", tabs.len()),
                Command::LoadWorkspace(name.clone()),
            ));
            items.push((
                format!("Set default workspace: {name}"),
                Command::DefaultWorkspace(Some(name.clone())),
            ));
            items.push((
                format!("Rename workspace: {name}…"),
                Command::RenameWorkspace(name.clone()),
            ));
            items.push((
                format!("Delete workspace: {name}"),
                Command::DeleteWorkspace(name.clone()),
            ));
        }
        items.push((
            "Set default workspace: last session".to_string(),
            Command::DefaultWorkspace(None),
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
        items.push((
            format!(
                "Follow system light/dark theme: {}",
                if self.config.theme.follow_system {
                    "on"
                } else {
                    "off"
                }
            ),
            Command::ToggleFollowSystemTheme,
        ));
        if let Some(command) = self.active().term.last_command().cloned() {
            if !command.command.is_empty() {
                items.push(("Copy last command".to_string(), Command::CopyLastCmd));
            }
            let output = self.active().term.command_output(&command);
            if !output.is_empty() {
                items.push((
                    "Copy last command output".to_string(),
                    Command::CopyLastOutput,
                ));
            }
            items.push((
                "Scroll to last command output".to_string(),
                Command::ScrollToLastCommandOutput,
            ));
        }
        items.push(("Minimize window".to_string(), Command::WindowMinimize));
        items.push(("Maximize / restore window".to_string(), Command::WindowZoom));
        items.push(("Toggle fullscreen".to_string(), Command::WindowFullscreen));
        items.push(("Select all".to_string(), Command::SelectAll));
        items.push(("Copy visible screen".to_string(), Command::CopyScreen));
        items.push(("Reset terminal".to_string(), Command::ResetTerminal));
        items.push(("Clear scrollback".to_string(), Command::ClearScrollback));
        items.push(("Export configuration…".to_string(), Command::ExportConfig));
        items.push(("Import configuration…".to_string(), Command::ImportConfig));
        items.push(("Export workspaces…".to_string(), Command::ExportWorkspaces));
        items.push(("Import workspaces…".to_string(), Command::ImportWorkspaces));
        items.push(("Export profiles…".to_string(), Command::ExportProfiles));
        items.push(("Import profiles…".to_string(), Command::ImportProfiles));
        items.push(("Open config folder".to_string(), Command::OpenConfigFolder));
        items.push(("Copy config path".to_string(), Command::CopyConfigPath));
        items.push((
            "Open workspaces folder".to_string(),
            Command::OpenWorkspacesFolder,
        ));
        items.push((
            "Copy workspaces path".to_string(),
            Command::CopyWorkspacesPath,
        ));
        items.push((
            "Open session folder".to_string(),
            Command::OpenSessionFolder,
        ));
        items.push(("Copy session path".to_string(), Command::CopySessionPath));
        items.push(("Copy current line".to_string(), Command::CopyCurrentLine));
        items.push((
            "Export scrollback to file…".to_string(),
            Command::ExportScrollback,
        ));
        items.push((
            if self.active().log_file.is_some() {
                "Stop session logging".to_string()
            } else {
                "Start session logging".to_string()
            },
            Command::ToggleLogging,
        ));
        items.push((
            "Install shell integration scripts".to_string(),
            Command::InstallShellIntegration,
        ));
        items.push((
            "Install desktop entry and icons".to_string(),
            Command::InstallDesktopEntry,
        ));
        for name in aspi_k_config::profile_names(&self.config) {
            if let Some(profile) = self.config.profiles.get(&name)
                && ssh_tunnel_args(profile).is_some()
            {
                items.push((
                    format!("Start SSH tunnels: {name}"),
                    Command::StartTunnels(name),
                ));
            }
        }
        for name in aspi_k_config::profile_names(&self.config) {
            if let Some(profile) = self.config.profiles.get(&name)
                && profile.is_ssh()
            {
                items.push((
                    format!("Test SSH connection: {name}"),
                    Command::TestSsh(name),
                ));
            }
        }
        if !self.tunnels.is_empty() {
            items.push((
                format!("Stop SSH tunnels ({})", self.tunnels.len()),
                Command::StopTunnels,
            ));
        }
        items.push((
            "Check for updates (GitHub)".to_string(),
            Command::CheckUpdates,
        ));
        items.push(("Set global hotkey…".to_string(), Command::SetHotkey));
        items.push(("Open link/path hints".to_string(), Command::LinkHints));
        items.push(("Keyboard copy mode".to_string(), Command::CopyMode));
        items.push((
            "Select last command output".to_string(),
            Command::SelectLastOutput,
        ));
        items.push(("Jump to previous prompt".to_string(), Command::PromptUp));
        items.push(("Jump to next prompt".to_string(), Command::PromptDown));
        items.push((
            "Cycle tab bar position (top/bottom/hidden)".to_string(),
            Command::CycleTabBarPosition,
        ));
        items.push(("Edit tab bar colors…".to_string(), Command::EditTabColors));
        items.push(("Edit output triggers…".to_string(), Command::EditTriggers));
        items.push((
            format!(
                "Broadcast input to all panes in tab: {}",
                if self.broadcast { "on" } else { "off" }
            ),
            Command::ToggleBroadcast,
        ));
        for preset in split::LayoutPreset::all() {
            items.push((
                format!("Arrange panes: {}", preset.label()),
                Command::ApplyLayoutPreset(preset),
            ));
        }
        if let Some(update) = &self.pending_update {
            items.push((
                format!("Install update: {}", update.tag),
                Command::InstallUpdate,
            ));
        }
        let pane_profile =
            aspi_k_config::profile_named(&self.config, self.active().profile.as_deref());
        if pane_profile.is_ssh() {
            items.push((
                "Remote transfer: download file…".to_string(),
                Command::SftpDownload,
            ));
            items.push((
                "Remote transfer: upload file…".to_string(),
                Command::SftpUpload,
            ));
        }
        items.push((
            "Reset configuration to defaults…".to_string(),
            Command::ResetConfig,
        ));
        items.push(("Reload configuration".to_string(), Command::ReloadConfig));
        items.push(("Open config file".to_string(), Command::OpenConfigFile));
        items.push(("Clear selection".to_string(), Command::ClearSelection));
        items.push(("Open settings".to_string(), Command::Settings));
        for (page, label) in [
            (SettingsPage::General, "General"),
            (SettingsPage::Workspaces, "Workspaces"),
            (SettingsPage::CloudSync, "Cloud Sync"),
            (SettingsPage::Appearance, "Appearance"),
            (SettingsPage::Profiles, "Profiles"),
            (SettingsPage::Keys, "Keys"),
        ] {
            items.push((
                format!("Open settings: {label}"),
                Command::OpenSettingsPage(page),
            ));
        }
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

    fn run_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            Command::ReopenTab => self.reopen_closed_tab(cx),
            Command::RenameTab => {
                let index = self.active;
                self.open_rename_tab_prompt(index, cx);
            }
            Command::ChooseFont => self.open_font_picker(cx),
            Command::DuplicateTab => self.duplicate_tab(cx),
            Command::TogglePaneMaximize => {
                self.active_tab_mut().toggle_maximize();
                cx.notify();
            }
            Command::SwapPaneNext => self.swap_focused_pane(true, cx),
            Command::SwapPanePrev => self.swap_focused_pane(false, cx),
            Command::GrowPane => self.resize_focused_pane(0.05, cx),
            Command::ShrinkPane => self.resize_focused_pane(-0.05, cx),
            Command::RotateSplit => self.rotate_focused_split(cx),
            Command::ClearScrollback => self.clear_scrollback(cx),
            Command::SelectAll => self.select_all(cx),
            Command::ResetTerminal => self.reset_terminal(cx),
            Command::CopyScreen => self.copy_screen(cx),
            Command::ClearSelection => self.clear_selection(cx),
            Command::OpenSettingsPage(page) => {
                self.settings_open = true;
                self.select_settings_page(page, cx);
            }
            Command::CopyLastCmd => {
                if let Some(command) = self.active().term.last_command().cloned()
                    && !command.command.is_empty()
                {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(command.command));
                }
                cx.notify();
            }
            Command::CopyLastOutput => {
                if let Some(command) = self.active().term.last_command().cloned() {
                    let output = self.active().term.command_output(&command);
                    if !output.is_empty() {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(output));
                    }
                }
                cx.notify();
            }
            Command::ScrollToLastCommandOutput => {
                if let Some(command) = self.active().term.last_command().cloned() {
                    let history = self.active().term.history_size() as i32;
                    let palette = self.palette;
                    let tab = self.active_mut();
                    tab.term.scroll_to_line(command.output_start - history);
                    tab.refresh(&palette);
                }
                cx.notify();
            }
            Command::SaveProfile => {
                self.profile_prompt = Some(String::new());
                cx.notify();
            }
            Command::SaveWorkspace => {
                self.workspace_prompt = Some(String::new());
                cx.notify();
            }
            Command::LoadWorkspace(name) => self.apply_workspace(&name, cx),
            Command::DefaultWorkspace(name) => {
                self.config.default_workspace = name;
                self.persist_config();
                cx.notify();
            }
            Command::RenameWorkspace(name) => {
                self.rename_workspace_prompt = Some((name.clone(), name));
                self.commands = None;
                cx.notify();
            }
            Command::DeleteWorkspace(name) => {
                self.delete_workspace(&name, cx);
            }
            Command::ReloadConfig => self.reload_config_now(cx),
            Command::OpenConfigFile => {
                open_external(&self.config_path.display().to_string());
                cx.notify();
            }
            Command::ExportConfig => {
                self.config_io_prompt = Some(ConfigIoPrompt {
                    kind: ConfigIoKind::Export,
                    value: String::new(),
                    error: None,
                });
                cx.notify();
            }
            Command::ImportConfig => {
                self.config_io_prompt = Some(ConfigIoPrompt {
                    kind: ConfigIoKind::Import,
                    value: String::new(),
                    error: None,
                });
                cx.notify();
            }
            Command::ExportWorkspaces => {
                self.open_config_io_prompt(ConfigIoKind::WorkspacesExport, cx);
            }
            Command::ImportWorkspaces => {
                self.open_config_io_prompt(ConfigIoKind::WorkspacesImport, cx);
            }
            Command::ExportProfiles => {
                self.open_config_io_prompt(ConfigIoKind::ProfilesExport, cx);
            }
            Command::ImportProfiles => {
                self.open_config_io_prompt(ConfigIoKind::ProfilesImport, cx);
            }
            Command::OpenConfigFolder => {
                if let Some(parent) = self.config_path.parent() {
                    open_external(&parent.display().to_string());
                }
                cx.notify();
            }
            Command::CopyConfigPath => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                    self.config_path.display().to_string(),
                ));
                cx.notify();
            }
            Command::OpenWorkspacesFolder => {
                let workspaces = session::workspaces_path();
                if let Some(parent) = workspaces.parent() {
                    open_external(&parent.display().to_string());
                }
                cx.notify();
            }
            Command::CopyWorkspacesPath => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                    session::workspaces_path().display().to_string(),
                ));
                cx.notify();
            }
            Command::OpenSessionFolder => {
                let session = session::default_path();
                if let Some(parent) = session.parent() {
                    open_external(&parent.display().to_string());
                }
                cx.notify();
            }
            Command::CopySessionPath => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                    session::default_path().display().to_string(),
                ));
                cx.notify();
            }
            Command::CopyCurrentLine => self.copy_current_line(cx),
            Command::InstallShellIntegration => self.install_shell_integration(cx),
            Command::InstallDesktopEntry => self.install_desktop_entry(cx),
            Command::StartTunnels(name) => self.start_tunnels(&name, cx),
            Command::StopTunnels => self.stop_tunnels(cx),
            Command::TestSsh(name) => self.test_ssh_profile(&name, cx),
            Command::CheckUpdates => {
                // Show the Settings banner so progress/results are visible even
                // when invoked from the command palette.
                self.settings_open = true;
                self.settings_page = SettingsPage::General;
                self.check_updates(cx);
            }
            Command::InstallUpdate => self.install_update(cx),
            Command::SftpDownload => self.open_transfer_form(false, cx),
            Command::SftpUpload => self.open_transfer_form(true, cx),
            Command::SetHotkey => self.open_hotkey_form(cx),
            Command::LinkHints => self.open_hints(cx),
            Command::CopyMode => self.open_copy_mode(cx),
            Command::SelectLastOutput => self.select_last_output(cx),
            Command::PromptUp => self.jump_prompt(false, cx),
            Command::PromptDown => self.jump_prompt(true, cx),
            Command::CycleTabBarPosition => self.cycle_tab_position(cx),
            Command::EditTabColors => self.open_tab_colors_form(cx),
            Command::EditTriggers => self.open_triggers_form(cx),
            Command::ToggleBroadcast => self.toggle_broadcast(cx),
            Command::ApplyLayoutPreset(preset) => self.apply_layout_preset(preset, cx),
            Command::ToggleLogging => self.toggle_logging(cx),
            Command::ExportScrollback => {
                self.open_config_io_prompt(ConfigIoKind::ScrollbackExport, cx);
            }
            Command::ResetConfig => {
                self.confirm = Some(ConfirmPrompt {
                    action: ConfirmAction::ResetConfig,
                    message: "Reset configuration to defaults? This clears profiles, key overrides, theme/font/window settings and writes config.toml.".to_string(),
                });
                cx.notify();
            }
            Command::WindowMinimize => {
                window.minimize_window();
                cx.notify();
            }
            Command::WindowZoom => {
                window.zoom_window();
                cx.notify();
            }
            Command::WindowFullscreen => {
                window.toggle_fullscreen();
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
            Command::ClosePane => self.close_active_pane(cx),
            Command::Theme(name) => {
                self.config.theme.name = name;
                self.config.theme.follow_system = false;
                self.persist_config();
                self.apply_live(cx);
            }
            Command::ToggleFollowSystemTheme => self.toggle_follow_system_theme(cx),
            Command::Settings => {
                self.settings_open = true;
                self.select_settings_page(self.settings_page, cx);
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
                    .role(Role::ListBoxOption)
                    .aria_label(label.clone())
                    .aria_selected(index == selected)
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
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        if let Some(state) = &mut this.commands {
                            state.selected = index;
                        }
                        this.run_command(window, cx);
                    }))
                    .child(SharedString::from(label.clone()))
            })
            .collect();

        div()
            .id("command-palette")
            .role(Role::ListBox)
            .aria_label("Command palette")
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
        match aspi_k_config::resolve_theme_with_appearance(&self.config, self.system_dark) {
            Ok(palette) => {
                let _old = std::mem::replace(&mut self.palette, palette);
                let palette = self.palette;
                let min_contrast = self.config.font.minimum_contrast;
                for tab in &mut self.tabs {
                    for pane in tab.panes.values_mut() {
                        pane.refresh_full(&palette, min_contrast);
                    }
                }
            }
            Err(err) => {
                eprintln!("aspi-k: theme error: {err}");
                self.config_error = Some(format!("Theme error: {err}"));
            }
        }
        cx.notify();
    }

    /// Write the current settings back to `config.toml` and remember the new
    /// mtime so hot reload does not fire for our own write.
    fn rebuild_triggers(&mut self) {
        self.compiled_triggers = Arc::new(compile_triggers(&self.config.triggers));
    }

    fn persist_config(&mut self) {
        match aspi_k_config::save(&self.config_path, &self.config) {
            Ok(()) => {
                self.config_mtime = aspi_k_config::modified(&self.config_path);
                self.config_error = None;
            }
            Err(err) => {
                eprintln!("aspi-k: could not save settings: {err}");
                self.config_error = Some(format!("Could not save config: {err}"));
            }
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
        self.config.theme.follow_system = false;
        self.persist_config();
        self.apply_live(cx);
    }

    fn toggle_follow_system_theme(&mut self, cx: &mut Context<Self>) {
        self.config.theme.follow_system = !self.config.theme.follow_system;
        self.persist_config();
        self.apply_live(cx);
    }

    fn step_font(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.config.font.size = (self.config.font.size + delta).clamp(6.0, 72.0);
        self.persist_config();
        self.apply_live(cx);
    }

    fn workspace_names(&self) -> Vec<String> {
        session::load_workspace_store()
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }

    fn step_workspace(&mut self, delta: isize, cx: &mut Context<Self>) {
        let names = self.workspace_names();
        let count = (names.len() as isize + 1).max(1);
        let current = self
            .config
            .default_workspace
            .as_deref()
            .and_then(|name| names.iter().position(|n| n == name))
            .map_or(0, |index| index as isize + 1);
        let next = (current + delta).rem_euclid(count);
        self.config.default_workspace = if next == 0 {
            None
        } else {
            names.get(next as usize - 1).cloned()
        };
        self.persist_config();
        cx.notify();
    }

    fn save_workspace_named(&mut self, name: &str, cx: &mut Context<Self>) {
        // Persist scrollback before snapshotting the panes into the workspace.
        self.save_scrollbacks();
        let nodes: Vec<session::SessionNode> = self.tabs.iter().map(Tab::session_node).collect();
        let encoded = session::encode(&nodes);
        let mut workspaces = session::load_workspace_store();
        if let Some(entry) = workspaces.iter_mut().find(|(existing, _)| existing == name) {
            entry.1 = nodes;
        } else {
            workspaces.push((name.to_string(), nodes));
        }
        match session::save_workspace_store(&workspaces) {
            Ok(()) => {
                if self.active_workspace.as_deref() == Some(name) {
                    self.last_workspace = Some((name.to_string(), encoded));
                }
                if stats_enabled() {
                    eprintln!(
                        "aspi-k workspace: saved {name:?} ({} tabs)",
                        self.tabs.len()
                    );
                }
            }
            Err(err) => eprintln!("aspi-k: could not save workspace: {err}"),
        }
        cx.notify();
    }

    fn apply_workspace(&mut self, name: &str, cx: &mut Context<Self>) {
        let available = session::load_workspace_store()
            .into_iter()
            .find(|(existing, _)| existing == name);
        let Some((_, available_nodes)) = available else {
            eprintln!("aspi-k: workspace {name:?} not found");
            return;
        };
        if available_nodes.is_empty() {
            return;
        }
        // Flush and save the outgoing panes before reusing their pane ids for
        // the restored workspace (history/scrollback/environment). Reload the
        // target afterwards so reloading the active workspace captures changes
        // made since the last periodic auto-save.
        let current_nodes: Vec<session::SessionNode> =
            self.tabs.iter().map(Tab::session_node).collect();
        if self.persist_session {
            self.save_active_workspace(&current_nodes);
        }
        self.save_scrollbacks();
        self.shutdown_all_panes();
        let nodes = session::load_workspace_store()
            .into_iter()
            .find(|(existing, _)| existing == name)
            .map(|(_, nodes)| nodes)
            .unwrap_or(available_nodes);
        self.active_workspace = Some(name.to_string());
        self.last_workspace = None;
        self.tabs = nodes
            .iter()
            .map(|node| Tab::from_session(&self.palette, &self.config, node))
            .collect();
        self.active = 0;
        self.last_session = None;
        self.save_session();
        if stats_enabled() {
            eprintln!(
                "aspi-k workspace: applied {name:?} ({} tabs)",
                self.tabs.len()
            );
        }
        cx.notify();
    }

    fn save_profile_named(&mut self, name: &str, cx: &mut Context<Self>) {
        let pane = self.active_tab().focused();
        let shell = pane.shell.clone();
        let ssh = pane.ssh_target.clone();
        let serial = pane.serial_device.clone();
        let tcp = pane.tcp_target.clone();
        let is_remote = ssh.is_some() || serial.is_some() || tcp.is_some();
        let profile = aspi_k_config::Profile {
            shell: if is_remote { None } else { Some(shell.clone()) },
            ssh,
            remote_command: None,
            serial,
            tcp,
            baud: pane.serial_baud,
            forwards: Vec::new(),
            group: None,
            jump: None,
            args: Vec::new(),
            cwd: if is_remote { None } else { pane.current_cwd() },
            env: std::collections::BTreeMap::new(),
            startup_commands: Vec::new(),
        };
        let summary = profile_command_preview(&profile);
        self.config.profiles.insert(name.to_string(), profile);
        self.config.normalize();
        self.persist_config();
        if stats_enabled() {
            eprintln!("aspi-k profile: saved {name:?} ({summary})");
        }
        cx.notify();
    }

    fn render_profile_prompt(&self) -> impl IntoElement {
        let query = self.profile_prompt.clone().unwrap_or_default();
        div()
            .id("profile-prompt")
            .role(Role::Dialog)
            .aria_label("Save profile as")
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

    fn render_workspace_prompt(&self) -> impl IntoElement {
        let query = self.workspace_prompt.clone().unwrap_or_default();
        div()
            .id("workspace-prompt")
            .role(Role::Dialog)
            .aria_label("Save current workspace as")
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
                    .child("Save current workspace as"),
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

    fn render_cloud_review(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(review) = self.cloud_review.clone() else {
            return div().into_any_element();
        };
        let accepted = review.plan.accepted_count();
        let rows: Vec<_> = review
            .plan
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let marker = if item.accepted { "[x]" } else { "[ ]" };
                let kind = match item.kind {
                    cloud_sync::ReviewKind::Added => "ADD",
                    cloud_sync::ReviewKind::Modified => "CHG",
                    cloud_sync::ReviewKind::Deleted => "DEL",
                };
                let color = if item.conflict {
                    0x00fbbf24
                } else if item.kind == cloud_sync::ReviewKind::Deleted {
                    0x00ffb4b4
                } else {
                    0x00e8eff8
                };
                div()
                    .id(SharedString::from(format!("cloud-review-item-{index}")))
                    .role(Role::CheckBox)
                    .aria_label(item.label.clone())
                    .aria_selected(item.accepted)
                    .flex()
                    .items_start()
                    .gap_1()
                    .px_2()
                    .py_0p5()
                    .rounded(px(3.0))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(rgb(0x0026_3345)))
                    .child(SharedString::from(format!(
                        "{}{} {marker} {kind} {}",
                        "  ".repeat(item.depth),
                        if item.conflict { "⚠" } else { "·" },
                        item.label
                    )))
                    .child(
                        div()
                            .text_color(rgb(color))
                            .child(SharedString::from(format!("— {}", item.detail))),
                    )
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        if let Some(review) = &mut this.cloud_review {
                            review.plan.toggle(index);
                        }
                        cx.notify();
                    }))
            })
            .collect();
        let purpose = match review.purpose {
            CloudReviewPurpose::StartupCheck => "Cloud updates found at startup",
            CloudReviewPurpose::ManualCheck => "Cloud updates found",
            CloudReviewPurpose::Pull => "Review cloud backup",
            CloudReviewPurpose::PushConflict => "Cloud changed — review before pushing",
        };
        let mut body = div()
            .id("cloud-review-modal")
            .role(Role::Dialog)
            .aria_label("Review cloud changes")
            .occlude()
            .absolute()
            .top(px(60.0))
            .left(px(100.0))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .w(px(720.0))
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
                    .child(purpose),
            )
            .child(
                div()
                    .px_3()
                    .text_color(rgb(0x0093_a4bb))
                    .child(SharedString::from(review.plan.summary.clone())),
            );
        if review.plan.full_restore {
            body = body.child(
                div()
                    .mx_3()
                    .my_1()
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(0x004a_3a10))
                    .text_color(rgb(0x00fbbf24))
                    .child("No local sync base on this device. Accepting performs a full restore of the cloud backup; untick and apply to skip."),
            );
        }
        if let Some(err) = &review.error {
            body = body.child(
                div()
                    .mx_3()
                    .my_1()
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(0x004a_1f24))
                    .text_color(rgb(0x00ff_b4b4))
                    .child(SharedString::from(format!("⚠ {err}"))),
            );
        }
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .child(
                    div()
                        .id("cloud-review-all")
                        .role(Role::Button)
                        .aria_label("Accept all cloud changes")
                        .cursor(CursorStyle::PointingHand)
                        .px_2()
                        .py_0p5()
                        .rounded(px(3.0))
                        .bg(rgb(TAB_IDLE))
                        .hover(|s| s.bg(rgb(0x0031_3d4f)))
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.set_all_review_items(true, cx);
                        }))
                        .child("Accept all"),
                )
                .child(
                    div()
                        .id("cloud-review-none")
                        .role(Role::Button)
                        .aria_label("Reject all cloud changes")
                        .cursor(CursorStyle::PointingHand)
                        .px_2()
                        .py_0p5()
                        .rounded(px(3.0))
                        .bg(rgb(TAB_IDLE))
                        .hover(|s| s.bg(rgb(0x0031_3d4f)))
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.set_all_review_items(false, cx);
                        }))
                        .child("Reject all"),
                )
                .child(
                    div()
                        .text_color(rgb(0x0078_879c))
                        .child("Click a row to toggle · accepted additions/modifications apply now; deletions are off by default for review"),
                ),
        )
        .child(
            div()
                .id("cloud-review-list")
                .role(Role::List)
                .flex()
                .flex_col()
                .gap_0p5()
                .max_h(px(360.0))
                .overflow_y_scroll()
                .children(rows),
        )
        .child(
            div()
                .px_3()
                .py_1()
                .text_color(rgb(0x0078_879c))
                .child("Accepting a changed cloud workspace/tab/pane updates the saved workspace. Reopen or switch to the workspace to see new panes (inserted by splitting a pane). Pulled profiles/startup commands may run automatically in new shells."),
        );
        let mut footer = div()
            .flex()
            .items_center()
            .justify_end()
            .gap_2()
            .px_3()
            .py_1()
            .child(
                div()
                    .id("cloud-review-cancel")
                    .role(Role::Button)
                    .aria_label("Cancel cloud review")
                    .cursor(CursorStyle::PointingHand)
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(TAB_IDLE))
                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.cancel_cloud_review(cx);
                    }))
                    .child("Cancel"),
            );
        if review.purpose == CloudReviewPurpose::PushConflict {
            footer = footer.child(
                div()
                    .id("cloud-review-force")
                    .role(Role::Button)
                    .aria_label("Overwrite cloud backup")
                    .cursor(CursorStyle::PointingHand)
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(0x005c_2626))
                    .hover(|s| s.bg(rgb(0x007a_3030)))
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.cloud_review = None;
                        this.confirm = Some(ConfirmPrompt {
                            action: ConfirmAction::CloudPushForce,
                            message: "Overwrite the cloud backup with this device? Cloud changes since your last sync will be lost.".to_string(),
                        });
                        cx.notify();
                    }))
                    .child("Overwrite cloud"),
            );
        }
        footer = footer.child(
            div()
                .id("cloud-review-apply")
                .role(Role::Button)
                .aria_label("Apply selected cloud changes")
                .cursor(CursorStyle::PointingHand)
                .px_3()
                .py_1()
                .rounded(px(4.0))
                .bg(rgb(0x0031_3d4f))
                .hover(|s| s.bg(rgb(0x0026_3345)))
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.apply_cloud_review(cx);
                }))
                .child(SharedString::from(format!("Apply selected ({accepted})"))),
        );
        body.child(footer).into_any_element()
    }

    fn render_close_review(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(review) = self.close_review.clone() else {
            return div().into_any_element();
        };
        let rows: Vec<_> = review
            .lines
            .iter()
            .map(|line| {
                div()
                    .px_3()
                    .py_0p5()
                    .child(SharedString::from(format!("• {line}")))
            })
            .collect();
        let mut footer = div()
            .flex()
            .items_center()
            .justify_end()
            .gap_2()
            .px_3()
            .py_1();
        if review
            .lines
            .iter()
            .any(|line| line.contains("deleted locally"))
        {
            footer = footer.child(
                div()
                    .id("close-review-restore")
                    .role(Role::Button)
                    .aria_label("Restore locally deleted workspaces, tabs and panes")
                    .cursor(CursorStyle::PointingHand)
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(TAB_IDLE))
                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.restore_close_deletions(cx);
                    }))
                    .child("Restore deleted"),
            );
        }
        footer = footer.child(
            div()
                .id("close-review-cancel")
                .role(Role::Button)
                .aria_label("Cancel closing")
                .cursor(CursorStyle::PointingHand)
                .px_3()
                .py_1()
                .rounded(px(4.0))
                .bg(rgb(TAB_IDLE))
                .hover(|s| s.bg(rgb(0x0031_3d4f)))
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.close_review = None;
                    cx.notify();
                }))
                .child("Cancel"),
        );
        if review.can_push {
            footer = footer.child(
                div()
                    .id("close-review-push")
                    .role(Role::Button)
                    .aria_label("Push changes and close")
                    .cursor(CursorStyle::PointingHand)
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(0x0031_3d4f))
                    .hover(|s| s.bg(rgb(0x0026_3345)))
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.close_review = None;
                        this.quit_after_push = true;
                        this.start_cloud_push(cx, false);
                        cx.notify();
                    }))
                    .child("Push and close"),
            );
        }
        footer = footer.child(
            div()
                .id("close-review-discard")
                .role(Role::Button)
                .aria_label("Close without pushing")
                .cursor(CursorStyle::PointingHand)
                .px_3()
                .py_1()
                .rounded(px(4.0))
                .bg(rgb(0x005c_2626))
                .hover(|s| s.bg(rgb(0x007a_3030)))
                .on_click(cx.listener(|this, _e, window, cx| {
                    this.perform_close(window, cx);
                }))
                .child("Close without pushing"),
        );
        div()
            .id("close-review-modal")
            .role(Role::Dialog)
            .aria_label("Review before closing")
            .occlude()
            .absolute()
            .top(px(110.0))
            .left(px(150.0))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .w(px(620.0))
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
                    .child("Review before closing"),
            )
            .child(
                div()
                    .px_3()
                    .text_color(rgb(0x0093_a4bb))
                    .child("Unpushed local changes or pending cloud updates remain. Closing without pushing keeps local changes on this device; pushing sends them to the cloud."),
            )
            .child(
                div()
                    .id("close-review-list")
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .max_h(px(260.0))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(footer)
            .into_any_element()
    }

    fn render_confirm(&self, prompt: &ConfirmPrompt, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("confirm-dialog")
            .role(Role::AlertDialog)
            .aria_label("Confirm action")
            .occlude()
            .absolute()
            .top(px(180.0))
            .left(px(140.0))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .w(px(420.0))
            .rounded(px(8.0))
            .bg(rgb(0x001a_2432))
            .border_1()
            .border_color(rgb(0x0040_5068))
            .font_family(FONT)
            .text_sm()
            .text_color(rgb(0x00e8_eff8))
            .child(SharedString::from(prompt.message.clone()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("confirm-cancel")
                            .role(Role::Button)
                            .aria_label("Cancel")
                            .cursor(CursorStyle::PointingHand)
                            .px_3()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.confirm = None;
                                cx.notify();
                            }))
                            .child("Cancel"),
                    )
                    .child(
                        div()
                            .id("confirm-ok")
                            .role(Role::Button)
                            .aria_label("Confirm")
                            .cursor(CursorStyle::PointingHand)
                            .px_3()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(0x005c_2626))
                            .hover(|s| s.bg(rgb(0x007a_3030)))
                            .on_click(cx.listener(|this, _e, _w, cx| this.confirm_accept(cx)))
                            .child(SharedString::from(match prompt.action {
                                ConfirmAction::CloudPush | ConfirmAction::CloudPushForce => {
                                    "Overwrite cloud"
                                }
                                ConfirmAction::CloudSignOut => "Sign out",
                                _ => "Confirm",
                            })),
                    ),
            )
    }

    fn render_cloud_login_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(login) = self.cloud_sync_login_modal.clone() else {
            return div().into_any_element();
        };
        let code = login.user_code.clone();
        let uri = login.verification_uri.clone();
        div()
            .id("cloud-login-modal")
            .role(Role::Dialog)
            .aria_label("Sign in with GitHub")
            .occlude()
            .absolute()
            .top(px(120.0))
            .left(px(160.0))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .w(px(520.0))
            .rounded(px(8.0))
            .bg(rgb(0x001a_2432))
            .border_1()
            .border_color(rgb(0x0040_5068))
            .font_family(FONT)
            .text_sm()
            .text_color(rgb(0x00e8_eff8))
            .child(
                div()
                    .text_color(rgb(0x00a9_b9cf))
                    .child("Sign in with GitHub"),
            )
            .child(
                div()
                    .child("Enter this code at github.com/login/device to authorize aspi-k. aspi-k will create or use a private repository named aspi-k-settings and store the token in your OS keychain."),
            )
            .child(
                div()
                    .flex()
                    .justify_center()
                    .px_3()
                    .py_2()
                    .rounded(px(6.0))
                    .bg(rgb(TAB_IDLE))
                    .child(
                        div()
                            .text_size(px(28.0))
                            .text_color(rgb(0x00ff_ffff))
                            .child(SharedString::from(code.clone())),
                    ),
            )
            .child(
                div()
                    .text_color(rgb(0x0093_a4bb))
                    .child(SharedString::from(format!(
                        "Waiting for GitHub authorization… · code expires {}",
                        cloud_sync::format_time(login.expires_at)
                    ))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("cloud-login-copy")
                            .role(Role::Button)
                            .aria_label("Copy GitHub sign-in code")
                            .cursor(CursorStyle::PointingHand)
                            .px_3()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(move |_this, _e, _w, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(code.clone()));
                            }))
                            .child("Copy code"),
                    )
                    .child(
                        div()
                            .id("cloud-login-open")
                            .role(Role::Button)
                            .aria_label("Open GitHub device login page")
                            .cursor(CursorStyle::PointingHand)
                            .px_3()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(move |_this, _e, _w, _cx| {
                                open_external(&uri);
                            }))
                            .child("Open GitHub"),
                    )
                    .child(
                        div()
                            .id("cloud-login-cancel")
                            .role(Role::Button)
                            .aria_label("Cancel GitHub sign-in")
                            .cursor(CursorStyle::PointingHand)
                            .px_3()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x004a_1f24)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.cancel_github_login(cx);
                            }))
                            .child("Cancel"),
                    ),
            )
            .into_any_element()
    }

    fn render_config_io_prompt(&self) -> impl IntoElement {
        let prompt = match &self.config_io_prompt {
            Some(prompt) => prompt,
            None => return div().into_any_element(),
        };
        let title = match prompt.kind {
            ConfigIoKind::Export => "Export configuration to",
            ConfigIoKind::Import => "Import configuration from",
            ConfigIoKind::WorkspacesExport => "Export workspaces to",
            ConfigIoKind::WorkspacesImport => "Import workspaces from",
            ConfigIoKind::ProfilesExport => "Export profiles to",
            ConfigIoKind::ProfilesImport => "Import profiles from",
            ConfigIoKind::ScrollbackExport => "Export scrollback to",
        };
        let mut body = div()
            .id("config-io-prompt")
            .role(Role::Dialog)
            .aria_label(title)
            .occlude()
            .absolute()
            .top(px(56.0))
            .left(px(40.0))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .w(px(420.0))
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
                    .child(title),
            )
            .child(
                div()
                    .px_3()
                    .py_1()
                    .child(SharedString::from(format!("▏{}", prompt.value))),
            );
        if let Some(err) = &prompt.error {
            body = body.child(
                div()
                    .mx_3()
                    .my_1()
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(0x004a_1f24))
                    .text_color(rgb(0x00ff_b4b4))
                    .child(SharedString::from(format!("⚠ {err}"))),
            );
        }
        body.child(
            div()
                .px_3()
                .text_color(rgb(0x0093_a4bb))
                .child("Enter confirms · ~ expands to home · Esc cancels"),
        )
        .into_any_element()
    }

    fn render_rename_workspace_prompt(&self) -> impl IntoElement {
        let query = self
            .rename_workspace_prompt
            .as_ref()
            .map(|(_, new)| new.clone())
            .unwrap_or_default();
        div()
            .id("rename-workspace-prompt")
            .role(Role::Dialog)
            .aria_label("Rename workspace")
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
                    .child("Rename workspace"),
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
                    .child("Enter renames · existing name is overwritten · Esc cancels"),
            )
    }

    fn render_rename_tab_prompt(&self) -> impl IntoElement {
        let query = self
            .rename_tab_prompt
            .as_ref()
            .map(|(_, query)| query.clone())
            .unwrap_or_default();
        div()
            .id("rename-tab-prompt")
            .role(Role::Dialog)
            .aria_label("Rename tab")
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
                    .child("Rename tab"),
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
                    .child("Enter saves · empty resets to automatic title · Esc cancels"),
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

    fn toggle_clipboard_read(&mut self, cx: &mut Context<Self>) {
        self.config.clipboard_read = !self.config.clipboard_read;
        self.persist_config();
        cx.notify();
    }

    fn toggle_copy_on_select(&mut self, cx: &mut Context<Self>) {
        self.config.copy_on_select = !self.config.copy_on_select;
        self.persist_config();
        cx.notify();
    }

    fn toggle_audible_bell(&mut self, cx: &mut Context<Self>) {
        self.config.audible_bell = !self.config.audible_bell;
        self.persist_config();
        cx.notify();
    }

    fn toggle_persist_scrollback(&mut self, cx: &mut Context<Self>) {
        self.config.persist_scrollback = !self.config.persist_scrollback;
        self.persist_config();
        cx.notify();
    }

    fn toggle_restore_shell_env(&mut self, cx: &mut Context<Self>) {
        self.config.restore_shell_env = !self.config.restore_shell_env;
        self.persist_config();
        cx.notify();
    }

    fn toggle_auto_update_check(&mut self, cx: &mut Context<Self>) {
        self.config.auto_update_check = !self.config.auto_update_check;
        self.persist_config();
        cx.notify();
    }

    fn toggle_separate_pane_history(&mut self, cx: &mut Context<Self>) {
        self.config.separate_pane_history = !self.config.separate_pane_history;
        self.persist_config();
        cx.notify();
    }

    fn swap_focused_pane(&mut self, forward: bool, cx: &mut Context<Self>) {
        let tab = self.active_tab_mut();
        let focused = tab.focused;
        if let Some(other) = tab.tree.neighbour(focused, forward)
            && tab.tree.swap_leaves(focused, other)
        {
            tab.maximized = None;
            if stats_enabled() {
                eprintln!("aspi-k split: swapped pane {focused} with {other}");
            }
            cx.notify();
        }
    }

    fn resize_focused_pane(&mut self, delta: f32, cx: &mut Context<Self>) {
        let tab = self.active_tab_mut();
        let focused = tab.focused;
        if tab.tree.resize_pane(focused, delta) {
            tab.maximized = None;
            if stats_enabled() {
                eprintln!("aspi-k split: resize pane {focused} by {delta:+.2}");
            }
            cx.notify();
        }
    }

    fn rotate_focused_split(&mut self, cx: &mut Context<Self>) {
        let tab = self.active_tab_mut();
        let focused = tab.focused;
        if tab.tree.rotate_parent(focused) {
            if stats_enabled() {
                eprintln!("aspi-k split: rotated split around pane {focused}");
            }
            cx.notify();
        }
    }

    fn clear_scrollback(&mut self, cx: &mut Context<Self>) {
        let palette = self.palette;
        let persist = self.config.persist_scrollback;
        let tab = self.active_mut();
        tab.term.clear_scrollback();
        if persist {
            let _ = session::save_scrollback_in(&session::scrollback_dir(), &tab.session_id, "");
        }
        tab.refresh(&palette);
        if stats_enabled() {
            eprintln!("aspi-k: cleared scrollback");
        }
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        let palette = self.palette;
        let tab = self.active_mut();
        tab.term.select_all();
        tab.refresh(&palette);
        cx.notify();
    }

    fn reset_terminal(&mut self, cx: &mut Context<Self>) {
        let palette = self.palette;
        let min_contrast = self.config.font.minimum_contrast;
        let tab = self.active_mut();
        tab.term.reset();
        tab.refresh_full(&palette, min_contrast);
        tab.bell = false;
        if stats_enabled() {
            eprintln!("aspi-k: reset terminal");
        }
        cx.notify();
    }

    fn copy_screen(&mut self, cx: &mut Context<Self>) {
        let text = self.active().term.text();
        if !text.is_empty() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        let palette = self.palette;
        let tab = self.active_mut();
        tab.term.selection_clear();
        tab.refresh(&palette);
        cx.notify();
    }

    fn copy_current_line(&mut self, cx: &mut Context<Self>) {
        let row = self.active().term.cursor().0;
        let text = self.active().snapshot.row_text(row);
        if !text.is_empty() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
        cx.notify();
    }

    fn install_shell_integration(&mut self, cx: &mut Context<Self>) {
        let dir = self
            .config_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("shell");
        let result = (|| -> Result<(), String> {
            std::fs::create_dir_all(&dir)
                .map_err(|err| format!("could not create {}: {err}", dir.display()))?;
            for (name, contents) in [
                ("aspi-k.bash", include_str!("../../../shell/aspi-k.bash")),
                ("aspi-k.zsh", include_str!("../../../shell/aspi-k.zsh")),
                ("aspi-k.fish", include_str!("../../../shell/aspi-k.fish")),
                ("aspi-k.ps1", include_str!("../../../shell/aspi-k.ps1")),
            ] {
                std::fs::write(dir.join(name), contents)
                    .map_err(|err| format!("could not write {name}: {err}"))?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.config_error = None;
                if stats_enabled() {
                    eprintln!("aspi-k: installed shell integration in {}", dir.display());
                }
                open_external(&dir.display().to_string());
                cx.notify();
            }
            Err(err) => {
                self.config_error = Some(format!("Shell integration: {err}"));
                cx.notify();
            }
        }
    }

    fn install_desktop_entry(&mut self, cx: &mut Context<Self>) {
        match install_desktop_integration() {
            Ok(message) => {
                self.config_error = None;
                self.notice = Some(message);
            }
            Err(err) => {
                self.config_error = Some(format!("Desktop entry: {err}"));
            }
        }
        cx.notify();
    }

    fn start_tunnels(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(profile) = self.config.profiles.get(name).cloned() else {
            return;
        };
        if self.tunnels.iter().any(|tunnel| tunnel.profile == name) {
            self.notice = Some(format!("SSH tunnels for {name:?} already active/retrying"));
            cx.notify();
            return;
        }
        let Some(args) = ssh_tunnel_args(&profile) else {
            self.notice = Some(format!("Profile {name:?} has no SSH target/forwards"));
            cx.notify();
            return;
        };
        match std::process::Command::new("ssh")
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => {
                self.tunnels.push(TunnelProcess {
                    profile: name.to_string(),
                    args,
                    child: Some(child),
                    restarts: 0,
                    next_retry: None,
                });
                self.notice = Some(format!("Started SSH tunnels for {name}"));
                if stats_enabled() {
                    eprintln!("aspi-k: tunnel start {name}");
                }
            }
            Err(err) => {
                self.notice = Some(format!("Could not start ssh tunnels: {err}"));
            }
        }
        cx.notify();
    }

    fn stop_tunnels(&mut self, cx: &mut Context<Self>) {
        let count = self.tunnels.len();
        self.tunnels.clear();
        self.notice = Some(format!("Stopped {count} SSH tunnel process(es)"));
        if stats_enabled() {
            eprintln!("aspi-k: stopped {count} tunnel process(es)");
        }
        cx.notify();
    }

    fn poll_tunnels(&mut self) -> bool {
        let profiles = self.config.profiles.clone();
        let mut changed = false;
        let mut notices = Vec::new();
        for tunnel in &mut self.tunnels {
            if let Some(child) = tunnel.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    tunnel.child = None;
                    let still_configured = profiles
                        .get(&tunnel.profile)
                        .and_then(ssh_tunnel_args)
                        .is_some();
                    if still_configured && tunnel.restarts < 3 {
                        tunnel.restarts += 1;
                        tunnel.next_retry = Some(Instant::now() + Duration::from_secs(5));
                        notices.push(format!(
                            "SSH tunnels for {} exited ({status}); retrying in 5s ({}/3)",
                            tunnel.profile, tunnel.restarts
                        ));
                    } else {
                        notices.push(format!(
                            "SSH tunnels for {} exited ({status})",
                            tunnel.profile
                        ));
                    }
                    changed = true;
                }
            } else if tunnel.next_retry.is_some_and(|at| Instant::now() >= at) {
                match std::process::Command::new("ssh")
                    .args(&tunnel.args)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    Ok(child) => {
                        tunnel.child = Some(child);
                        tunnel.next_retry = None;
                        notices.push(format!("Restarted SSH tunnels for {}", tunnel.profile));
                    }
                    Err(err) => {
                        tunnel.next_retry = None;
                        notices.push(format!(
                            "Could not restart SSH tunnels for {}: {err}",
                            tunnel.profile
                        ));
                    }
                }
                changed = true;
            }
        }
        self.tunnels
            .retain(|tunnel| tunnel.child.is_some() || tunnel.next_retry.is_some());
        if let Some(last) = notices.last() {
            self.notice = Some(last.clone());
            changed = true;
        }
        changed
    }

    fn test_ssh_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.ssh_test_rx.is_some() {
            self.notice = Some("SSH test already in progress…".to_string());
            cx.notify();
            return;
        }
        let Some(profile) = self.config.profiles.get(name).cloned() else {
            return;
        };
        let Some(args) = ssh_test_args(&profile) else {
            self.notice = Some(format!("Profile {name:?} has no SSH target"));
            cx.notify();
            return;
        };
        let thread_name = name.to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = match std::process::Command::new("ssh")
                .args(&args)
                .stdin(std::process::Stdio::null())
                .output()
            {
                Ok(output) if output.status.success() => {
                    Ok(format!("SSH {thread_name}: connection OK"))
                }
                Ok(output) => {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    let detail = stderr
                        .lines()
                        .rev()
                        .find(|line| !line.trim().is_empty())
                        .unwrap_or("ssh exited with an error");
                    Err(format!("SSH {thread_name}: {detail}"))
                }
                Err(err) => Err(format!("SSH {thread_name}: could not run ssh: {err}")),
            };
            let _ = tx.send(result);
        });
        self.ssh_test_rx = Some(rx);
        self.notice = Some(format!("Testing SSH connection {name}…"));
        cx.notify();
    }

    fn poll_ssh_test(&mut self) -> bool {
        let Some(rx) = self.ssh_test_rx.as_ref() else {
            return false;
        };
        match rx.try_recv() {
            Ok(Ok(message)) => {
                self.notice = Some(message);
                self.ssh_test_rx = None;
                true
            }
            Ok(Err(err)) => {
                self.notice = Some(err);
                self.ssh_test_rx = None;
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.ssh_test_rx = None;
                true
            }
        }
    }

    fn check_updates(&mut self, cx: &mut Context<Self>) {
        self.start_update_check(false, cx);
    }

    fn start_update_check(&mut self, automatic: bool, cx: &mut Context<Self>) {
        if self.update_job.is_some() {
            if !automatic {
                self.notice = Some("Update job already in progress…".to_string());
                cx.notify();
            }
            return;
        }
        let asset_name = update_asset_name();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = (|| -> Result<Option<UpdateInfo>, String> {
                let Some(asset_name) = asset_name else {
                    return Err("auto-update is not supported on this platform".to_string());
                };
                let url = "https://api.github.com/repos/aspi-k/aspi-k/releases/latest";
                let body = run_capture("curl", &["-fsSL", "--max-time", "10", url])?;
                let info = parse_release_for_asset(&String::from_utf8_lossy(&body), &asset_name)?;
                if version_is_newer(&info.tag, env!("CARGO_PKG_VERSION")) {
                    Ok(Some(info))
                } else {
                    Ok(None)
                }
            })();
            let _ = tx.send(UpdateOutcome::Checked(result));
        });
        self.update_job = Some(UpdateJob {
            kind: if automatic {
                UpdateJobKind::AutomaticCheck
            } else {
                UpdateJobKind::ManualCheck
            },
            rx,
        });
        if !automatic {
            self.notice = Some("Checking for updates…".to_string());
        }
        cx.notify();
    }

    fn install_update(&mut self, cx: &mut Context<Self>) {
        if self.update_job.is_some() {
            self.notice = Some("Update job already in progress…".to_string());
            cx.notify();
            return;
        }
        let Some(info) = self.pending_update.clone() else {
            self.notice = Some("Check for updates first".to_string());
            cx.notify();
            return;
        };
        let tag = info.tag.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = install_update(&info);
            let _ = tx.send(UpdateOutcome::Installed(result));
        });
        self.update_job = Some(UpdateJob {
            kind: UpdateJobKind::Install,
            rx,
        });
        self.notice = Some(format!("Downloading {tag} and verifying checksum…"));
        cx.notify();
    }

    fn poll_updates(&mut self) -> bool {
        let (kind, received) = {
            let Some(job) = self.update_job.as_ref() else {
                return false;
            };
            (job.kind, job.rx.try_recv())
        };
        let automatic = kind == UpdateJobKind::AutomaticCheck;
        match received {
            Ok(UpdateOutcome::Checked(result)) => {
                self.update_job = None;
                mark_update_checked(&update_check_stamp_path());
                match result {
                    Ok(Some(info)) => {
                        self.notice = Some(format!(
                            "Update available: {} — run Install update: {}",
                            info.tag, info.tag
                        ));
                        self.pending_update = Some(info);
                    }
                    Ok(None) => {
                        if !automatic {
                            let current = env!("CARGO_PKG_VERSION");
                            self.notice = Some(format!("Up to date (v{current})"));
                        }
                        self.pending_update = None;
                    }
                    Err(err) => {
                        if !automatic {
                            self.notice = Some(format!("Update check failed: {err}"));
                        }
                    }
                }
                true
            }
            Ok(UpdateOutcome::Installed(Ok(message))) => {
                self.notice = Some(message);
                self.pending_update = None;
                self.update_job = None;
                true
            }
            Ok(UpdateOutcome::Installed(Err(err))) => {
                self.notice = Some(format!("Update install failed: {err}"));
                self.update_job = None;
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.update_job = None;
                if !automatic {
                    self.notice = Some("Update check failed: background job ended".to_string());
                }
                true
            }
        }
    }

    fn cloud_sync_local_changed(&self) -> bool {
        let Some(id) = self.cloud_sync_local_id.as_deref() else {
            return false;
        };
        if self.cloud_sync_state.last_synced_local_id.as_deref() == Some(id) {
            return false;
        }
        if let Some(remote) = &self.cloud_sync_state.last_checked_remote
            && remote.snapshot_id == id
        {
            return false;
        }
        true
    }

    fn cloud_sync_remote_changed(&self) -> bool {
        let Some(remote) = &self.cloud_sync_state.last_checked_remote else {
            return false;
        };
        if self
            .cloud_sync_state
            .last_synced_remote
            .as_ref()
            .is_some_and(|synced| synced.snapshot_id == remote.snapshot_id)
        {
            return false;
        }
        if self.cloud_sync_state.last_reviewed_remote_id.as_deref()
            == Some(remote.snapshot_id.as_str())
        {
            return false;
        }
        true
    }

    fn select_settings_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        self.settings_page = page;
        if page == SettingsPage::CloudSync
            && self.cloud_sync_state.configured()
            && self.cloud_sync_job.is_none()
        {
            self.start_cloud_check(cx, false);
        }
        cx.notify();
    }

    fn open_cloud_sync_form(&mut self, cx: &mut Context<Self>) {
        let state = self.cloud_sync_state.clone();
        self.open_settings_form(
            ConfigForm {
                kind: FormKind::CloudSync,
                title: "Cloud sync (private GitHub repository)".to_string(),
                fields: vec![
                    FormField {
                        label: "Repository",
                        value: state.repo.clone(),
                    },
                    FormField {
                        label: "Branch",
                        value: state.branch_or_main().to_string(),
                    },
                    FormField {
                        label: "Token",
                        value: String::new(),
                    },
                ],
                active: 0,
                error: None,
            },
            cx,
        );
    }

    fn cloud_sync_inputs(&mut self) -> Result<CloudSyncInputs, String> {
        let config_toml = aspi_k_config::serialize(&self.config)?;
        self.persist_config();
        self.save_session();
        let workspaces = session::load_workspace_store();
        Ok((config_toml, workspaces))
    }

    fn open_cloud_review(
        &mut self,
        plan: Box<cloud_sync::ReviewPlan>,
        purpose: CloudReviewPurpose,
        cx: &mut Context<Self>,
    ) {
        if !plan.has_changes() {
            return;
        }
        self.cloud_review = Some(CloudReviewUi {
            plan: *plan,
            purpose,
            error: None,
        });
        cx.notify();
    }

    fn cancel_cloud_review(&mut self, cx: &mut Context<Self>) {
        self.cloud_review = None;
        self.quit_after_push = false;
        cx.notify();
    }

    fn set_all_review_items(&mut self, accepted: bool, cx: &mut Context<Self>) {
        if let Some(review) = &mut self.cloud_review {
            for item in &mut review.plan.items {
                item.accepted = accepted;
            }
        }
        cx.notify();
    }

    fn apply_cloud_review(&mut self, cx: &mut Context<Self>) {
        let Some(review) = self.cloud_review.take() else {
            return;
        };
        let plan = review.plan;
        let live_panes: std::collections::BTreeSet<String> = self.pane_ids().into_iter().collect();
        let result =
            cloud_sync::apply_review_plan_with_live(&plan, &session::history_dir(), &live_panes);
        match result {
            Ok(applied) => {
                let mut error = None;
                let workspaces_changed = applied.workspaces != plan.local_workspaces;
                if workspaces_changed
                    && let Err(err) = session::save_workspace_store(&applied.workspaces)
                {
                    error = Some(format!("Could not save workspaces: {err}"));
                }
                if error.is_none() && applied.changed {
                    match aspi_k_config::decode(&applied.config) {
                        Ok(config) => {
                            let current =
                                aspi_k_config::serialize(&self.config).unwrap_or_default();
                            if applied.config != current {
                                self.apply_config(config, cx);
                                self.persist_config();
                            }
                        }
                        Err(_) => {
                            error =
                                Some("Cloud config in this review is no longer valid".to_string());
                        }
                    }
                }
                if let Some(err) = error {
                    self.cloud_review = Some(CloudReviewUi {
                        plan,
                        purpose: review.purpose,
                        error: Some(err.clone()),
                    });
                    self.notice = Some(format!("Could not apply cloud review: {err}"));
                    self.quit_after_push = false;
                    cx.notify();
                    return;
                }
                let now = cloud_sync::unix_now_secs();
                let remote_id = plan.remote.content_id();
                let complete = applied.skipped == 0;
                let mut state = self.cloud_sync_state.clone();
                state.last_checked_remote = Some(plan.remote_meta.clone());
                state.last_checked_at = Some(now);
                if complete {
                    state.last_reviewed_remote_id = Some(remote_id.clone());
                }
                if complete && applied.changed && plan.full_restore {
                    state.last_synced_local_id = Some(remote_id.clone());
                    state.last_synced_remote = Some(plan.remote_meta.clone());
                    state.last_pull_at = Some(now);
                }
                let save_error = cloud_sync::save_state(&state).err();
                self.cloud_sync_state = state;
                self.cloud_sync_error =
                    save_error.map(|err| format!("Could not save sync state: {err}"));
                if complete
                    && applied.changed
                    && let Err(err) = cloud_sync::save_base(&plan.remote)
                {
                    self.cloud_sync_error = Some(err);
                }
                let config_toml = if applied.changed {
                    applied.config.clone()
                } else {
                    aspi_k_config::serialize(&self.config)
                        .unwrap_or_else(|_| plan.local.config.clone())
                };
                self.cloud_sync_local_id = Some(cloud_sync::local_snapshot_id(
                    &config_toml,
                    &applied.workspaces,
                    &session::history_dir(),
                ));
                let active_workspace_changed = workspaces_changed
                    && self.active_workspace.as_deref().is_some_and(|name| {
                        let old = plan
                            .local_workspaces
                            .iter()
                            .find(|(n, _)| n == name)
                            .map(|(_, tabs)| tabs);
                        let new = applied
                            .workspaces
                            .iter()
                            .find(|(n, _)| n == name)
                            .map(|(_, tabs)| tabs);
                        old != new
                    });
                if active_workspace_changed {
                    self.active_workspace = None;
                    self.last_workspace = None;
                    self.last_session = None;
                }
                self.notice = Some(format!(
                    "Cloud review applied · {} item(s) accepted{}{}",
                    applied.accepted,
                    if applied.seeds_written > 0 {
                        format!(" · {} history update(s)", applied.seeds_written)
                    } else {
                        String::new()
                    },
                    if applied.skipped > 0 {
                        format!(
                            " · {} item(s) skipped; cloud base left unchanged, review again next check",
                            applied.skipped
                        )
                    } else {
                        String::new()
                    }
                ));
                let should_push = review.purpose == CloudReviewPurpose::PushConflict
                    && complete
                    && applied.accepted > 0;
                cx.notify();
                if should_push {
                    self.start_cloud_push(cx, false);
                }
            }
            Err(err) => {
                self.cloud_review = Some(CloudReviewUi {
                    plan,
                    purpose: review.purpose,
                    error: Some(err.clone()),
                });
                self.notice = Some(format!("Could not apply cloud review: {err}"));
                self.quit_after_push = false;
                cx.notify();
            }
        }
    }

    fn start_cloud_check(&mut self, cx: &mut Context<Self>, silent: bool) {
        if self.cloud_sync_job.is_some() {
            return;
        }
        let state = self.cloud_sync_state.clone();
        if !state.configured() {
            return;
        }
        let (config_toml, workspaces) = match self.cloud_sync_inputs() {
            Ok(inputs) => inputs,
            Err(err) => {
                if !silent {
                    self.cloud_sync_error = Some(err);
                }
                cx.notify();
                return;
            }
        };
        let repo = state.repo.clone();
        let branch = state.branch_or_main().to_string();
        let history_dir = session::history_dir();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let local_id = Some(cloud_sync::local_snapshot_id(
                &config_toml,
                &workspaces,
                &history_dir,
            ));
            let result = (|| -> Result<CloudCheckUi, String> {
                let token = cloud_sync::load_token()?.ok_or_else(|| {
                    "No GitHub token configured. Use Configure… to add one.".to_string()
                })?;
                let (owner, repo) = cloud_sync::parse_repo(&repo)?;
                let check = cloud_sync::check_cloud(&owner, &repo, &branch, &token)?;
                let (remote, snapshot) = (check.remote, check.snapshot);
                let plan = match (remote.clone(), snapshot) {
                    (Some(meta), Some(snapshot)) => Some(Box::new(cloud_sync::build_review_plan(
                        &config_toml,
                        &workspaces,
                        &history_dir,
                        &state,
                        &snapshot,
                        meta,
                    )?)),
                    _ => None,
                };
                Ok(CloudCheckUi { remote, plan })
            })();
            let _ = tx.send(CloudSyncOutcome::Checked { local_id, result });
            POLL_WAKE.notify();
        });
        self.cloud_sync_job = Some(CloudSyncJob {
            kind: CloudSyncJobKind::Check,
            silent,
            rx,
        });
        if !silent {
            self.cloud_sync_error = None;
        }
        cx.notify();
    }

    fn start_cloud_push(&mut self, cx: &mut Context<Self>, force: bool) {
        if self.cloud_sync_job.is_some() {
            self.notice = Some("Cloud sync job already in progress…".to_string());
            self.quit_after_push = false;
            cx.notify();
            return;
        }
        let state = self.cloud_sync_state.clone();
        if !state.configured() {
            self.cloud_sync_error = Some("Configure cloud sync first".to_string());
            self.quit_after_push = false;
            self.open_cloud_sync_form(cx);
            return;
        }
        let (config_toml, workspaces) = match self.cloud_sync_inputs() {
            Ok(inputs) => inputs,
            Err(err) => {
                self.cloud_sync_error = Some(err);
                self.quit_after_push = false;
                cx.notify();
                return;
            }
        };
        let repo = state.repo.clone();
        let branch = state.branch_or_main().to_string();
        let history_dir = session::history_dir();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = (|| -> Result<CloudPushWorker, String> {
                let token = cloud_sync::load_token()?.ok_or_else(|| {
                    "No GitHub token configured. Use Configure… to add one.".to_string()
                })?;
                let (owner, repo) = cloud_sync::parse_repo(&repo)?;
                let now = cloud_sync::unix_now_secs();
                let device = cloud_sync::device_name();
                let snapshot = cloud_sync::build_local_snapshot(
                    &config_toml,
                    &workspaces,
                    &history_dir,
                    now,
                    &device,
                );
                let local_id = snapshot.content_id();
                if !force {
                    let check = cloud_sync::check_cloud(&owner, &repo, &branch, &token)?;
                    if let (Some(meta), Some(remote_snapshot)) = (check.remote, check.snapshot) {
                        let baseline = state.last_reviewed_remote_id.as_deref().or_else(|| {
                            state
                                .last_synced_remote
                                .as_ref()
                                .map(|remote| remote.snapshot_id.as_str())
                        });
                        if baseline != Some(meta.snapshot_id.as_str()) {
                            let plan = cloud_sync::build_review_plan(
                                &config_toml,
                                &workspaces,
                                &history_dir,
                                &state,
                                &remote_snapshot,
                                meta,
                            )?;
                            if plan.has_changes() {
                                return Ok(CloudPushWorker::Conflict(Box::new(plan)));
                            }
                        }
                    }
                }
                let meta =
                    cloud_sync::push_cloud(&owner, &repo, &branch, &token, &snapshot, force)?;
                Ok(CloudPushWorker::Done {
                    local_id,
                    meta,
                    snapshot: Box::new(snapshot),
                })
            })();
            let outcome = match result {
                Ok(CloudPushWorker::Done {
                    local_id,
                    meta,
                    snapshot,
                }) => CloudSyncOutcome::Pushed(Ok((local_id, meta, *snapshot))),
                Ok(CloudPushWorker::Conflict(plan)) => CloudSyncOutcome::PushConflict(plan),
                Err(err) => CloudSyncOutcome::Pushed(Err(err)),
            };
            let _ = tx.send(outcome);
            POLL_WAKE.notify();
        });
        self.cloud_sync_job = Some(CloudSyncJob {
            kind: CloudSyncJobKind::Push,
            silent: false,
            rx,
        });
        self.cloud_sync_error = None;
        self.notice = Some(if force {
            "Force pushing settings to cloud…".to_string()
        } else {
            "Pushing settings to cloud…".to_string()
        });
        cx.notify();
    }

    fn start_cloud_pull(&mut self, cx: &mut Context<Self>) {
        if self.cloud_sync_job.is_some() {
            self.notice = Some("Cloud sync job already in progress…".to_string());
            cx.notify();
            return;
        }
        let state = self.cloud_sync_state.clone();
        if !state.configured() {
            self.cloud_sync_error = Some("Configure cloud sync first".to_string());
            self.open_cloud_sync_form(cx);
            return;
        }
        let (config_toml, workspaces) = match self.cloud_sync_inputs() {
            Ok(inputs) => inputs,
            Err(err) => {
                self.cloud_sync_error = Some(err);
                cx.notify();
                return;
            }
        };
        let repo = state.repo.clone();
        let branch = state.branch_or_main().to_string();
        let history_dir = session::history_dir();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = (|| -> Result<Box<cloud_sync::ReviewPlan>, String> {
                let token = cloud_sync::load_token()?.ok_or_else(|| {
                    "No GitHub token configured. Use Configure… to add one.".to_string()
                })?;
                let (owner, repo) = cloud_sync::parse_repo(&repo)?;
                let pulled =
                    cloud_sync::pull_cloud(&owner, &repo, &branch, &token)?.ok_or_else(|| {
                        "No cloud backup found yet. Push from a device first.".to_string()
                    })?;
                let plan = cloud_sync::build_review_plan(
                    &config_toml,
                    &workspaces,
                    &history_dir,
                    &state,
                    &pulled.snapshot,
                    pulled.meta,
                )?;
                Ok(Box::new(plan))
            })();
            let _ = tx.send(CloudSyncOutcome::Reviewed(result));
            POLL_WAKE.notify();
        });
        self.cloud_sync_job = Some(CloudSyncJob {
            kind: CloudSyncJobKind::Pull,
            silent: false,
            rx,
        });
        self.cloud_sync_error = None;
        self.notice = Some("Fetching cloud backup for review…".to_string());
        cx.notify();
    }

    fn start_github_login(&mut self, cx: &mut Context<Self>) {
        if self.cloud_sync_login_job.is_some() || self.cloud_sync_login_modal.is_some() {
            return;
        }
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_thread = Arc::clone(&cancel);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let device = match cloud_sync::start_device_flow() {
                Ok(device) => {
                    let _ = tx.send(CloudLoginOutcome::CodeReady(device.clone()));
                    device
                }
                Err(err) => {
                    let _ = tx.send(CloudLoginOutcome::Completed(Err(err)));
                    return;
                }
            };
            let mut interval = device.interval.max(5);
            let deadline = cloud_sync::unix_now_secs().saturating_add(device.expires_in);
            loop {
                if cancel_thread.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                if cloud_sync::unix_now_secs() >= deadline {
                    let _ = tx.send(CloudLoginOutcome::Completed(Err(
                        "GitHub sign-in code expired. Click Sign in with GitHub again.".to_string(),
                    )));
                    return;
                }
                let sleep_until = Instant::now() + Duration::from_secs(interval);
                loop {
                    if cancel_thread.load(std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    let now = Instant::now();
                    if now >= sleep_until {
                        break;
                    }
                    let step = sleep_until
                        .saturating_duration_since(now)
                        .min(Duration::from_millis(250));
                    std::thread::sleep(step);
                    if cloud_sync::unix_now_secs() >= deadline {
                        break;
                    }
                }
                if cloud_sync::unix_now_secs() >= deadline {
                    let _ = tx.send(CloudLoginOutcome::Completed(Err(
                        "GitHub sign-in code expired. Click Sign in with GitHub again.".to_string(),
                    )));
                    return;
                }
                match cloud_sync::poll_device_flow(&device.device_code) {
                    Ok(cloud_sync::DevicePoll::Pending) => {}
                    Ok(cloud_sync::DevicePoll::SlowDown(new_interval)) => {
                        interval = if new_interval > 0 {
                            interval.max(new_interval)
                        } else {
                            interval.saturating_add(5)
                        };
                    }
                    Ok(cloud_sync::DevicePoll::Authorized(credential)) => {
                        let outcome = cloud_sync::complete_oauth_login(credential);
                        let _ = tx.send(CloudLoginOutcome::Completed(outcome));
                        return;
                    }
                    Ok(cloud_sync::DevicePoll::Denied) => {
                        let _ = tx.send(CloudLoginOutcome::Completed(Err(
                            "GitHub authorization was cancelled.".to_string(),
                        )));
                        return;
                    }
                    Ok(cloud_sync::DevicePoll::Expired) => {
                        let _ = tx.send(CloudLoginOutcome::Completed(Err(
                            "GitHub sign-in code expired. Click Sign in with GitHub again."
                                .to_string(),
                        )));
                        return;
                    }
                    Err(err) => {
                        let _ = tx.send(CloudLoginOutcome::Completed(Err(err)));
                        return;
                    }
                }
            }
        });
        self.cloud_sync_login_job = Some(CloudLoginJob { cancel, rx });
        self.cloud_sync_login_modal = None;
        self.cloud_sync_error = None;
        self.notice = Some("Starting GitHub sign-in…".to_string());
        cx.notify();
    }

    fn cancel_github_login(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.cloud_sync_login_job.take() {
            job.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.cloud_sync_login_modal = None;
        self.cloud_sync_error = None;
        self.notice = Some("GitHub sign-in cancelled".to_string());
        cx.notify();
    }

    fn poll_cloud_login(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(job) = self.cloud_sync_login_job.as_ref() else {
            return false;
        };
        let received = match job.rx.try_recv() {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.cloud_sync_login_job = None;
                self.cloud_sync_login_modal = None;
                self.cloud_sync_error = Some("GitHub sign-in ended unexpectedly".to_string());
                self.notice = None;
                cx.notify();
                return true;
            }
        };
        match received {
            CloudLoginOutcome::CodeReady(device) => {
                self.cloud_sync_login_modal = Some(CloudLoginUi {
                    user_code: device.user_code,
                    verification_uri: device.verification_uri,
                    expires_at: cloud_sync::unix_now_secs().saturating_add(device.expires_in),
                });
                self.notice = Some("Waiting for GitHub authorization…".to_string());
                cx.notify();
                true
            }
            CloudLoginOutcome::Completed(result) => {
                self.cloud_sync_login_job = None;
                self.cloud_sync_login_modal = None;
                match result {
                    Ok(setup) => self.finish_github_login(setup, cx),
                    Err(err) => {
                        self.cloud_sync_error = Some(err);
                        self.notice = None;
                        cx.notify();
                    }
                }
                true
            }
        }
    }

    fn finish_github_login(&mut self, setup: cloud_sync::LoginSetup, cx: &mut Context<Self>) {
        let fresh = !self.config_path.exists() && session::load_workspace_store().is_empty();
        let now = cloud_sync::unix_now_secs();
        let changed_target = self.cloud_sync_state.repo != setup.repo
            || self.cloud_sync_state.branch_or_main() != setup.branch.as_str();
        let mut state = self.cloud_sync_state.clone();
        state.repo = setup.repo.clone();
        state.branch = setup.branch.clone();
        state.github_login = Some(setup.login.clone());
        if changed_target {
            state.last_synced_local_id = None;
            state.last_synced_remote = None;
            state.last_checked_remote = None;
            state.last_reviewed_remote_id = None;
            state.last_checked_at = None;
            state.last_push_at = None;
            state.last_pull_at = None;
            cloud_sync::clear_base();
        }
        if setup.check_error.is_none() {
            state.last_checked_at = Some(now);
            state.last_checked_remote = setup.remote.clone();
        }
        let save_error = cloud_sync::save_state(&state).err();
        self.cloud_sync_state = state;
        self.cloud_sync_error = setup
            .check_error
            .clone()
            .or_else(|| save_error.map(|err| format!("Could not save sync state: {err}")));
        self.cloud_sync_local_id = match self.cloud_sync_inputs() {
            Ok((config_toml, workspaces)) => Some(cloud_sync::local_snapshot_id(
                &config_toml,
                &workspaces,
                &session::history_dir(),
            )),
            Err(err) => {
                if self.cloud_sync_error.is_none() {
                    self.cloud_sync_error = Some(err);
                }
                None
            }
        };
        if self.cloud_sync_error.is_some() {
            self.notice = Some(format!(
                "Signed in as @{} · repository {}",
                setup.login, setup.repo
            ));
            cx.notify();
            return;
        }
        match setup.remote {
            None => {
                self.notice = Some(format!(
                    "Signed in as @{} · created/using {} · pushing initial backup…",
                    setup.login, setup.repo
                ));
                self.start_cloud_push(cx, false);
            }
            Some(remote) if fresh => {
                self.notice = Some(format!(
                    "Signed in as @{} · restoring cloud backup from {}…",
                    setup.login, remote.device
                ));
                self.start_cloud_pull(cx);
            }
            Some(remote) => {
                self.notice = Some(format!(
                    "Signed in as @{} · cloud backup from {} at {} is available (Pull to restore or Push to overwrite)",
                    setup.login,
                    remote.device,
                    cloud_sync::format_time(remote.pushed_at)
                ));
                cx.notify();
            }
        }
    }

    fn sign_out_github(&mut self, cx: &mut Context<Self>) {
        if self.cloud_sync_job.is_some() {
            self.notice =
                Some("Cloud sync job in progress; try again when it finishes".to_string());
            cx.notify();
            return;
        }
        if let Err(err) = cloud_sync::clear_credential() {
            self.cloud_sync_error = Some(err);
            cx.notify();
            return;
        }
        if let Some(job) = self.cloud_sync_login_job.take() {
            job.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.cloud_sync_login_modal = None;
        let mut state = self.cloud_sync_state.clone();
        state.repo.clear();
        state.branch = "main".to_string();
        state.github_login = None;
        state.last_synced_local_id = None;
        state.last_synced_remote = None;
        state.last_checked_remote = None;
        state.last_reviewed_remote_id = None;
        state.last_checked_at = None;
        state.last_push_at = None;
        state.last_pull_at = None;
        cloud_sync::clear_base();
        let save_error = cloud_sync::save_state(&state).err();
        self.cloud_sync_state = state;
        self.cloud_sync_local_id = None;
        self.cloud_sync_error = save_error.map(|err| format!("Could not save sync state: {err}"));
        self.notice = Some("Signed out of GitHub".to_string());
        cx.notify();
    }

    fn poll_cloud_sync(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(job) = self.cloud_sync_job.as_ref() else {
            return false;
        };
        let kind = job.kind;
        let silent = job.silent;
        let received = match job.rx.try_recv() {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.cloud_sync_job = None;
                if !silent {
                    self.cloud_sync_error = Some("Cloud sync job ended unexpectedly".to_string());
                }
                cx.notify();
                return true;
            }
        };
        self.cloud_sync_job = None;
        let now = cloud_sync::unix_now_secs();
        match (kind, received) {
            (CloudSyncJobKind::Check, CloudSyncOutcome::Checked { local_id, result }) => {
                self.cloud_sync_local_id = local_id;
                match result {
                    Ok(check) => {
                        let save_error = {
                            let mut state = self.cloud_sync_state.clone();
                            state.last_checked_at = Some(now);
                            state.last_checked_remote = check.remote.clone();
                            let err = cloud_sync::save_state(&state).err();
                            self.cloud_sync_state = state;
                            err
                        };
                        self.cloud_sync_error =
                            save_error.map(|err| format!("Could not save sync state: {err}"));
                        match self.cloud_sync_state.last_checked_remote.as_ref() {
                            Some(remote) => {
                                self.notice = Some(format!(
                                    "Cloud backup found: pushed from {} at {}",
                                    remote.device,
                                    cloud_sync::format_time(remote.pushed_at)
                                ))
                            }
                            None => {
                                self.notice = Some("No cloud backup found yet".to_string());
                            }
                        }
                        if let Some(plan) = check.plan {
                            let remote_id = plan.remote.content_id();
                            let already_reviewed =
                                self.cloud_sync_state.last_reviewed_remote_id.as_deref()
                                    == Some(remote_id.as_str());
                            if plan.has_changes() && !already_reviewed {
                                let purpose = if silent {
                                    CloudReviewPurpose::StartupCheck
                                } else {
                                    CloudReviewPurpose::ManualCheck
                                };
                                self.open_cloud_review(plan, purpose, cx);
                            } else if !silent && !plan.has_changes() {
                                self.notice = Some("In sync with cloud".to_string());
                            } else if !silent && plan.has_changes() {
                                self.notice = Some(
                                    "Cloud backup was reviewed previously — click Pull to review it again"
                                        .to_string(),
                                );
                            }
                        }
                    }
                    Err(err) => {
                        if !silent {
                            self.cloud_sync_error = Some(err);
                            self.notice = None;
                        }
                    }
                }
            }
            (CloudSyncJobKind::Push, CloudSyncOutcome::Pushed(Ok((local_id, meta, snapshot)))) => {
                let base_error = cloud_sync::save_base(&snapshot).err();
                let save_error = {
                    let mut state = self.cloud_sync_state.clone();
                    state.last_synced_local_id = Some(local_id.clone());
                    state.last_synced_remote = Some(meta.clone());
                    state.last_checked_remote = Some(meta.clone());
                    state.last_reviewed_remote_id = Some(meta.snapshot_id.clone());
                    state.last_checked_at = Some(now);
                    state.last_push_at = Some(now);
                    let err = cloud_sync::save_state(&state).err();
                    self.cloud_sync_state = state;
                    err
                };
                self.cloud_sync_local_id = Some(local_id);
                self.cloud_sync_error = save_error
                    .map(|err| format!("Could not save sync state: {err}"))
                    .or_else(|| base_error.map(|err| format!("Could not save sync base: {err}")));
                self.notice = Some(format!(
                    "Pushed to cloud · {} · {}",
                    self.cloud_sync_state.repo,
                    cloud_sync::format_time(meta.pushed_at)
                ));
                if self.quit_after_push {
                    self.quit_after_push = false;
                    self.save_session();
                    cx.quit();
                    return true;
                }
            }
            (CloudSyncJobKind::Push, CloudSyncOutcome::Pushed(Err(err))) => {
                self.cloud_sync_error = Some(format!("Push failed: {err}"));
                self.notice = None;
                self.quit_after_push = false;
            }
            (CloudSyncJobKind::Push, CloudSyncOutcome::PushConflict(plan)) => {
                let mut state = self.cloud_sync_state.clone();
                state.last_checked_remote = Some(plan.remote_meta.clone());
                state.last_checked_at = Some(now);
                let save_error = cloud_sync::save_state(&state).err();
                self.cloud_sync_state = state;
                self.cloud_sync_error =
                    save_error.map(|err| format!("Could not save sync state: {err}"));
                self.notice =
                    Some("Cloud changed since last sync — review before pushing".to_string());
                self.open_cloud_review(plan, CloudReviewPurpose::PushConflict, cx);
            }
            (CloudSyncJobKind::Pull, CloudSyncOutcome::Reviewed(Ok(plan))) => {
                let remote_id = plan.remote.content_id();
                let mut state = self.cloud_sync_state.clone();
                state.last_checked_remote = Some(plan.remote_meta.clone());
                state.last_checked_at = Some(now);
                if !plan.has_changes() {
                    state.last_reviewed_remote_id = Some(remote_id);
                }
                let save_error = cloud_sync::save_state(&state).err();
                self.cloud_sync_state = state;
                self.cloud_sync_error =
                    save_error.map(|err| format!("Could not save sync state: {err}"));
                if plan.has_changes() {
                    self.open_cloud_review(plan, CloudReviewPurpose::Pull, cx);
                } else {
                    self.notice = Some("Already up to date with cloud".to_string());
                }
            }
            (CloudSyncJobKind::Pull, CloudSyncOutcome::Reviewed(Err(err))) => {
                self.cloud_sync_error = Some(format!("Pull failed: {err}"));
                self.notice = None;
            }
            _ => {}
        }
        cx.notify();
        true
    }

    fn restore_close_deletions(&mut self, cx: &mut Context<Self>) {
        let Some(base) = cloud_sync::load_base() else {
            self.close_review = None;
            cx.notify();
            return;
        };
        let workspaces = session::load_workspace_store();
        let restored = cloud_sync::restore_local_deletions(&base, &workspaces);
        if restored != workspaces {
            match session::save_workspace_store(&restored) {
                Ok(()) => {
                    self.active_workspace = None;
                    self.last_workspace = None;
                    self.last_session = None;
                    self.notice =
                        Some("Restored locally deleted workspaces/tabs/panes".to_string());
                }
                Err(err) => {
                    self.notice = Some(format!("Could not restore deletions: {err}"));
                }
            }
        }
        self.close_review = None;
        cx.notify();
    }

    fn prepare_close_review(&mut self) -> Option<CloseReviewUi> {
        if !self.cloud_sync_state.configured() {
            return None;
        }
        let (config_toml, workspaces) = self.cloud_sync_inputs().ok()?;
        let history_dir = session::history_dir();
        let local =
            cloud_sync::build_local_snapshot(&config_toml, &workspaces, &history_dir, 0, "");
        let local_id = local.content_id();
        let mut lines = Vec::new();
        let mut structural = false;
        if let Some(base) = cloud_sync::load_base() {
            lines = cloud_sync::describe_local_changes(Some(&base), &local);
            structural = lines
                .iter()
                .any(|line| !line.starts_with("Command history changed locally"));
        } else if self.cloud_sync_state.last_synced_local_id.as_deref() != Some(local_id.as_str()) {
            lines.push("Local settings, workspaces or history have not been pushed".to_string());
            structural = true;
        }
        if self.cloud_review.is_some() {
            lines.push("Cloud updates are waiting for review".to_string());
            structural = true;
        }
        if !structural || lines.is_empty() {
            None
        } else {
            Some(CloseReviewUi {
                lines,
                can_push: true,
            })
        }
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.persist_session {
            self.perform_close(window, cx);
            return true;
        }
        if self.close_review.is_some() {
            return false;
        }
        if let Some(ui) = self.prepare_close_review() {
            self.close_review = Some(ui);
            cx.notify();
            return false;
        }
        self.perform_close(window, cx);
        true
    }

    fn perform_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_review = None;
        self.save_session();
        if self.persist_session {
            cx.quit();
        } else {
            self.shutdown_all_panes();
            let _ = std::fs::remove_file(&self.session_path);
            window.remove_window();
        }
    }

    fn cycle_tab_position(&mut self, cx: &mut Context<Self>) {
        self.config.tabs.position = self.config.tabs.position.next();
        self.persist_config();
        cx.notify();
    }

    fn toggle_compact_tabs(&mut self, cx: &mut Context<Self>) {
        self.config.tabs.compact = !self.config.tabs.compact;
        self.persist_config();
        cx.notify();
    }

    fn open_triggers_form(&mut self, cx: &mut Context<Self>) {
        let value = self
            .config
            .triggers
            .iter()
            .map(|trigger| {
                format!(
                    "{}|{}|{}|{}|{}",
                    trigger.pattern,
                    trigger.action.label(),
                    trigger.enabled,
                    trigger.title,
                    trigger.body
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        self.open_settings_form(
            ConfigForm {
                kind: FormKind::Triggers,
                title: "Output triggers".to_string(),
                fields: vec![FormField {
                    label: "Triggers",
                    value,
                }],
                active: 0,
                error: None,
            },
            cx,
        );
    }

    fn open_tab_colors_form(&mut self, cx: &mut Context<Self>) {
        self.open_settings_form(
            ConfigForm {
                kind: FormKind::TabColors,
                title: "Tab bar colors".to_string(),
                fields: vec![
                    FormField {
                        label: "Active bg",
                        value: self.config.tabs.active_color.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Inactive bg",
                        value: self.config.tabs.inactive_color.clone().unwrap_or_default(),
                    },
                ],
                active: 0,
                error: None,
            },
            cx,
        );
    }

    fn open_hotkey_form(&mut self, cx: &mut Context<Self>) {
        self.open_settings_form(
            ConfigForm {
                kind: FormKind::Hotkey,
                title: "Global hotkey".to_string(),
                fields: vec![FormField {
                    label: "Chord",
                    value: self.config.window.hotkey.clone().unwrap_or_default(),
                }],
                active: 0,
                error: None,
            },
            cx,
        );
    }

    fn open_transfer_form(&mut self, upload: bool, cx: &mut Context<Self>) {
        let profile = self
            .active()
            .profile
            .clone()
            .unwrap_or_else(|| aspi_k_config::active_profile(&self.config).0);
        let target = aspi_k_config::profile_named(&self.config, Some(&profile));
        if !target.is_ssh() {
            self.notice = Some("Focused pane is not an SSH profile".to_string());
            cx.notify();
            return;
        }
        let title = if upload {
            format!("Upload file via {profile}")
        } else {
            format!("Download file via {profile}")
        };
        self.open_settings_form(
            ConfigForm {
                kind: FormKind::Transfer { profile, upload },
                title,
                fields: vec![
                    FormField {
                        label: "Local path(s)",
                        value: String::new(),
                    },
                    FormField {
                        label: "Remote path",
                        value: String::new(),
                    },
                ],
                active: 0,
                error: None,
            },
            cx,
        );
    }

    fn poll_transfer(&mut self) -> bool {
        let Some(rx) = self.transfer_rx.as_ref() else {
            return false;
        };
        match rx.try_recv() {
            Ok(Ok(message)) => {
                self.notice = Some(message);
                self.transfer_rx = None;
                true
            }
            Ok(Err(err)) => {
                self.notice = Some(format!("Remote transfer failed: {err}"));
                self.transfer_rx = None;
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.transfer_rx = None;
                true
            }
        }
    }

    fn handle_ipc_commands(&mut self, cx: &mut Context<Self>) -> bool {
        let requests = ipc_take();
        if requests.is_empty() {
            return false;
        }
        for request in requests {
            let command = request.command;
            let (name, arg) = command
                .split_once('\t')
                .map_or((command.as_str(), None), |(name, arg)| (name, Some(arg)));
            let response = match name {
                "new-tab" => {
                    let profile = arg.map(str::trim).filter(|name| !name.is_empty());
                    if let Some(profile) = profile
                        && profile != "default"
                        && !self.config.profiles.contains_key(profile)
                    {
                        format!("error\tunknown profile {profile:?}\n")
                    } else {
                        self.open_tab_with_profile(profile, cx);
                        "ok\n".to_string()
                    }
                }
                "new-window" => {
                    self.open_new_window(cx);
                    "ok\n".to_string()
                }
                "list-tabs" => {
                    let mut out = format!("active\t{}\n", self.active);
                    for (index, tab) in self.tabs.iter().enumerate() {
                        let title = tab.title().replace(['\t', '\n', '\r'], " ");
                        out.push_str(&format!("tab\t{index}\t{title}\n"));
                    }
                    out
                }
                "focus-tab" => match arg.and_then(|v| v.trim().parse::<usize>().ok()) {
                    Some(number) if number >= 1 && number <= self.tabs.len() => {
                        self.switch_tab(number - 1, cx);
                        "ok\n".to_string()
                    }
                    _ => "error\tinvalid tab index (1-based)\n".to_string(),
                },
                "close-tab" => {
                    let index = match arg.and_then(|v| v.trim().parse::<usize>().ok()) {
                        Some(number) if number >= 1 => Some(number - 1),
                        Some(_) => {
                            if let Some(reply) = request.reply {
                                let _ = reply.send("error\tinvalid tab index (1-based)\n".into());
                            }
                            continue;
                        }
                        None => Some(self.active),
                    };
                    match index {
                        Some(index) if index < self.tabs.len() => {
                            self.close_tab_force(index, cx);
                            "ok\n".to_string()
                        }
                        _ => "error\tinvalid tab index (1-based)\n".to_string(),
                    }
                }
                "close-window" => {
                    CLOSE_WINDOW_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
                    "ok\n".to_string()
                }
                "send-text" => match arg.and_then(ipc_b64_decode) {
                    Some(bytes) => {
                        self.write_input(&bytes);
                        self.last_input = Instant::now();
                        cx.notify();
                        "ok\n".to_string()
                    }
                    None => "error\tinvalid base64 text\n".to_string(),
                },
                "toggle" => {
                    TOGGLE_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
                    "ok\n".to_string()
                }
                other => {
                    if stats_enabled() {
                        eprintln!("aspi-k ipc: unknown command {other:?}");
                    }
                    format!("error\tunknown command {other:?}\n")
                }
            };
            if let Some(reply) = request.reply {
                let _ = reply.send(response);
            }
        }
        true
    }

    fn open_hints(&mut self, cx: &mut Context<Self>) {
        let targets = self.collect_hint_targets();
        if targets.is_empty() {
            self.notice = Some("No links or paths visible on this screen".to_string());
            cx.notify();
            return;
        }
        self.hints = Some(HintsState {
            targets,
            typed: String::new(),
        });
        cx.notify();
    }

    fn collect_hint_targets(&self) -> Vec<HintTarget> {
        let pane = self.active();
        let snapshot = &pane.snapshot;
        let mut targets = Vec::new();
        let mut used: Vec<(usize, usize, usize)> = Vec::new();
        for span in pane.term.visible_links() {
            if let Some(uri) = pane.term.hyperlink_at(span.row, span.start) {
                used.push((span.row, span.start, span.end));
                targets.push(HintTarget {
                    label: String::new(),
                    row: span.row,
                    start: span.start,
                    target: uri.to_string(),
                });
            }
        }
        for row in 0..snapshot.rows {
            let text = snapshot.row_text(row);
            for (start, end, target) in scan_row_hints(&text) {
                if used.iter().any(|(used_row, used_start, used_end)| {
                    *used_row == row && start < *used_end && end > *used_start
                }) {
                    continue;
                }
                used.push((row, start, end));
                targets.push(HintTarget {
                    label: String::new(),
                    row,
                    start,
                    target,
                });
                if targets.len() >= 200 {
                    break;
                }
            }
            if targets.len() >= 200 {
                break;
            }
        }
        for (index, target) in targets.iter_mut().enumerate() {
            target.label = hint_label(index);
        }
        targets
    }

    fn handle_hint_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.hints.is_none() {
            return false;
        }
        match key {
            "escape" => {
                self.hints = None;
                cx.notify();
                true
            }
            "backspace" => {
                if let Some(hints) = &mut self.hints {
                    hints.typed.pop();
                }
                cx.notify();
                true
            }
            _ => {
                let mut chars = key.chars();
                let ch = match (chars.next(), chars.next()) {
                    (Some(ch), None) if ch.is_ascii_alphabetic() => ch.to_ascii_lowercase(),
                    _ => return true,
                };
                let open = {
                    let Some(hints) = &mut self.hints else {
                        return false;
                    };
                    hints.typed.push(ch);
                    let typed = hints.typed.clone();
                    if let Some(target) = hints.targets.iter().find(|t| t.label == typed).cloned() {
                        Some(target.target)
                    } else {
                        if !hints.targets.iter().any(|t| t.label.starts_with(&typed)) {
                            hints.typed.clear();
                        }
                        None
                    }
                };
                if let Some(target) = open {
                    self.hints = None;
                    if target.starts_with("http://")
                        || target.starts_with("https://")
                        || target.starts_with("file://")
                        || target.starts_with("www.")
                    {
                        open_uri(&target);
                    } else {
                        open_external(&expand_tilde(&target));
                    }
                }
                cx.notify();
                true
            }
        }
    }

    fn paste_text_now(&mut self, text: &str, cx: &mut Context<Self>) {
        self.write_text_input(text);
        self.last_input = Instant::now();
        cx.notify();
    }

    fn request_paste(&mut self, text: String, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        if text.contains('\n') || text.contains('\r') {
            let lines = text.lines().count().max(1);
            self.confirm = Some(ConfirmPrompt {
                action: ConfirmAction::Paste(text),
                message: format!("Paste {lines} lines into the terminal?"),
            });
            cx.notify();
        } else {
            self.paste_text_now(&text, cx);
        }
    }

    fn jump_prompt(&mut self, forward: bool, cx: &mut Context<Self>) {
        let palette = self.palette;
        let tab = self.active_mut();
        if tab.term.jump_to_prompt(forward) {
            tab.refresh(&palette);
            cx.notify();
        }
    }

    fn select_last_output(&mut self, cx: &mut Context<Self>) {
        let palette = self.palette;
        let tab = self.active_mut();
        let Some(command) = tab.term.last_command().cloned() else {
            self.notice = Some("No OSC 133 command block yet".to_string());
            cx.notify();
            return;
        };
        if tab.term.select_command_output(&command) {
            tab.refresh(&palette);
            cx.notify();
        } else {
            self.notice = Some("Last command has no output range yet".to_string());
            cx.notify();
        }
    }

    fn open_copy_mode(&mut self, cx: &mut Context<Self>) {
        let palette = self.palette;
        let tab = self.active_mut();
        let (row, col) = tab.term.cursor();
        let rows = tab.term.rows();
        let cols = tab.term.cols();
        let cursor = (
            row.min(rows.saturating_sub(1)),
            col.min(cols.saturating_sub(1)),
        );
        tab.term.selection_start(cursor.0, cursor.1);
        tab.term.selection_update(cursor.0, cursor.1);
        tab.refresh(&palette);
        self.copy_mode = Some(CopyModeState {
            anchor: cursor,
            cursor,
        });
        cx.notify();
    }

    fn handle_copy_mode_key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) {
        let key = keystroke.key.to_ascii_lowercase();
        let shift = keystroke.modifiers.shift;
        let finish = |app: &mut Self, clear: bool, cx: &mut Context<Self>| {
            if clear {
                app.active_mut().term.selection_clear();
            }
            app.copy_mode = None;
            cx.notify();
        };
        match key.as_str() {
            "escape" => {
                finish(self, true, cx);
                return;
            }
            "q" => {
                finish(self, false, cx);
                return;
            }
            "y" | "enter" => {
                if let Some(text) = self.active().term.selection_text() {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
                finish(self, false, cx);
                return;
            }
            _ => {}
        }
        let Some(mut state) = self.copy_mode.clone() else {
            return;
        };
        let (rows, cols) = {
            let term = &self.active().term;
            (term.rows(), term.cols())
        };
        let (mut row, mut col) = state.cursor;
        let moved = match key.as_str() {
            "h" | "left" => {
                col = col.saturating_sub(1);
                true
            }
            "l" | "right" => {
                col = (col + 1).min(cols.saturating_sub(1));
                true
            }
            "k" | "up" => {
                row = row.saturating_sub(1);
                true
            }
            "j" | "down" => {
                row = (row + 1).min(rows.saturating_sub(1));
                true
            }
            "0" | "home" => {
                col = 0;
                true
            }
            "$" | "end" => {
                col = cols.saturating_sub(1);
                true
            }
            "g" => {
                row = if shift { rows.saturating_sub(1) } else { 0 };
                true
            }
            "w" => {
                let row_text = self.active().snapshot.row_text(row);
                let chars: Vec<char> = row_text.chars().collect();
                col = (col + 1).min(cols.saturating_sub(1));
                while col < chars.len() && !chars[col].is_whitespace() {
                    col += 1;
                }
                while col < chars.len() && chars[col].is_whitespace() {
                    col += 1;
                }
                col = col.min(cols.saturating_sub(1));
                true
            }
            "b" => {
                let row_text = self.active().snapshot.row_text(row);
                let chars: Vec<char> = row_text.chars().collect();
                col = col.saturating_sub(1);
                while col > 0 && col < chars.len() && !chars[col].is_whitespace() {
                    col -= 1;
                }
                while col > 0 && col < chars.len() && chars[col].is_whitespace() {
                    col -= 1;
                }
                true
            }
            "v" => {
                state.anchor = state.cursor;
                true
            }
            _ => false,
        };
        if !moved {
            cx.notify();
            return;
        }
        state.cursor = (
            row.min(rows.saturating_sub(1)),
            col.min(cols.saturating_sub(1)),
        );
        self.copy_mode = Some(state.clone());
        let palette = self.palette;
        let tab = self.active_mut();
        tab.term.selection_start(state.anchor.0, state.anchor.1);
        tab.term.selection_update(state.cursor.0, state.cursor.1);
        tab.refresh(&palette);
        cx.notify();
    }

    fn toggle_logging(&mut self, cx: &mut Context<Self>) {
        let dir = self
            .config_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("logs");
        let pane = self.active_mut();
        if let Some(file) = pane.log_file.take() {
            drop(file);
            let path = pane.log_path.take();
            self.notice = Some(match path {
                Some(path) => format!("Stopped session logging ({})", path.display()),
                None => "Stopped session logging".to_string(),
            });
            cx.notify();
            return;
        }
        let result = (|| -> Result<std::path::PathBuf, String> {
            std::fs::create_dir_all(&dir)
                .map_err(|err| format!("could not create {}: {err}", dir.display()))?;
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs());
            let path = dir.join(format!("aspi-k-{stamp}-{}.log", std::process::id()));
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|err| format!("could not open {}: {err}", path.display()))?;
            pane.log_file = Some(file);
            pane.log_path = Some(path.clone());
            Ok(path)
        })();
        match result {
            Ok(path) => {
                self.notice = Some(format!("Session logging to {}", path.display()));
                cx.notify();
            }
            Err(err) => {
                self.config_error = Some(format!("Session logging: {err}"));
                cx.notify();
            }
        }
    }

    fn remember_search(&mut self) {
        if let Some(state) = &self.search {
            let query = state.query.trim().to_string();
            if !query.is_empty() {
                self.search_history.retain(|existing| existing != &query);
                self.search_history.push(query);
                if self.search_history.len() > 20 {
                    self.search_history.remove(0);
                }
            }
        }
    }

    fn search_history_step(&mut self, older: bool, cx: &mut Context<Self>) {
        let history = self.search_history.clone();
        if history.is_empty() {
            return;
        }
        let Some(state) = &mut self.search else {
            return;
        };
        match (older, state.history_pos) {
            (true, None) => {
                let pos = history.len() - 1;
                state.history_pos = Some(pos);
                state.query = history[pos].clone();
            }
            (true, Some(pos)) => {
                let next = pos.saturating_sub(1);
                state.history_pos = Some(next);
                state.query = history[next].clone();
            }
            (false, Some(pos)) if pos + 1 < history.len() => {
                state.history_pos = Some(pos + 1);
                state.query = history[pos + 1].clone();
            }
            (false, Some(_)) => {
                state.history_pos = None;
                state.query.clear();
            }
            (false, None) => return,
        }
        self.run_search(cx);
    }

    fn move_profile(&mut self, name: &str, delta: isize, cx: &mut Context<Self>) {
        self.config.normalize();
        let Some(index) = self
            .config
            .profile_order
            .iter()
            .position(|existing| existing == name)
        else {
            return;
        };
        let target = index as isize + delta;
        if target < 0 || target as usize >= self.config.profile_order.len() {
            return;
        }
        self.config.profile_order.swap(index, target as usize);
        self.persist_config();
        cx.notify();
    }

    fn duplicate_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(profile) = self.config.profiles.get(name).cloned() else {
            return;
        };
        let mut candidate = format!("{name}-copy");
        let mut n = 2;
        while self.config.profiles.contains_key(&candidate) {
            candidate = format!("{name}-copy-{n}");
            n += 1;
        }
        self.config.profiles.insert(candidate.clone(), profile);
        self.config.normalize();
        self.persist_config();
        if stats_enabled() {
            eprintln!("aspi-k profile: duplicated {name:?} -> {candidate:?}");
        }
        cx.notify();
    }

    fn toggle_ligatures(&mut self, cx: &mut Context<Self>) {
        self.config.font.ligatures = !self.config.font.ligatures;
        self.persist_config();
        cx.notify();
    }

    fn step_opacity(&mut self, delta: f32, cx: &mut Context<Self>) {
        let next = (self.config.window.opacity + delta).clamp(0.2, 1.0);
        self.config.window.opacity = (next * 100.0).round() / 100.0;
        self.persist_config();
        cx.notify();
    }

    fn toggle_window_blur(&mut self, cx: &mut Context<Self>) {
        self.config.window.blur = !self.config.window.blur;
        self.persist_config();
        cx.notify();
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
                .role(Role::Button)
                .aria_label(format!("{label}: {suffix}"))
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

    /// Open the modal multi-field editor.
    fn open_settings_form(&mut self, form: ConfigForm, cx: &mut Context<Self>) {
        self.form = Some(form);
        cx.notify();
    }

    fn open_profile_form(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        let existing = name
            .as_deref()
            .and_then(|name| self.config.profiles.get(name).map(|p| (name, p)));
        let (title, original, fields) = if let Some((name, profile)) = existing {
            (
                format!("Edit profile: {name}"),
                Some(name.to_string()),
                vec![
                    FormField {
                        label: "Name",
                        value: name.to_string(),
                    },
                    FormField {
                        label: "Shell",
                        value: profile.shell.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "SSH target",
                        value: profile.ssh.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Remote command",
                        value: profile.remote_command.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Args",
                        value: profile.args.join(" "),
                    },
                    FormField {
                        label: "Working dir",
                        value: profile.cwd.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Env",
                        value: format_env(&profile.env),
                    },
                    FormField {
                        label: "Serial device",
                        value: profile.serial.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Baud",
                        value: profile
                            .baud
                            .map(|baud| baud.to_string())
                            .unwrap_or_default(),
                    },
                    FormField {
                        label: "Forwards",
                        value: profile.forwards.join(", "),
                    },
                    FormField {
                        label: "Group",
                        value: profile.group.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Jump host",
                        value: profile.jump.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Startup cmds",
                        value: format_startup_commands_form(&profile.startup_commands),
                    },
                    FormField {
                        label: "TCP target",
                        value: profile.tcp.clone().unwrap_or_default(),
                    },
                ],
            )
        } else {
            let pane = self.active_tab().focused();
            let is_ssh = pane.ssh_target.is_some() || pane.serial_device.is_some();
            (
                "New profile".to_string(),
                None,
                vec![
                    FormField {
                        label: "Name",
                        value: String::new(),
                    },
                    FormField {
                        label: "Shell",
                        value: if is_ssh {
                            String::new()
                        } else {
                            pane.shell.clone()
                        },
                    },
                    FormField {
                        label: "SSH target",
                        value: pane.ssh_target.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Remote command",
                        value: String::new(),
                    },
                    FormField {
                        label: "Args",
                        value: String::new(),
                    },
                    FormField {
                        label: "Working dir",
                        value: if is_ssh {
                            String::new()
                        } else {
                            pane.current_cwd().unwrap_or_default()
                        },
                    },
                    FormField {
                        label: "Env",
                        value: String::new(),
                    },
                    FormField {
                        label: "Serial device",
                        value: pane.serial_device.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Baud",
                        value: pane
                            .serial_baud
                            .map(|baud| baud.to_string())
                            .unwrap_or_default(),
                    },
                    FormField {
                        label: "Forwards",
                        value: String::new(),
                    },
                    FormField {
                        label: "Group",
                        value: String::new(),
                    },
                    FormField {
                        label: "Jump host",
                        value: String::new(),
                    },
                    FormField {
                        label: "Startup cmds",
                        value: String::new(),
                    },
                    FormField {
                        label: "TCP target",
                        value: String::new(),
                    },
                ],
            )
        };
        self.open_settings_form(
            ConfigForm {
                kind: FormKind::Profile { original },
                title,
                fields,
                active: 0,
                error: None,
            },
            cx,
        );
    }

    fn open_font_form(&mut self, cx: &mut Context<Self>) {
        self.open_settings_form(
            ConfigForm {
                kind: FormKind::Font,
                title: "Font".to_string(),
                fields: vec![
                    FormField {
                        label: "Family",
                        value: self.config.font.family.clone(),
                    },
                    FormField {
                        label: "Fallbacks",
                        value: self.config.font.fallbacks.join(", "),
                    },
                    FormField {
                        label: "Features",
                        value: self.config.font.features.join(", "),
                    },
                    FormField {
                        label: "Bold family",
                        value: self.config.font.bold_family.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Italic family",
                        value: self.config.font.italic_family.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Bold italic family",
                        value: self
                            .config
                            .font
                            .bold_italic_family
                            .clone()
                            .unwrap_or_default(),
                    },
                    FormField {
                        label: "Minimum contrast",
                        value: format!("{:.2}", self.config.font.minimum_contrast),
                    },
                    FormField {
                        label: "Symbol map",
                        value: self
                            .config
                            .font
                            .symbol_map
                            .iter()
                            .map(|(ranges, family)| format!("{ranges}={family}"))
                            .collect::<Vec<_>>()
                            .join("; "),
                    },
                ],
                active: 0,
                error: None,
            },
            cx,
        );
    }

    fn open_font_picker(&mut self, cx: &mut Context<Self>) {
        let all = cx.text_system().all_font_names();
        let mut names: Vec<String> = all
            .into_iter()
            .filter(|name| {
                let lower = name.to_ascii_lowercase();
                lower.contains("mono")
                    || lower.contains("code")
                    || lower.contains("courier")
                    || lower.contains("consolas")
                    || lower.contains("menlo")
                    || lower.contains("monaco")
                    || lower.contains("fixed")
                    || lower.contains("terminal")
                    || lower.contains("hack")
                    || lower.contains("cascadia")
            })
            .collect();
        let current = self.config.font.family.clone();
        if !names.iter().any(|name| name == &current) {
            names.push(current.clone());
        }
        names.sort();
        names.dedup();
        if names.is_empty() {
            return;
        }
        let selected = names.iter().position(|name| name == &current).unwrap_or(0);
        self.font_picker = Some(FontPickerState { names, selected });
        cx.notify();
    }

    fn apply_font_picker(&mut self, name: String, cx: &mut Context<Self>) {
        self.config.font.family = name;
        self.font_picker = None;
        self.persist_config();
        cx.notify();
    }

    fn open_theme_form(&mut self, active_field: usize, cx: &mut Context<Self>) {
        let o = &self.config.theme.overrides;
        let ansi = o
            .ansi
            .as_ref()
            .map(|colors| colors.join(", "))
            .unwrap_or_default();
        self.open_settings_form(
            ConfigForm {
                kind: FormKind::Theme,
                title: "Theme import & colour overrides".to_string(),
                fields: vec![
                    FormField {
                        label: "Import path",
                        value: self.config.theme.import.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Foreground",
                        value: o.foreground.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Background",
                        value: o.background.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Cursor",
                        value: o.cursor.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "Selection",
                        value: o.selection.clone().unwrap_or_default(),
                    },
                    FormField {
                        label: "ANSI 0-15",
                        value: ansi,
                    },
                    FormField {
                        label: "Light theme",
                        value: self.config.theme.light.clone(),
                    },
                    FormField {
                        label: "Dark theme",
                        value: self.config.theme.dark.clone(),
                    },
                    FormField {
                        label: "Follow system",
                        value: if self.config.theme.follow_system {
                            "true".to_string()
                        } else {
                            "false".to_string()
                        },
                    },
                ],
                active: active_field.min(5),
                error: None,
            },
            cx,
        );
    }

    fn submit_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.take() else {
            return;
        };
        let cloud_sync_form = matches!(form.kind, FormKind::CloudSync);
        let values: Vec<String> = form
            .fields
            .iter()
            .map(|field| field.value.trim().to_string())
            .collect();
        let value = |index: usize| values.get(index).cloned().unwrap_or_default();
        let result: Result<Option<Palette>, String> = (|| match &form.kind {
            FormKind::Profile { original } => {
                let name = value(0);
                let ssh = value(2);
                let remote_command = value(3);
                let serial = value(7);
                let group = value(10);
                let jump = value(11);
                let tcp = value(13);
                let baud = if value(8).is_empty() {
                    None
                } else {
                    match value(8).parse::<u32>() {
                        Ok(baud) if baud > 0 => Some(baud),
                        _ => return Err("baud must be a positive integer".to_string()),
                    }
                };
                let forwards = parse_forward_specs(&value(9))?;
                if name.is_empty() {
                    Err("Profile name cannot be empty".to_string())
                } else if ssh.chars().any(char::is_whitespace) {
                    Err("SSH target cannot contain whitespace".to_string())
                } else if !tcp.is_empty()
                    && (tcp.chars().any(char::is_whitespace)
                        || tcp.chars().any(char::is_control)
                        || !tcp.contains(':'))
                {
                    Err("TCP target must be host:port without whitespace".to_string())
                } else if usize::from(!ssh.is_empty())
                    + usize::from(!serial.is_empty())
                    + usize::from(!tcp.is_empty())
                    > 1
                {
                    Err("Set only one of SSH target, serial device, or TCP target".to_string())
                } else if remote_command.chars().any(char::is_control) {
                    Err("Remote command cannot contain control characters".to_string())
                } else if original.as_deref() != Some(name.as_str())
                    && self.config.profiles.contains_key(&name)
                {
                    Err(format!("A profile named {name:?} already exists"))
                } else {
                    let shell = value(1);
                    let args = parse_arg_list(&value(4))?;
                    let cwd = value(5);
                    let env = parse_env_list(&value(6))?;
                    if let Some(old) = original
                        && old != &name
                    {
                        self.config.profiles.remove(old);
                        if self.config.default_profile.as_deref() == Some(old.as_str()) {
                            self.config.default_profile = Some(name.clone());
                        }
                    }
                    self.config.profiles.insert(
                        name,
                        aspi_k_config::Profile {
                            shell: if shell.is_empty() { None } else { Some(shell) },
                            ssh: if ssh.is_empty() { None } else { Some(ssh) },
                            remote_command: if remote_command.is_empty() {
                                None
                            } else {
                                Some(remote_command)
                            },
                            serial: if serial.is_empty() {
                                None
                            } else {
                                Some(serial)
                            },
                            tcp: if tcp.is_empty() { None } else { Some(tcp) },
                            baud,
                            forwards,
                            group: if group.is_empty() { None } else { Some(group) },
                            jump: if jump.is_empty() { None } else { Some(jump) },
                            args,
                            cwd: if cwd.is_empty() { None } else { Some(cwd) },
                            env,
                            startup_commands: parse_startup_commands_form(&value(12)),
                        },
                    );
                    self.config.normalize();
                    Ok(None)
                }
            }
            FormKind::Transfer { profile, upload } => {
                let local_raw = value(0);
                let remote = value(1);
                let upload = *upload;
                if local_raw.is_empty() || remote.is_empty() {
                    Err("Local and remote paths are required".to_string())
                } else if self.transfer_rx.is_some() {
                    Err("A remote transfer is already running".to_string())
                } else {
                    let profile_cfg = self
                        .config
                        .profiles
                        .get(profile)
                        .cloned()
                        .ok_or_else(|| format!("Profile {profile:?} not found"))?;
                    if !profile_cfg.is_ssh() {
                        return Err(format!("Profile {profile:?} has no SSH target"));
                    }
                    let locals = resolve_transfer_local_paths(&local_raw)?;
                    if !upload && locals.len() != 1 {
                        return Err("Download accepts one local destination path".to_string());
                    }
                    let remote_for_thread = remote.clone();
                    let direction = if upload { "Uploading" } else { "Downloading" };
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        let result =
                            sftp_transfer(&profile_cfg, upload, &locals, &remote_for_thread);
                        let _ = tx.send(result);
                    });
                    self.transfer_rx = Some(rx);
                    self.notice = Some(format!("{direction} via {profile}…"));
                    Ok(None)
                }
            }
            FormKind::TabColors => {
                let active = value(0);
                let inactive = value(1);
                for (label, color) in [("active color", &active), ("inactive color", &inactive)] {
                    if !color.is_empty() {
                        aspi_k_themes::parse_hex(color).map_err(|err| format!("{label}: {err}"))?;
                    }
                }
                self.config.tabs.active_color = if active.is_empty() {
                    None
                } else {
                    Some(active)
                };
                self.config.tabs.inactive_color = if inactive.is_empty() {
                    None
                } else {
                    Some(inactive)
                };
                Ok(None)
            }
            FormKind::Triggers => {
                let triggers = parse_triggers_form(&value(0))?;
                self.config.triggers = triggers;
                self.rebuild_triggers();
                Ok(None)
            }
            FormKind::CloudSync => {
                let (owner, repo) = cloud_sync::parse_repo(&value(0))?;
                let branch = if value(1).is_empty() {
                    "main".to_string()
                } else {
                    value(1)
                };
                cloud_sync::validate_branch(&branch)?;
                let slug = format!("{owner}/{repo}");
                let token = value(2);
                if token.is_empty() {
                    if !cloud_sync::has_credential()? {
                        return Err(
                            "GitHub token is required (fine-grained PAT with Contents read/write)"
                                .to_string(),
                        );
                    }
                } else {
                    cloud_sync::save_token(&token)?;
                }
                let mut state = cloud_sync::load_state();
                let changed_target =
                    state.repo != slug || state.branch_or_main() != branch.as_str();
                state.repo = slug;
                state.branch = branch;
                if !token.is_empty() {
                    // Saving a PAT replaces any OAuth login with the manual token.
                    state.github_login = None;
                }
                if changed_target {
                    state.last_synced_local_id = None;
                    state.last_synced_remote = None;
                    state.last_checked_remote = None;
                    state.last_reviewed_remote_id = None;
                    state.last_checked_at = None;
                    cloud_sync::clear_base();
                }
                cloud_sync::save_state(&state)?;
                self.cloud_sync_state = state;
                self.cloud_sync_local_id = None;
                self.cloud_sync_error = None;
                self.notice = Some("Cloud sync settings saved".to_string());
                Ok(None)
            }
            FormKind::Hotkey => {
                let chord = value(0);
                if !chord.is_empty() && chord.parse::<global_hotkey::hotkey::HotKey>().is_err() {
                    Err("Invalid global hotkey (example: ctrl+Backquote)".to_string())
                } else {
                    self.config.window.hotkey = if chord.is_empty() { None } else { Some(chord) };
                    self.notice = Some("Global hotkey saved; restart aspi-k to apply".to_string());
                    Ok(None)
                }
            }
            FormKind::Font => {
                let family = value(0);
                if family.is_empty() {
                    Err("Font family cannot be empty".to_string())
                } else {
                    let fallbacks: Vec<String> = value(1)
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                    let features: Vec<String> = value(2)
                        .split(',')
                        .map(str::trim)
                        .filter(|spec| !spec.is_empty())
                        .map(str::to_string)
                        .collect();
                    for spec in &features {
                        if aspi_k_config::parse_font_feature(spec).is_none() {
                            return Err(format!("Invalid font feature {spec:?}"));
                        }
                    }
                    self.config.font.family = family;
                    self.config.font.fallbacks = fallbacks;
                    self.config.font.features = features;
                    let optional = |value: String| {
                        let value = value.trim();
                        (!value.is_empty()).then(|| value.to_string())
                    };
                    self.config.font.bold_family = optional(value(3));
                    self.config.font.italic_family = optional(value(4));
                    self.config.font.bold_italic_family = optional(value(5));
                    let contrast = value(6);
                    if !contrast.is_empty() {
                        match contrast.parse::<f32>() {
                            Ok(value) if value.is_finite() && (1.0..=21.0).contains(&value) => {
                                self.config.font.minimum_contrast = value;
                            }
                            _ => {
                                return Err(
                                    "Minimum contrast must be between 1.0 and 21.0".to_string()
                                );
                            }
                        }
                    } else {
                        self.config.font.minimum_contrast = 1.0;
                    }
                    self.config.font.symbol_map = parse_symbol_map_form(&value(7))?;
                    Ok(None)
                }
            }
            FormKind::Theme => {
                let none_if_empty = |s: String| if s.is_empty() { None } else { Some(s) };
                let mut candidate = self.config.clone();
                candidate.theme.import = none_if_empty(value(0));
                candidate.theme.overrides = aspi_k_config::ThemeOverrides {
                    foreground: none_if_empty(value(1)),
                    background: none_if_empty(value(2)),
                    cursor: none_if_empty(value(3)),
                    selection: none_if_empty(value(4)),
                    ansi: parse_ansi_list(&value(5))?,
                };
                let light = value(6);
                if !light.is_empty() {
                    candidate.theme.light = light;
                }
                let dark = value(7);
                if !dark.is_empty() {
                    candidate.theme.dark = dark;
                }
                candidate.theme.follow_system = matches!(
                    value(8).to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes" | "on"
                );
                let palette =
                    aspi_k_config::resolve_theme_with_appearance(&candidate, self.system_dark)?;
                self.config = candidate;
                Ok(Some(palette))
            }
        })();
        match result {
            Ok(palette) => {
                self.persist_config();
                if let Some(palette) = palette {
                    let _old = std::mem::replace(&mut self.palette, palette);
                    let palette = self.palette;
                    let min_contrast = self.config.font.minimum_contrast;
                    for tab in &mut self.tabs {
                        for pane in tab.panes.values_mut() {
                            pane.refresh_full(&palette, min_contrast);
                        }
                    }
                }
                if cloud_sync_form {
                    self.start_cloud_check(cx, false);
                }
                cx.notify();
            }
            Err(err) => {
                let mut form = form;
                form.error = Some(err);
                self.form = Some(form);
                cx.notify();
            }
        }
    }

    fn set_default_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        self.config.default_profile = Some(name.to_string());
        self.persist_config();
        cx.notify();
    }

    fn delete_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        self.config.profiles.remove(name);
        self.config
            .profile_order
            .retain(|existing| existing != name);
        if self.config.default_profile.as_deref() == Some(name) {
            self.config.default_profile = None;
        }
        self.persist_config();
        cx.notify();
    }

    fn unbind_action(&mut self, action: &str, cx: &mut Context<Self>) {
        self.config.keys.insert(action.to_string(), String::new());
        self.persist_config();
        self.keys = aspi_k_config::resolve_keys(&self.config);
        cx.notify();
    }

    fn reset_binding(&mut self, action: &str, cx: &mut Context<Self>) {
        self.config.keys.remove(action);
        self.persist_config();
        self.keys = aspi_k_config::resolve_keys(&self.config);
        cx.notify();
    }

    fn delete_workspace(&mut self, name: &str, cx: &mut Context<Self>) {
        let mut workspaces = session::load_workspace_store();
        let before = workspaces.len();
        workspaces.retain(|(existing, _)| existing != name);
        if workspaces.len() != before {
            match session::save_workspace_store(&workspaces) {
                Ok(()) => {
                    let mut config_changed = false;
                    if self.config.default_workspace.as_deref() == Some(name) {
                        self.config.default_workspace = None;
                        config_changed = true;
                    }
                    if self.active_workspace.as_deref() == Some(name) {
                        self.active_workspace = None;
                        self.last_workspace = None;
                        self.last_session = None;
                    }
                    if config_changed {
                        self.persist_config();
                    }
                    if stats_enabled() {
                        eprintln!("aspi-k workspace: deleted {name:?}");
                    }
                }
                Err(err) => eprintln!("aspi-k: could not save workspaces: {err}"),
            }
        }
        cx.notify();
    }

    fn render_settings_general(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let path = self.config_path.display().to_string();
        let open_path = path.clone();
        let update_kind = self.update_job.as_ref().map(|job| job.kind);
        let checking = matches!(
            update_kind,
            Some(UpdateJobKind::ManualCheck | UpdateJobKind::AutomaticCheck)
        );
        let installing = update_kind == Some(UpdateJobKind::Install);
        let available_tag = self
            .pending_update
            .as_ref()
            .map(|update| update.tag.clone());
        let update_status = if installing {
            "Downloading and verifying update…".to_string()
        } else if checking {
            "Checking GitHub Releases…".to_string()
        } else if let Some(tag) = &available_tag {
            format!("Update {tag} is available")
        } else {
            "Check GitHub Releases for a newer version".to_string()
        };
        let check_label = if checking {
            "Checking…".to_string()
        } else {
            "Check for updates".to_string()
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(self.stepper_row(
                "Scrollback",
                "scrollback",
                format!("{} lines", self.config.scrollback),
                1000,
                cx,
                Self::step_scrollback,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child("Clipboard read (OSC 52)")
                    .child(
                        div()
                            .id("clipboard-read-toggle")
                            .role(Role::Switch)
                            .aria_label("Clipboard read (OSC 52)")
                            .aria_toggled(Toggled::from(self.config.clipboard_read))
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.toggle_clipboard_read(cx);
                            }))
                            .child(if self.config.clipboard_read {
                                "Allowed"
                            } else {
                                "Blocked"
                            }),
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
                    .child("Copy on select")
                    .child(
                        div()
                            .id("copy-on-select-toggle")
                            .role(Role::Switch)
                            .aria_label("Copy on select")
                            .aria_toggled(Toggled::from(self.config.copy_on_select))
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.toggle_copy_on_select(cx);
                            }))
                            .child(if self.config.copy_on_select {
                                "On"
                            } else {
                                "Off"
                            }),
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
                    .child("Audible bell")
                    .child(
                        div()
                            .id("audible-bell-toggle")
                            .role(Role::Switch)
                            .aria_label("Audible bell")
                            .aria_toggled(Toggled::from(self.config.audible_bell))
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.toggle_audible_bell(cx);
                            }))
                            .child(if self.config.audible_bell {
                                "On"
                            } else {
                                "Off"
                            }),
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
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap_0p5()
                            .child("Persist scrollback")
                            .child(div().text_color(rgb(0x0093_a4bb)).child(SharedString::from(
                                "Save output history across restarts",
                            ))),
                    )
                    .child(
                        div()
                            .id("persist-scrollback-toggle")
                            .flex_none()
                            .justify_center()
                            .min_w(px(44.0))
                            .role(Role::Switch)
                            .aria_label("Persist scrollback")
                            .aria_toggled(Toggled::from(self.config.persist_scrollback))
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.toggle_persist_scrollback(cx);
                            }))
                            .child(if self.config.persist_scrollback {
                                "On"
                            } else {
                                "Off"
                            }),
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
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap_0p5()
                            .child("Restore shell environment")
                            .child(div().text_color(rgb(0x0093_a4bb)).child(SharedString::from(
                                "Re-activate conda/venv in restored panes",
                            ))),
                    )
                    .child(
                        div()
                            .id("restore-shell-env-toggle")
                            .flex_none()
                            .justify_center()
                            .min_w(px(44.0))
                            .role(Role::Switch)
                            .aria_label("Restore shell environment")
                            .aria_toggled(Toggled::from(self.config.restore_shell_env))
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.toggle_restore_shell_env(cx);
                            }))
                            .child(if self.config.restore_shell_env {
                                "On"
                            } else {
                                "Off"
                            }),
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
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap_0p5()
                            .child("Separate pane history")
                            .child(div().text_color(rgb(0x0093_a4bb)).child(SharedString::from(
                                "Per-pane up-arrow history (bash/zsh/fish)",
                            ))),
                    )
                    .child(
                        div()
                            .id("separate-pane-history-toggle")
                            .flex_none()
                            .justify_center()
                            .min_w(px(44.0))
                            .role(Role::Switch)
                            .aria_label("Separate pane history")
                            .aria_toggled(Toggled::from(self.config.separate_pane_history))
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.toggle_separate_pane_history(cx);
                            }))
                            .child(if self.config.separate_pane_history {
                                "On"
                            } else {
                                "Off"
                            }),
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
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child("Output triggers")
                            .child(div().text_color(rgb(0x0093_a4bb)).child(SharedString::from(
                                format!("{} configured", self.config.triggers.len()),
                            ))),
                    )
                    .child(
                        div()
                            .id("triggers-edit")
                            .role(Role::Button)
                            .aria_label("Edit output triggers")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.open_triggers_form(cx);
                            }))
                            .child("Edit…"),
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
                    .child("Window opacity")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("opacity-dec")
                                    .role(Role::Button)
                                    .aria_label("Decrease window opacity")
                                    .cursor(CursorStyle::PointingHand)
                                    .px_1()
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.step_opacity(-0.05, cx);
                                    }))
                                    .child("◀"),
                            )
                            .child(div().text_color(rgb(0x00c8_d3e0)).child(SharedString::from(
                                format!("{:.0}%", self.config.window.opacity * 100.0),
                            )))
                            .child(
                                div()
                                    .id("opacity-inc")
                                    .role(Role::Button)
                                    .aria_label("Increase window opacity")
                                    .cursor(CursorStyle::PointingHand)
                                    .px_1()
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.step_opacity(0.05, cx);
                                    }))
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
                    .child("Window blur")
                    .child(
                        div()
                            .id("window-blur-toggle")
                            .role(Role::Switch)
                            .aria_label("Window blur")
                            .aria_toggled(Toggled::from(self.config.window.blur))
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.toggle_window_blur(cx);
                            }))
                            .child(if self.config.window.blur {
                                "Enabled"
                            } else {
                                "Disabled"
                            }),
                    ),
            )
            .child(
                self.stepper_row(
                    "Default workspace",
                    "workspace",
                    self.config
                        .default_workspace
                        .clone()
                        .unwrap_or_else(|| "(last session)".to_string()),
                    1,
                    cx,
                    Self::step_workspace,
                ),
            )
            .child(
                div()
                    .px_3()
                    .text_color(rgb(0x0093_a4bb))
                    .child("Opened at launch; its live state auto-saves under this workspace"),
            )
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
                div()
                    .px_3()
                    .text_color(rgb(0x0093_a4bb))
                    .child("Launch template for new tabs and splits (shell/connection, cwd, env)"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(div().child("Config"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .max_w(px(230.0))
                                    .overflow_hidden()
                                    .text_color(rgb(0x00a9_b9cf))
                                    .child(SharedString::from(path)),
                            )
                            .child(
                                div()
                                    .id("config-open")
                                    .role(Role::Button)
                                    .aria_label("Open config file")
                                    .cursor(CursorStyle::PointingHand)
                                    .px_2()
                                    .py_1()
                                    .rounded(px(4.0))
                                    .bg(rgb(TAB_IDLE))
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(cx.listener(move |_this, _e, _w, _cx| {
                                        open_external(&open_path);
                                    }))
                                    .child("Open config"),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(
                        div()
                            .id("config-export")
                            .role(Role::Button)
                            .aria_label("Export configuration")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.open_config_io_prompt(ConfigIoKind::Export, cx);
                            }))
                            .child("Export config…"),
                    )
                    .child(
                        div()
                            .id("config-import")
                            .role(Role::Button)
                            .aria_label("Import configuration")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.open_config_io_prompt(ConfigIoKind::Import, cx);
                            }))
                            .child("Import config…"),
                    )
                    .child(
                        div()
                            .id("config-reset")
                            .role(Role::Button)
                            .aria_label("Reset configuration to defaults")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x004a_1f24)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.confirm = Some(ConfirmPrompt {
                                    action: ConfirmAction::ResetConfig,
                                    message: "Reset configuration to defaults? This clears profiles, key overrides, theme/font/window settings and writes config.toml.".to_string(),
                                });
                                cx.notify();
                            }))
                            .child("Reset…"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px_3()
                    .py_1()
                    .child(
                        div()
                            .id("install-shell-integration")
                            .role(Role::Button)
                            .aria_label("Install shell integration scripts")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.install_shell_integration(cx);
                            }))
                            .child("Install shell integration"),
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
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap_0p5()
                            .child("Automatic update check")
                            .child(div().text_color(rgb(0x0093_a4bb)).child(SharedString::from(
                                "Check GitHub once every 24h on startup",
                            ))),
                    )
                    .child(
                        div()
                            .id("auto-update-check-toggle")
                            .flex_none()
                            .justify_center()
                            .min_w(px(44.0))
                            .role(Role::Switch)
                            .aria_label("Automatic update check")
                            .aria_toggled(Toggled::from(self.config.auto_update_check))
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.toggle_auto_update_check(cx);
                            }))
                            .child(if self.config.auto_update_check {
                                "On"
                            } else {
                                "Off"
                            }),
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
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap_0p5()
                            .child("Updates")
                            .child(div().text_color(rgb(0x0093_a4bb)).child(SharedString::from(
                                update_status,
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .when_some(available_tag.clone(), |row, tag| {
                                row.child(
                                    div()
                                        .id("update-install")
                                        .role(Role::Button)
                                        .aria_label(format!("Install update {tag}"))
                                        .cursor(CursorStyle::PointingHand)
                                        .px_2()
                                        .py_1()
                                        .rounded(px(4.0))
                                        .bg(rgb(TAB_IDLE))
                                        .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                        .on_click(cx.listener(|this, _e, _w, cx| {
                                            this.install_update(cx);
                                        }))
                                        .child(SharedString::from(if installing {
                                            "Installing…".to_string()
                                        } else {
                                            format!("Install update: {tag}")
                                        })),
                                )
                            })
                            .when(available_tag.is_none(), |row| {
                                row.child(
                                    div()
                                        .id("update-check")
                                        .role(Role::Button)
                                        .aria_label("Check for updates")
                                        .cursor(CursorStyle::PointingHand)
                                        .px_2()
                                        .py_1()
                                        .rounded(px(4.0))
                                        .bg(rgb(TAB_IDLE))
                                        .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                        .on_click(cx.listener(|this, _e, _w, cx| {
                                            this.check_updates(cx);
                                        }))
                                        .child(SharedString::from(check_label)),
                                )
                            })
                            .when(available_tag.is_some() && !installing, |row| {
                                row.child(
                                    div()
                                        .id("update-check")
                                        .role(Role::Button)
                                        .aria_label("Check for updates again")
                                        .cursor(CursorStyle::PointingHand)
                                        .px_2()
                                        .py_1()
                                        .rounded(px(4.0))
                                        .bg(rgb(TAB_IDLE))
                                        .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                        .on_click(cx.listener(|this, _e, _w, cx| {
                                            this.check_updates(cx);
                                        }))
                                        .child("Check again"),
                                )
                            }),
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
                    .child("About")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(SharedString::from(format!(
                                "aspi-k v{} · AGPL-3.0-or-later",
                                env!("CARGO_PKG_VERSION")
                            )))
                            .child(
                                div()
                                    .id("about-source")
                                    .role(Role::Button)
                                    .aria_label("Source repository")
                                    .cursor(CursorStyle::PointingHand)
                                    .px_2()
                                    .py_1()
                                    .rounded(px(4.0))
                                    .bg(rgb(TAB_IDLE))
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(cx.listener(|_this, _e, _w, _cx| {
                                        open_external("https://github.com/aspi-k/aspi-k");
                                    }))
                                    .child("Source"),
                            ),
                    ),
            )
    }

    fn render_settings_profiles(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let profiles: Vec<(String, aspi_k_config::Profile)> =
            aspi_k_config::profile_names(&self.config)
                .into_iter()
                .filter(|name| name != "default" && self.config.profiles.contains_key(name))
                .filter_map(|name| {
                    self.config
                        .profiles
                        .get(&name)
                        .map(|profile| (name, profile.clone()))
                })
                .collect();
        let default_name = self.config.default_profile.clone();
        let rows: Vec<_> = profiles
            .iter()
            .enumerate()
            .map(|(index, (name, profile))| {
                let is_default = default_name.as_deref() == Some(name.as_str());
                let mut summary = profile_command_preview(profile);
                if let Some(cwd) = &profile.cwd
                    && !profile.is_ssh()
                    && !profile.is_serial()
                    && !profile.is_tcp()
                {
                    summary.push_str(" · ");
                    summary.push_str(cwd);
                }
                let edit_name = name.clone();
                let default_for = name.clone();
                let delete_name = name.clone();
                let duplicate_name = name.clone();
                let up_name = name.clone();
                let down_name = name.clone();
                div()
                    .id(SharedString::from(format!("profile-row-{index}")))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(TAB_IDLE))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex_col()
                                    .gap_0p5()
                                    .child(div().truncate().child(SharedString::from(format!(
                                            "{}{name}{}",
                                            profile
                                                .group
                                                .as_deref()
                                                .map(|group| format!("[{group}] "))
                                                .unwrap_or_default(),
                                            if is_default { " (default)" } else { "" }
                                        ))))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_color(rgb(0x0093_a4bb))
                                            .child(SharedString::from(summary)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("profile-edit-{index}")))
                                            .role(Role::Button)
                                            .aria_label(format!("Edit profile {name}"))
                                            .cursor(CursorStyle::PointingHand)
                                            .px_1()
                                            .rounded(px(3.0))
                                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                                this.open_profile_form(Some(edit_name.clone()), cx);
                                            }))
                                            .child("Edit"),
                                    )
                                    .when(index > 0, |row| {
                                        row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "profile-up-{index}"
                                                )))
                                                .role(Role::Button)
                                                .aria_label(format!("Move profile {name} up"))
                                                .cursor(CursorStyle::PointingHand)
                                                .px_1()
                                                .rounded(px(3.0))
                                                .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                                    this.move_profile(&up_name, -1, cx);
                                                }))
                                                .child("↑"),
                                        )
                                    })
                                    .when(index + 1 < profiles.len(), |row| {
                                        row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "profile-down-{index}"
                                                )))
                                                .role(Role::Button)
                                                .aria_label(format!("Move profile {name} down"))
                                                .cursor(CursorStyle::PointingHand)
                                                .px_1()
                                                .rounded(px(3.0))
                                                .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                                    this.move_profile(&down_name, 1, cx);
                                                }))
                                                .child("↓"),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "profile-duplicate-{index}"
                                            )))
                                            .role(Role::Button)
                                            .aria_label(format!("Duplicate profile {name}"))
                                            .cursor(CursorStyle::PointingHand)
                                            .px_1()
                                            .rounded(px(3.0))
                                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                                this.duplicate_profile(&duplicate_name, cx);
                                            }))
                                            .child("Duplicate"),
                                    )
                                    .when(!is_default, |row| {
                                        row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "profile-default-{index}"
                                                )))
                                                .role(Role::Button)
                                                .aria_label(format!(
                                                    "Set {name} as default profile"
                                                ))
                                                .cursor(CursorStyle::PointingHand)
                                                .px_1()
                                                .rounded(px(3.0))
                                                .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                                    this.set_default_profile(&default_for, cx);
                                                }))
                                                .child("Default"),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "profile-delete-{index}"
                                            )))
                                            .cursor(CursorStyle::PointingHand)
                                            .px_1()
                                            .rounded(px(3.0))
                                            .hover(|s| s.bg(rgb(0x004a_1f24)))
                                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                                this.delete_profile(&delete_name, cx);
                                            }))
                                            .child("Delete"),
                                    ),
                            ),
                    )
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_color(rgb(0x0093_a4bb))
                    .child("Launch templates for new tabs/splits (shell or SSH/serial/TCP, initial cwd, env, startup commands)."),
            )
            .when(profiles.is_empty(), |list| {
                list.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_color(rgb(0x0093_a4bb))
                        .child("No profiles yet — the default shell is used."),
                )
            })
            .children(rows)
            .child(
                div()
                    .id("profile-new")
                    .role(Role::Button)
                    .aria_label("New profile")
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
                        this.open_profile_form(None, cx);
                    }))
                    .child("New profile…"),
            )
            .child(
                div()
                    .id("save-profile")
                    .role(Role::Button)
                    .aria_label("Save current shell as profile")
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
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        div()
                            .id("profiles-export")
                            .role(Role::Button)
                            .aria_label("Export profiles")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.open_config_io_prompt(ConfigIoKind::ProfilesExport, cx);
                            }))
                            .child("Export profiles…"),
                    )
                    .child(
                        div()
                            .id("profiles-import")
                            .role(Role::Button)
                            .aria_label("Import profiles")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.open_config_io_prompt(ConfigIoKind::ProfilesImport, cx);
                            }))
                            .child("Import profiles…"),
                    ),
            )
    }

    fn palette_swatch(
        &self,
        id: String,
        label: String,
        color: aspi_k_vt::Rgb,
        active_field: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        div()
            .id(SharedString::from(id))
            .role(Role::ColorWell)
            .aria_label(label)
            .cursor(CursorStyle::PointingHand)
            .w(px(18.0))
            .h(px(18.0))
            .rounded(px(3.0))
            .bg(rgb(color.to_u32()))
            .border_1()
            .border_color(rgb(0x0040_5068))
            .hover(|s| s.border_color(rgb(0x0061_afef)))
            .on_click(cx.listener(move |this, _e, _w, cx| {
                this.open_theme_form(active_field, cx);
            }))
            .into_any_element()
    }

    fn render_settings_cloud_sync(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.cloud_sync_state.clone();
        let configured = state.configured();
        let local_changed = self.cloud_sync_local_changed();
        let remote_changed = self.cloud_sync_remote_changed();
        let checked_no_cloud =
            state.last_checked_at.is_some() && state.last_checked_remote.is_none();
        let job_busy = self.cloud_sync_job.is_some();
        let checking = self
            .cloud_sync_job
            .as_ref()
            .is_some_and(|job| job.kind == CloudSyncJobKind::Check);
        let pushing = self
            .cloud_sync_job
            .as_ref()
            .is_some_and(|job| job.kind == CloudSyncJobKind::Push);
        let pulling = self
            .cloud_sync_job
            .as_ref()
            .is_some_and(|job| job.kind == CloudSyncJobKind::Pull);

        let status_text = if checking {
            "Checking cloud…".to_string()
        } else if pushing {
            "Pushing to cloud…".to_string()
        } else if pulling {
            "Pulling from cloud…".to_string()
        } else if !configured {
            "Not configured".to_string()
        } else if checked_no_cloud {
            "No cloud backup yet".to_string()
        } else if let Some(remote) = &state.last_checked_remote {
            format!(
                "Cloud copy: pushed from {} at {}",
                remote.device,
                cloud_sync::format_time(remote.pushed_at)
            )
        } else {
            "Not checked yet".to_string()
        };
        let change_text = if local_changed && remote_changed {
            "Local changes not pushed · New cloud backup available"
        } else if local_changed {
            "Local changes not pushed"
        } else if remote_changed {
            "New cloud backup available"
        } else if state.last_synced_local_id.is_some() {
            "In sync"
        } else {
            "No sync yet on this device"
        };
        let has_changes = local_changed || remote_changed;
        let last_sync_text = match (state.last_push_at, state.last_pull_at) {
            (Some(push), Some(pull)) => format!(
                "Last push: {} · Last pull: {}",
                cloud_sync::format_time(push),
                cloud_sync::format_time(pull)
            ),
            (Some(push), None) => {
                format!("Last push: {}", cloud_sync::format_time(push))
            }
            (None, Some(pull)) => {
                format!("Last pull: {}", cloud_sync::format_time(pull))
            }
            (None, None) => String::new(),
        };

        let push_label = if local_changed {
            "Push to cloud · Local changes"
        } else {
            "Push to cloud"
        };
        let pull_label = if checked_no_cloud {
            "Pull from cloud · No cloud backup"
        } else if remote_changed {
            "Pull from cloud · New cloud backup"
        } else {
            "Pull from cloud"
        };
        let push_bg = if local_changed { 0x004a_3a10 } else { TAB_IDLE };
        let pull_bg = if remote_changed {
            0x001f_3548
        } else {
            TAB_IDLE
        };
        let status_color = if has_changes {
            0x00fb_bf24
        } else {
            0x0093_a4bb
        };
        let signed_in = state.github_login.clone();
        let login_busy =
            self.cloud_sync_login_job.is_some() || self.cloud_sync_login_modal.is_some();
        let token_label = if signed_in.is_some() {
            "OAuth token in OS keychain · refreshes automatically"
        } else if configured {
            "Token: managed by OS keychain"
        } else {
            "Not signed in"
        };
        let account_title = match &signed_in {
            Some(login) => format!("Signed in as @{login}"),
            None => "GitHub account".to_string(),
        };
        let account_subtitle = if configured {
            format!(
                "Private repository: {} · branch {}",
                state.repo,
                state.branch_or_main()
            )
        } else if signed_in.is_some() {
            "Setting up private repository…".to_string()
        } else {
            "Sign in once to create/use your private aspi-k-settings repo".to_string()
        };
        let mut account_actions = div().flex().flex_none().items_center().gap_1();
        if signed_in.is_some() {
            account_actions = account_actions.child(
                div()
                    .id("cloud-signout")
                    .role(Role::Button)
                    .aria_label("Sign out of GitHub")
                    .flex_none()
                    .cursor(CursorStyle::PointingHand)
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(TAB_IDLE))
                    .hover(|s| s.bg(rgb(0x004a_1f24)))
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.confirm = Some(ConfirmPrompt {
                            action: ConfirmAction::CloudSignOut,
                            message: "Sign out of GitHub? This removes the GitHub credential from your OS keychain and clears Cloud Sync configuration on this device. Local settings and the remote repository are unchanged.".to_string(),
                        });
                        cx.notify();
                    }))
                    .child("Sign out"),
            );
        } else {
            account_actions = account_actions.child(
                div()
                    .id("cloud-signin")
                    .role(Role::Button)
                    .aria_label("Sign in with GitHub")
                    .flex_none()
                    .cursor(CursorStyle::PointingHand)
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(0x001f_3548))
                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                    .when(login_busy || job_busy, |button| button.text_color(rgb(DIM)))
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        if this.cloud_sync_job.is_none()
                            && this.cloud_sync_login_job.is_none()
                            && this.cloud_sync_login_modal.is_none()
                        {
                            this.start_github_login(cx);
                        }
                    }))
                    .child(if login_busy {
                        "Signing in…"
                    } else {
                        "Sign in with GitHub"
                    }),
            );
        }
        account_actions = account_actions.child(
            div()
                .id("cloud-configure")
                .role(Role::Button)
                .aria_label("Advanced cloud sync configuration")
                .flex_none()
                .cursor(CursorStyle::PointingHand)
                .px_2()
                .py_1()
                .rounded(px(4.0))
                .bg(rgb(TAB_IDLE))
                .hover(|s| s.bg(rgb(0x0031_3d4f)))
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.open_cloud_sync_form(cx);
                }))
                .child("Advanced…"),
        );

        let mut body = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_color(rgb(0x0093_a4bb))
                    .child("Sign in with GitHub once to create/use a private aspi-k-settings repository automatically. Snapshot may contain sensitive profile env/startup commands and shell history; use a private repo only. Startup checks show cloud workspace/tab/pane changes for selective review; Push overwrites cloud, Pull opens the same review before applying anything."),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap_0p5()
                            .child(SharedString::from(account_title))
                            .child(
                                div()
                                    .truncate()
                                    .text_color(rgb(0x0093_a4bb))
                                    .child(SharedString::from(account_subtitle)),
                            )
                            .child(
                                div()
                                    .text_color(rgb(0x0078_879c))
                                    .child(SharedString::from(token_label)),
                            ),
                    )
                    .child(account_actions),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap_0p5()
                            .child(SharedString::from(status_text))
                            .child(
                                div()
                                    .text_color(rgb(status_color))
                                    .child(SharedString::from(change_text)),
                            )
                            .when_some(state.last_checked_remote.as_ref(), |col, remote| {
                                let snapshot_short: String =
                                    remote.snapshot_id.chars().take(12).collect();
                                let revision_short: String = if remote.revision.is_empty() {
                                    "unknown".to_string()
                                } else {
                                    remote.revision.chars().take(12).collect()
                                };
                                col.child(
                                    div()
                                        .text_color(rgb(0x0078_879c))
                                        .child(SharedString::from(format!(
                                            "Snapshot {} · revision {}",
                                            snapshot_short, revision_short
                                        ))),
                                )
                            })
                            .when(!last_sync_text.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_color(rgb(0x0078_879c))
                                        .child(SharedString::from(last_sync_text.clone())),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("cloud-check")
                            .role(Role::Button)
                            .aria_label("Check cloud")
                            .flex_none()
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .when(!configured || job_busy || login_busy, |button| {
                                button.text_color(rgb(DIM))
                            })
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                if this.cloud_sync_job.is_some()
                                    || this.cloud_sync_login_job.is_some()
                                    || this.cloud_sync_login_modal.is_some()
                                {
                                    return;
                                }
                                if this.cloud_sync_state.configured() {
                                    this.start_cloud_check(cx, false);
                                } else {
                                    this.start_github_login(cx);
                                }
                            }))
                            .child(if checking { "Checking…" } else { "Check cloud" }),
                    ),
            );
        if let Some(err) = &self.cloud_sync_error {
            body = body.child(
                div()
                    .mx_3()
                    .my_1()
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(0x004a_1f24))
                    .text_color(rgb(0x00ff_b4b4))
                    .child(SharedString::from(format!("⚠ {err}"))),
            );
        }
        body.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_1()
                .border_t_1()
                .border_color(rgb(0x0020_2b38))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap_0p5()
                        .child("Push to cloud")
                        .child(div().text_color(rgb(0x0093_a4bb)).child(
                            "Overwrites the cloud copy with this device's settings, workspaces and per-pane command history after confirmation. Cloud changes made since your last review open the review popup first.",
                        )),
                )
                .child(
                    div()
                        .id("cloud-push")
                        .role(Role::Button)
                        .aria_label("Push to cloud")
                        .flex_none()
                        .cursor(CursorStyle::PointingHand)
                        .px_2()
                        .py_1()
                        .rounded(px(4.0))
                        .bg(rgb(push_bg))
                        .hover(|s| s.bg(rgb(0x0031_3d4f)))
                        .when(job_busy || login_busy, |button| button.text_color(rgb(DIM)))
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            if this.cloud_sync_job.is_some()
                                || this.cloud_sync_login_job.is_some()
                                || this.cloud_sync_login_modal.is_some()
                            {
                                return;
                            }
                            if !this.cloud_sync_state.configured() {
                                this.start_github_login(cx);
                                return;
                            }
                            let local_changed = this.cloud_sync_local_changed();
                            let remote_changed = this.cloud_sync_remote_changed();
                            let message = cloud_sync::push_confirm_message(
                                &this.cloud_sync_state,
                                local_changed,
                                remote_changed,
                            );
                            this.confirm = Some(ConfirmPrompt {
                                action: ConfirmAction::CloudPush,
                                message,
                            });
                            cx.notify();
                        }))
                        .child(SharedString::from(push_label)),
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
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap_0p5()
                        .child("Pull from cloud")
                        .child(div().text_color(rgb(0x0093_a4bb)).child(
                            "Fetches the cloud copy and opens a review popup: tick/untick workspace, tab and pane changes before anything is applied.",
                        )),
                )
                .child(
                    div()
                        .id("cloud-pull")
                        .role(Role::Button)
                        .aria_label("Pull from cloud")
                        .flex_none()
                        .cursor(CursorStyle::PointingHand)
                        .px_2()
                        .py_1()
                        .rounded(px(4.0))
                        .bg(rgb(pull_bg))
                        .hover(|s| s.bg(rgb(0x0031_3d4f)))
                        .when(job_busy || checked_no_cloud || login_busy, |button| {
                            button.text_color(rgb(DIM))
                        })
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            if this.cloud_sync_job.is_some()
                                || this.cloud_sync_login_job.is_some()
                                || this.cloud_sync_login_modal.is_some()
                            {
                                return;
                            }
                            if !this.cloud_sync_state.configured() {
                                this.start_github_login(cx);
                                return;
                            }
                            if this.cloud_sync_state.last_checked_at.is_some()
                                && this.cloud_sync_state.last_checked_remote.is_none()
                            {
                                this.notice =
                                    Some("No cloud backup yet. Push from a device first.".to_string());
                                cx.notify();
                                return;
                            }
                            this.start_cloud_pull(cx);
                        }))
                        .child(SharedString::from(pull_label)),
                ),
        )
    }

    fn render_settings_appearance(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let mut swatches = vec![
            self.palette_swatch(
                "swatch-bg".to_string(),
                format!(
                    "Edit background {}",
                    aspi_k_themes::format_hex(palette.background)
                ),
                palette.background,
                2,
                cx,
            ),
            self.palette_swatch(
                "swatch-fg".to_string(),
                format!(
                    "Edit foreground {}",
                    aspi_k_themes::format_hex(palette.foreground)
                ),
                palette.foreground,
                1,
                cx,
            ),
            self.palette_swatch(
                "swatch-cursor".to_string(),
                format!("Edit cursor {}", aspi_k_themes::format_hex(palette.cursor)),
                palette.cursor,
                3,
                cx,
            ),
            self.palette_swatch(
                "swatch-selection".to_string(),
                format!(
                    "Edit selection {}",
                    aspi_k_themes::format_hex(palette.selection)
                ),
                palette.selection,
                4,
                cx,
            ),
        ];
        for (index, color) in palette.ansi.iter().enumerate() {
            swatches.push(self.palette_swatch(
                format!("swatch-ansi-{index}"),
                format!("Edit ANSI {index} {}", aspi_k_themes::format_hex(*color)),
                *color,
                5,
                cx,
            ));
        }
        let font = self.config.font.size;
        let family = self.config.font.family.clone();
        let fallbacks = self.config.font.fallbacks.join(", ");
        let contrast_summary = if self.config.font.minimum_contrast > 1.0 {
            format!(" · contrast ≥ {:.1}", self.config.font.minimum_contrast)
        } else {
            String::new()
        };
        let import = self
            .config
            .theme
            .import
            .clone()
            .unwrap_or_else(|| "(none)".to_string());
        let override_count = usize::from(self.config.theme.overrides.foreground.is_some())
            + usize::from(self.config.theme.overrides.background.is_some())
            + usize::from(self.config.theme.overrides.cursor.is_some())
            + usize::from(self.config.theme.overrides.selection.is_some())
            + usize::from(self.config.theme.overrides.ansi.is_some());
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(self.stepper_row(
                "Theme",
                "theme",
                self.config.theme.name.clone(),
                1,
                cx,
                Self::step_theme,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child("Follow system light/dark")
                    .child(
                        div()
                            .id("theme-follow-system")
                            .role(Role::Button)
                            .aria_label("Toggle follow system light/dark theme")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.toggle_follow_system_theme(cx);
                            }))
                            .child(if self.config.theme.follow_system {
                                "On"
                            } else {
                                "Off"
                            }),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .text_color(rgb(DIM))
                    .child(SharedString::from(format!(
                        "light: {} · dark: {}",
                        self.config.theme.light, self.config.theme.dark
                    ))),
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
                                    .role(Role::Button)
                                    .aria_label("Decrease font size")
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
                                    .role(Role::Button)
                                    .aria_label("Increase font size")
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
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap_0p5()
                            .child("Font")
                            .child(div().truncate().text_color(rgb(0x0093_a4bb)).child(
                                SharedString::from(format!(
                                    "{family} · {fallbacks}{contrast_summary}"
                                )),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id("font-choose")
                                    .role(Role::Button)
                                    .aria_label("Choose font family")
                                    .cursor(CursorStyle::PointingHand)
                                    .px_2()
                                    .py_1()
                                    .rounded(px(4.0))
                                    .bg(rgb(TAB_IDLE))
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.open_font_picker(cx);
                                    }))
                                    .child("Choose font…"),
                            )
                            .child(
                                div()
                                    .id("font-edit")
                                    .role(Role::Button)
                                    .aria_label("Edit font settings")
                                    .cursor(CursorStyle::PointingHand)
                                    .px_2()
                                    .py_1()
                                    .rounded(px(4.0))
                                    .bg(rgb(TAB_IDLE))
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(
                                        cx.listener(|this, _e, _w, cx| this.open_font_form(cx)),
                                    )
                                    .child("Advanced…"),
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
                    .child("Ligatures")
                    .child(
                        div()
                            .id("ligatures-toggle")
                            .role(Role::Switch)
                            .aria_label("Ligatures")
                            .aria_toggled(Toggled::from(self.config.font.ligatures))
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.toggle_ligatures(cx);
                            }))
                            .child(if self.config.font.ligatures {
                                "Enabled"
                            } else {
                                "Disabled"
                            }),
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
                    .child("Tab bar position")
                    .child(
                        div()
                            .id("tab-position-cycle")
                            .role(Role::Button)
                            .aria_label("Cycle tab bar position")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.cycle_tab_position(cx);
                            }))
                            .child(self.config.tabs.position.label()),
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
                    .child("Compact tabs")
                    .child(
                        div()
                            .id("compact-tabs-toggle")
                            .role(Role::Switch)
                            .aria_label("Compact tabs")
                            .aria_toggled(Toggled::from(self.config.tabs.compact))
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.toggle_compact_tabs(cx);
                            }))
                            .child(if self.config.tabs.compact {
                                "On"
                            } else {
                                "Off"
                            }),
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
                    .child("Tab colors")
                    .child(
                        div()
                            .id("tab-colors-edit")
                            .role(Role::Button)
                            .aria_label("Edit tab bar colors")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.open_tab_colors_form(cx);
                            }))
                            .child(SharedString::from(format!(
                                "{} / {}",
                                self.config
                                    .tabs
                                    .active_color
                                    .as_deref()
                                    .unwrap_or("default"),
                                self.config
                                    .tabs
                                    .inactive_color
                                    .as_deref()
                                    .unwrap_or("default")
                            ))),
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
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap_0p5()
                            .child("Theme import & colours")
                            .child(div().truncate().text_color(rgb(0x0093_a4bb)).child(
                                SharedString::from(format!(
                                    "{import} · {override_count} override(s)"
                                )),
                            )),
                    )
                    .child(
                        div()
                            .id("theme-edit")
                            .role(Role::Button)
                            .aria_label("Edit theme import and colours")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| this.open_theme_form(0, cx)))
                            .child("Edit…"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .py_1()
                    .child("Palette preview")
                    .child(
                        div()
                            .text_color(rgb(0x0093_a4bb))
                            .child("Click a swatch to edit its colour hex"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .children(swatches),
                    ),
            )
    }

    fn render_settings_workspaces(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let workspaces = session::load_workspace_store();
        let default_name = self.config.default_workspace.clone();
        let active_name = self.active_workspace.clone();
        let rows: Vec<_> = workspaces
            .iter()
            .enumerate()
            .map(|(index, (name, nodes))| {
                let is_default = default_name.as_deref() == Some(name.as_str());
                let is_active = active_name.as_deref() == Some(name.as_str());
                let load_name = name.clone();
                let default_for = name.clone();
                let rename_name = name.clone();
                let delete_name = name.clone();
                div()
                    .id(SharedString::from(format!("workspace-row-{index}")))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(TAB_IDLE))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap_0p5()
                            .child(div().truncate().child(SharedString::from(format!(
                                "{name}{}{}",
                                if is_active { " (active)" } else { "" },
                                if is_default { " (default)" } else { "" }
                            ))))
                            .child(div().text_color(rgb(0x0093_a4bb)).child(SharedString::from(
                                format!("{} tab(s) · live state auto-saved", nodes.len()),
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id(SharedString::from(format!("workspace-load-{index}")))
                                    .role(Role::Button)
                                    .aria_label(format!("Switch workspace {name}"))
                                    .cursor(CursorStyle::PointingHand)
                                    .px_1()
                                    .rounded(px(3.0))
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(cx.listener(move |this, _e, _w, cx| {
                                        this.apply_workspace(&load_name, cx);
                                        this.settings_open = false;
                                        cx.notify();
                                    }))
                                    .child(if is_active { "Reload" } else { "Switch" }),
                            )
                            .when(!is_default, |row| {
                                row.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "workspace-default-{index}"
                                        )))
                                        .role(Role::Button)
                                        .aria_label(format!("Set {name} as default workspace"))
                                        .cursor(CursorStyle::PointingHand)
                                        .px_1()
                                        .rounded(px(3.0))
                                        .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                        .on_click(cx.listener(move |this, _e, _w, cx| {
                                            this.config.default_workspace =
                                                Some(default_for.clone());
                                            this.persist_config();
                                            cx.notify();
                                        }))
                                        .child("Default"),
                                )
                            })
                            .child(
                                div()
                                    .id(SharedString::from(format!("workspace-rename-{index}")))
                                    .role(Role::Button)
                                    .aria_label(format!("Rename workspace {name}"))
                                    .cursor(CursorStyle::PointingHand)
                                    .px_1()
                                    .rounded(px(3.0))
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(cx.listener(move |this, _e, _w, cx| {
                                        this.rename_workspace_prompt =
                                            Some((rename_name.clone(), rename_name.clone()));
                                        cx.notify();
                                    }))
                                    .child("Rename"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("workspace-delete-{index}")))
                                    .role(Role::Button)
                                    .aria_label(format!("Delete workspace {name}"))
                                    .cursor(CursorStyle::PointingHand)
                                    .px_1()
                                    .rounded(px(3.0))
                                    .hover(|s| s.bg(rgb(0x004a_1f24)))
                                    .on_click(cx.listener(move |this, _e, _w, cx| {
                                        this.delete_workspace(&delete_name, cx);
                                    }))
                                    .child("Delete"),
                            ),
                    )
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_color(rgb(0x0093_a4bb))
                    .child("Named persistent sessions: tabs/splits, cwd, conda/venv, history and scrollback auto-save under the active workspace."),
            )
            .when(workspaces.is_empty(), |list| {
                list.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_color(rgb(0x0093_a4bb))
                        .child("No saved workspaces yet."),
                )
            })
            .children(rows)
            .child(
                div()
                    .id("workspace-save")
                    .role(Role::Button)
                    .aria_label("Save current workspace as")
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
                        this.workspace_prompt = Some(String::new());
                        cx.notify();
                    }))
                    .child("Save current workspace as…"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        div()
                            .id("workspaces-export")
                            .role(Role::Button)
                            .aria_label("Export workspaces")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.open_config_io_prompt(ConfigIoKind::WorkspacesExport, cx);
                            }))
                            .child("Export workspaces…"),
                    )
                    .child(
                        div()
                            .id("workspaces-import")
                            .role(Role::Button)
                            .aria_label("Import workspaces")
                            .cursor(CursorStyle::PointingHand)
                            .px_2()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.open_config_io_prompt(ConfigIoKind::WorkspacesImport, cx);
                            }))
                            .child("Import workspaces…"),
                    ),
            )
            .when(default_name.is_some(), |list| {
                list.child(
                    div()
                        .id("workspace-default-none")
                        .role(Role::Button)
                        .aria_label("Use last session at launch instead of a default workspace")
                        .flex()
                        .justify_center()
                        .px_3()
                        .py_1()
                        .rounded(px(4.0))
                        .bg(rgb(TAB_IDLE))
                        .cursor(CursorStyle::PointingHand)
                        .hover(|s| s.bg(rgb(0x0031_3d4f)))
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.config.default_workspace = None;
                            this.persist_config();
                            cx.notify();
                        }))
                        .child("Use last session at launch"),
                )
            })
    }

    fn render_settings_keys(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let actions: Vec<String> = aspi_k_config::default_keys().into_keys().collect();
        let resolved = self.keys.clone();
        let overrides = self.config.keys.clone();
        let rows: Vec<_> = actions
            .iter()
            .enumerate()
            .map(|(index, action)| {
                let chord = resolved
                    .get(action)
                    .cloned()
                    .unwrap_or_else(|| "(unbound)".to_string());
                let bound = resolved.contains_key(action);
                let overridden = overrides.contains_key(action);
                let conflicts = if bound {
                    key_conflicts(&resolved, action, &chord)
                } else {
                    Vec::new()
                };
                let rebind_action = action.clone();
                let unbind_action = action.clone();
                let reset_action = action.clone();
                div()
                    .id(SharedString::from(format!("key-row-{index}")))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(170.0))
                                    .flex_none()
                                    .child(SharedString::from(action.clone())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_color(rgb(if conflicts.is_empty() {
                                        0x00a9_b9cf
                                    } else {
                                        0x00fbbf24
                                    }))
                                    .child(SharedString::from(if conflicts.is_empty() {
                                        chord
                                    } else {
                                        format!("{chord} ⚠ {}", conflicts.join(", "))
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id(SharedString::from(format!("key-rebind-{index}")))
                                    .role(Role::Button)
                                    .aria_label(format!("Rebind {action}"))
                                    .cursor(CursorStyle::PointingHand)
                                    .px_1()
                                    .rounded(px(3.0))
                                    .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                    .on_click(cx.listener(move |this, _e, _w, cx| {
                                        this.key_capture = Some(rebind_action.clone());
                                        cx.notify();
                                    }))
                                    .child("Rebind"),
                            )
                            .when(bound, |row| {
                                row.child(
                                    div()
                                        .id(SharedString::from(format!("key-unbind-{index}")))
                                        .role(Role::Button)
                                        .aria_label(format!("Unbind {action}"))
                                        .cursor(CursorStyle::PointingHand)
                                        .px_1()
                                        .rounded(px(3.0))
                                        .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                        .on_click(cx.listener(move |this, _e, _w, cx| {
                                            this.unbind_action(&unbind_action, cx);
                                        }))
                                        .child("Unbind"),
                                )
                            })
                            .when(overridden, |row| {
                                row.child(
                                    div()
                                        .id(SharedString::from(format!("key-reset-{index}")))
                                        .role(Role::Button)
                                        .aria_label(format!("Reset {action}"))
                                        .cursor(CursorStyle::PointingHand)
                                        .px_1()
                                        .rounded(px(3.0))
                                        .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                        .on_click(cx.listener(move |this, _e, _w, cx| {
                                            this.reset_binding(&reset_action, cx);
                                        }))
                                        .child("Reset"),
                                )
                            }),
                    )
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_color(rgb(0x0093_a4bb))
                    .child("Click Rebind, then press the new shortcut. Esc cancels."),
            )
            .children(rows)
    }

    fn render_settings(
        &mut self,
        window_size: gpui::Size<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current_page = self.settings_page;
        let tabs: Vec<_> = [
            (SettingsPage::General, "General"),
            (SettingsPage::Workspaces, "Workspaces"),
            (SettingsPage::CloudSync, "Cloud Sync"),
            (SettingsPage::Appearance, "Appearance"),
            (SettingsPage::Profiles, "Profiles"),
            (SettingsPage::Keys, "Keys"),
        ]
        .into_iter()
        .map(|(page, label)| {
            div()
                .id(SharedString::from(format!("settings-tab-{label}")))
                .role(Role::Tab)
                .aria_label(label)
                .aria_selected(current_page == page)
                .px_2()
                .py_1()
                .rounded(px(4.0))
                .cursor(CursorStyle::PointingHand)
                .bg(rgb(if current_page == page {
                    0x0031_3d4f
                } else {
                    TAB_IDLE
                }))
                .text_color(rgb(if current_page == page {
                    0x00ff_ffff
                } else {
                    DIM
                }))
                .hover(|s| s.bg(rgb(0x0026_3345)))
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    this.select_settings_page(page, cx);
                }))
                .child(label)
        })
        .collect();
        let content: gpui::AnyElement = match current_page {
            SettingsPage::General => self.render_settings_general(cx).into_any_element(),
            SettingsPage::Workspaces => self.render_settings_workspaces(cx).into_any_element(),
            SettingsPage::CloudSync => self.render_settings_cloud_sync(cx).into_any_element(),
            SettingsPage::Appearance => self.render_settings_appearance(cx).into_any_element(),
            SettingsPage::Profiles => self.render_settings_profiles(cx).into_any_element(),
            SettingsPage::Keys => self.render_settings_keys(cx).into_any_element(),
        };
        let panel_width = (f32::from(window_size.width) - 96.0).clamp(440.0, 780.0);
        let panel_height = (f32::from(window_size.height) - 24.0).clamp(320.0, 660.0);
        let content_max_height = (panel_height - 128.0).max(160.0);
        let mut panel =
            div()
                .id("settings-panel")
                .role(Role::Dialog)
                .aria_label("Settings")
                .occlude()
                .absolute()
                .top(px(12.0))
                .right(px(32.0))
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .w(px(panel_width))
                .max_h(px(panel_height))
                .rounded(px(8.0))
                .bg(rgb(0x001a_2432))
                .border_1()
                .border_color(rgb(0x0040_5068))
                .font_family(FONT)
                .text_sm()
                .text_color(rgb(0x00e8_eff8))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_1()
                        .child(div().text_color(rgb(0x00a9_b9cf)).child("Settings"))
                        .child(div().text_color(rgb(0x0078_879c)).child(SharedString::from(
                            format!("aspi-k v{}", env!("CARGO_PKG_VERSION")),
                        ))),
                )
                .child(
                    div()
                        .id("settings-tabs")
                        .role(Role::TabList)
                        .aria_label("Settings sections")
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .children(tabs),
                );
        if let Some(err) = &self.config_error {
            panel = panel.child(
                div()
                    .mx_3()
                    .my_1()
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(0x004a_1f24))
                    .text_color(rgb(0x00ff_b4b4))
                    .child(SharedString::from(format!("⚠ {err}"))),
            );
        }
        if let Some(notice) = &self.notice {
            panel = panel.child(
                div()
                    .mx_3()
                    .my_1()
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(0x001f_3548))
                    .text_color(rgb(0x009e_d8ff))
                    .child(SharedString::from(notice.clone())),
            );
        }
        panel
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .min_h(px(0.0))
                    .pr_1()
                    .id("settings-content")
                    .max_h(px(content_max_height))
                    .overflow_y_scroll()
                    .child(content),
            )
            .child(
                div()
                    .id("settings-close")
                    .role(Role::Button)
                    .aria_label("Done")
                    .flex_none()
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

    fn render_font_picker(
        &self,
        picker: &FontPickerState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let total = picker.names.len();
        let window_size = 12_usize;
        let start = picker
            .selected
            .saturating_sub(window_size / 2)
            .min(total.saturating_sub(window_size));
        let end = (start + window_size).min(total);
        let rows: Vec<_> = (start..end)
            .map(|index| {
                let name = picker.names[index].clone();
                let selected = index == picker.selected;
                div()
                    .id(SharedString::from(format!("font-pick-{index}")))
                    .role(Role::ListBoxOption)
                    .aria_label(name.clone())
                    .aria_selected(selected)
                    .w_full()
                    .truncate()
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(if selected { 0x0031_3d4f } else { TAB_IDLE }))
                    .text_color(rgb(if selected { 0x00ff_ffff } else { DIM }))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(rgb(0x0026_3345)))
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.apply_font_picker(name.clone(), cx);
                    }))
                    .child(SharedString::from(picker.names[index].clone()))
            })
            .collect();
        div()
            .id("font-picker")
            .role(Role::ListBox)
            .aria_label("Choose font family")
            .occlude()
            .absolute()
            .top(px(120.0))
            .left(px(140.0))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .w(px(420.0))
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
                    .child(SharedString::from(format!(
                        "Font family ({}/{total})",
                        picker.selected + 1
                    ))),
            )
            .children(rows)
            .child(
                div()
                    .px_3()
                    .text_color(rgb(0x0093_a4bb))
                    .child("↑↓ choose · Enter applies · Esc cancels"),
            )
    }

    fn render_form(&self, form: &ConfigForm, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<_> = form
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| {
                let active = form.active == index;
                let display = if matches!(form.kind, FormKind::CloudSync)
                    && index == 2
                    && !field.value.is_empty()
                {
                    "•".repeat(field.value.chars().count())
                } else {
                    field.value.clone()
                };
                div()
                    .id(SharedString::from(format!("form-field-{index}")))
                    .role(Role::TextInput)
                    .aria_label(field.label)
                    .aria_value(display.clone())
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(if active { 0x0031_3d4f } else { TAB_IDLE }))
                    .cursor(CursorStyle::PointingHand)
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        if let Some(form) = &mut this.form {
                            form.active = index;
                            form.error = None;
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(110.0))
                            .flex_none()
                            .text_color(rgb(0x00a9_b9cf))
                            .child(field.label),
                    )
                    .child(
                        div()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_color(rgb(0x00e8_eff8))
                            .child(SharedString::from(format!(
                                "{}{}",
                                display,
                                if active { "▏" } else { "" }
                            ))),
                    )
            })
            .collect();
        let help = match form.kind {
            FormKind::Theme => {
                "Tab/↑↓ switch field · Enter validates & saves · Esc cancels · ANSI: 16 comma-separated #rrggbb · Import: kitty/alacritty/iTerm2/Windows Terminal/base16 · Light/Dark + Follow system (true/false)"
            }
            FormKind::Profile { .. } => {
                "Tab/↑↓ switch field · Enter saves · Esc cancels · Args support quotes · Env: KEY=VALUE, KEY2=VALUE2 · Startup cmds separated by literal \\n · SSH target/remote command override shell"
            }
            FormKind::Transfer { .. } => {
                "Tab/↑↓ switch field · Enter runs transfer in background · Esc cancels · Local supports quoted multiple paths/dirs (uploaded into remote dir) · Remote dir downloads into local dir · ~ expands"
            }
            FormKind::Triggers => {
                "pattern|action|enabled|title|body; ... · action: notify/bell/attention · title/body support $0/$1 · Esc cancels"
            }
            FormKind::Hotkey => {
                "Global hotkey syntax (global-hotkey): e.g. ctrl+Backquote, Super+Space; empty disables · Enter saves · Esc cancels"
            }
            FormKind::TabColors => {
                "Hex colors (#rrggbb), empty clears override · Enter saves · Esc cancels"
            }
            FormKind::Font => {
                "Tab/↑↓ switch field · Enter saves · Esc cancels · Fallbacks comma-separated · Features: +ss01, -calt, smpl=2 · Bold/italic families · Minimum contrast 1.0–21.0 · Symbol map: U+E0A0-U+E0A3=Family; ..."
            }
            FormKind::CloudSync => {
                "Repository: owner/repo or https://github.com/owner/repo · Branch defaults to main · Token: fine-grained PAT with Contents read/write (leave blank to keep saved token · stored in OS keychain) · Enter saves · Esc cancels"
            }
        };
        let mut body = div()
            .id("config-form")
            .role(Role::Dialog)
            .aria_label(form.title.clone())
            .occlude()
            .absolute()
            .top(px(90.0))
            .left(px(170.0))
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .w(px(560.0))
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
                    .child(SharedString::from(form.title.clone())),
            )
            .children(rows);
        if let Some(err) = &form.error {
            body = body.child(
                div()
                    .mx_3()
                    .my_1()
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(0x004a_1f24))
                    .text_color(rgb(0x00ff_b4b4))
                    .child(SharedString::from(format!("⚠ {err}"))),
            );
        } else if let Some(warning) = form_warning(form, &self.config) {
            body = body.child(
                div()
                    .mx_3()
                    .my_1()
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .bg(rgb(0x004a_3a10))
                    .text_color(rgb(0x00fbbf24))
                    .child(SharedString::from(format!("⚠ {warning}"))),
            );
        }
        body.child(div().px_3().py_1().text_color(rgb(0x0093_a4bb)).child(help))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(
                        div()
                            .id("form-cancel")
                            .role(Role::Button)
                            .aria_label("Cancel")
                            .cursor(CursorStyle::PointingHand)
                            .px_3()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(TAB_IDLE))
                            .hover(|s| s.bg(rgb(0x0031_3d4f)))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.form = None;
                                cx.notify();
                            }))
                            .child("Cancel"),
                    )
                    .child(
                        div()
                            .id("form-save")
                            .role(Role::Button)
                            .aria_label("Save")
                            .cursor(CursorStyle::PointingHand)
                            .px_3()
                            .py_1()
                            .rounded(px(4.0))
                            .bg(rgb(0x0031_3d4f))
                            .hover(|s| s.bg(rgb(0x0026_3345)))
                            .on_click(cx.listener(|this, _e, _w, cx| this.submit_form(cx)))
                            .child("Save"),
                    ),
            )
    }

    fn render_key_capture(&self, action: &str) -> impl IntoElement {
        div()
            .id("key-capture")
            .role(Role::Dialog)
            .aria_label("Rebind shortcut")
            .occlude()
            .absolute()
            .top(px(170.0))
            .left(px(250.0))
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .w(px(400.0))
            .rounded(px(8.0))
            .bg(rgb(0x001a_2432))
            .border_1()
            .border_color(rgb(0x0040_5068))
            .font_family(FONT)
            .text_sm()
            .text_color(rgb(0x00e8_eff8))
            .child(SharedString::from(format!("Rebind: {action}")))
            .child(
                div()
                    .text_color(rgb(0x00a9_b9cf))
                    .child("Press the new shortcut now (e.g. Ctrl+Shift+T)"),
            )
            .child(div().text_color(rgb(0x0093_a4bb)).child("Esc cancels"))
    }

    fn render_picker(&mut self, selected: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let names = aspi_k_config::profile_names(&self.config);
        let rows: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let profile = aspi_k_config::profile_named(&self.config, Some(name));
                let shell = profile_command_preview(&profile);
                let label = profile
                    .group
                    .as_deref()
                    .map(|group| format!("[{group}] {name}"))
                    .unwrap_or_else(|| name.clone());
                div()
                    .id(SharedString::from(format!("picker-{index}")))
                    .role(Role::ListBoxOption)
                    .aria_label(name.clone())
                    .aria_selected(index == selected)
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
                    .child(SharedString::from(label))
                    .child(SharedString::from(shell))
            })
            .collect();

        div()
            .id("profile-picker")
            .role(Role::ListBox)
            .aria_label("Open a tab with profile")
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
        let (query, case_sensitive, whole_word, regex) = match &self.search {
            Some(state) => (
                state.query.clone(),
                state.case_sensitive,
                state.whole_word,
                state.regex,
            ),
            None => return,
        };
        let tab = self.active_mut();
        let matches = tab
            .term
            .search_with_regex_options(&query, case_sensitive, whole_word, regex);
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
    fn run_action(&mut self, action: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match action {
            "new_window" => self.open_new_window(cx),
            "new_tab" => self.open_tab(cx),
            "link_hints" => self.open_hints(cx),
            "copy_mode" => self.open_copy_mode(cx),
            "toggle_broadcast" => self.toggle_broadcast(cx),
            "reopen_tab" => self.reopen_closed_tab(cx),
            "rename_tab" => {
                let index = self.active;
                self.open_rename_tab_prompt(index, cx);
            }
            "duplicate_tab" => self.duplicate_tab(cx),
            "pane_maximize" => {
                self.active_tab_mut().toggle_maximize();
                cx.notify();
            }
            "swap_pane_next" => self.swap_focused_pane(true, cx),
            "swap_pane_prev" => self.swap_focused_pane(false, cx),
            "grow_pane" => self.resize_focused_pane(0.05, cx),
            "shrink_pane" => self.resize_focused_pane(-0.05, cx),
            "rotate_split" => self.rotate_focused_split(cx),
            "clear_scrollback" => self.clear_scrollback(cx),
            "select_all" => self.select_all(cx),
            "reset_terminal" => self.reset_terminal(cx),
            "copy_screen" => self.copy_screen(cx),
            "copy_current_line" => self.copy_current_line(cx),
            "clear_selection" => self.clear_selection(cx),
            "close_pane" => {
                self.close_active_pane(cx);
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
                    self.request_paste(text, cx);
                }
            }
            "profile_picker" => self.open_picker(cx),
            "search" => {
                self.search = Some(SearchState {
                    query: String::new(),
                    matches: Vec::new(),
                    current: 0,
                    case_sensitive: false,
                    whole_word: false,
                    regex: false,
                    history_pos: None,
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
                self.jump_prompt(action == "prompt_down", cx);
            }
            "minimize_window" => {
                window.minimize_window();
                cx.notify();
            }
            "maximize_window" => {
                window.zoom_window();
                cx.notify();
            }
            "toggle_fullscreen" => {
                window.toggle_fullscreen();
                cx.notify();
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

    fn reopen_closed_tab(&mut self, cx: &mut Context<Self>) {
        let Some(node) = self.closed_tabs.pop() else {
            return;
        };
        let tab = Tab::from_session(&self.palette, &self.config, &node);
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        if stats_enabled() {
            eprintln!("aspi-k tabs: reopened closed tab");
        }
        cx.notify();
    }

    fn duplicate_tab(&mut self, cx: &mut Context<Self>) {
        let index = self.active;
        self.duplicate_tab_at(index, cx);
    }

    fn duplicate_tab_at(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(source) = self.tabs.get(index) else {
            return;
        };
        let focused = source.focused();
        let profile = focused.profile.clone();
        let cwd = focused.current_cwd();
        let custom_title = source.custom_title.clone();
        let mut tab = Tab::new_with_profile_at(
            &self.palette,
            &self.config,
            profile.as_deref(),
            cwd.as_deref().map(std::path::Path::new),
        );
        tab.custom_title = custom_title;
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        if stats_enabled() {
            eprintln!(
                "aspi-k tabs: duplicated -> {} tabs, active {}",
                self.tabs.len(),
                self.active
            );
        }
        cx.notify();
    }

    fn open_rename_tab_prompt(&mut self, index: usize, cx: &mut Context<Self>) {
        let current = self
            .tabs
            .get(index)
            .and_then(|tab| tab.custom_title.clone())
            .unwrap_or_default();
        self.rename_tab_prompt = Some((index, current));
        self.tab_menu = None;
        cx.notify();
    }

    fn run_tab_menu_item(&mut self, tab: usize, item: usize, cx: &mut Context<Self>) {
        self.tab_menu = None;
        match item {
            0 => {
                if tab < self.tabs.len() {
                    self.switch_tab(tab, cx);
                    self.open_rename_tab_prompt(tab, cx);
                }
            }
            1 => self.duplicate_tab_at(tab, cx),
            2 => self.open_tab(cx),
            3 => self.close_tab(tab, cx),
            _ => {}
        }
    }

    fn close_active_pane(&mut self, cx: &mut Context<Self>) {
        let tab = self.active;
        let pane = self.active_tab().focused;
        if self.active_tab().focused().has_running_job() {
            self.confirm = Some(ConfirmPrompt {
                action: ConfirmAction::ClosePane { tab, pane },
                message: "Close pane with a running job?".to_string(),
            });
            cx.notify();
        } else {
            self.close_active_pane_force(cx);
        }
    }

    fn close_active_pane_force(&mut self, cx: &mut Context<Self>) {
        if self.active_tab_mut().close_focused() {
            cx.notify();
        } else {
            let active = self.active;
            self.close_tab_force(active, cx);
        }
    }

    /// Close the tab at `index`, asking first when a pane has a running job.
    fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        if self.tabs[index].has_running_job() {
            self.tab_menu = None;
            self.confirm = Some(ConfirmPrompt {
                action: ConfirmAction::CloseTab(index),
                message: format!(
                    "Close tab \"{}\" with a running job?",
                    self.tabs[index].focused().title()
                ),
            });
            cx.notify();
            return;
        }
        self.close_tab_force(index, cx);
    }

    /// Close the tab at `index`. Closing the last tab closes the window.
    fn close_tab_force(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.tab_menu = None;
        let node = self.tabs[index].session_node();
        self.closed_tabs.push(node);
        if self.closed_tabs.len() > 10 {
            self.closed_tabs.remove(0);
        }
        let mut closed = self.tabs.remove(index);
        for pane in closed.panes.values_mut() {
            pane.shutdown_gracefully();
        }
        if self.tabs.is_empty() {
            if self.persist_session {
                // Last tab closed deliberately: start fresh next time, and clear
                // the active workspace's saved state too.
                self.last_session = None;
                self.last_workspace = None;
                self.save_session();
                cx.quit();
            } else {
                // Secondary windows do not own the saved session; keep the app
                // alive with a fresh tab instead of quitting all windows.
                self.tabs.push(Tab::new(&self.palette, &self.config));
                self.active = 0;
                cx.notify();
            }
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
        self.copy_mode = None;
        if index < self.tabs.len() && index != self.active {
            self.active = index;
            self.tabs[index].focused_mut().bell = false;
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
        self.tabs[self.active].focused_mut().bell = false;
        if stats_enabled() {
            eprintln!("aspi-k tabs: cycle -> active {}", self.active);
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;

        // Waiting for a shortcut to bind: the next non-modifier key wins.
        if let Some(action) = self.key_capture.clone() {
            let key = event.keystroke.key.as_str();
            if key == "escape" {
                self.key_capture = None;
                cx.notify();
                return;
            }
            if matches!(
                key,
                "" | "shift"
                    | "control"
                    | "alt"
                    | "platform"
                    | "cmd"
                    | "super"
                    | "meta"
                    | "capslock"
                    | "function"
            ) {
                return;
            }
            let mut chord = String::new();
            if modifiers.control {
                chord.push_str("ctrl-");
            }
            if modifiers.alt {
                chord.push_str("alt-");
            }
            if modifiers.shift {
                chord.push_str("shift-");
            }
            if modifiers.platform {
                chord.push_str("platform-");
            }
            chord.push_str(&key.to_ascii_lowercase());
            self.config.keys.insert(action.clone(), chord.clone());
            self.persist_config();
            self.keys = aspi_k_config::resolve_keys(&self.config);
            self.key_capture = None;
            if stats_enabled() {
                eprintln!("aspi-k keys: bound {action:?} -> {chord:?}");
            }
            cx.notify();
            return;
        }

        // GitHub sign-in modal owns Escape while waiting for authorization.
        if self.cloud_sync_login_job.is_some() || self.cloud_sync_login_modal.is_some() {
            if event.keystroke.key.as_str() == "escape" {
                self.cancel_github_login(cx);
            }
            return;
        }

        // Cloud review / close review popups own the keyboard while open.
        if self.cloud_review.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => self.cancel_cloud_review(cx),
                "enter" => self.apply_cloud_review(cx),
                _ => {}
            }
            return;
        }
        if self.close_review.is_some() {
            if event.keystroke.key.as_str() == "escape" {
                self.close_review = None;
                cx.notify();
            }
            return;
        }

        // Keyboard copy/selection mode captures movement/copy keys.
        if self.copy_mode.is_some() {
            let keystroke = event.keystroke.clone();
            self.handle_copy_mode_key(&keystroke, cx);
            return;
        }

        // Hints mode captures keys until a label is chosen or Esc is pressed.
        if self.hints.is_some() {
            let key = event.keystroke.key.clone();
            self.handle_hint_key(&key, cx);
            return;
        }

        // The config form modal owns the keyboard while open.
        if self.form.is_some() {
            let key = event.keystroke.key.as_str();
            match key {
                "escape" => {
                    self.form = None;
                    cx.notify();
                    return;
                }
                "enter" => {
                    self.submit_form(cx);
                    return;
                }
                "tab" | "down" => {
                    if let Some(form) = &mut self.form {
                        let count = form.fields.len().max(1);
                        form.active = (form.active + 1) % count;
                        form.error = None;
                    }
                    cx.notify();
                    return;
                }
                "up" => {
                    if let Some(form) = &mut self.form {
                        let count = form.fields.len().max(1);
                        form.active = (form.active + count - 1) % count;
                        form.error = None;
                    }
                    cx.notify();
                    return;
                }
                "backspace" => {
                    if let Some(form) = &mut self.form
                        && let Some(field) = form.fields.get_mut(form.active)
                    {
                        field.value.pop();
                        form.error = None;
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
            if !modifiers.control && !modifiers.alt {
                let typed = event
                    .keystroke
                    .key_char
                    .as_ref()
                    .and_then(|text| {
                        let mut chars = text.chars();
                        match (chars.next(), chars.next()) {
                            (Some(c), None) if !c.is_control() => Some(c),
                            _ => None,
                        }
                    })
                    .or_else(|| {
                        let mut chars = key.chars();
                        match (chars.next(), chars.next()) {
                            (Some(c), None) if !c.is_control() => Some(c),
                            _ => None,
                        }
                    });
                if let Some(ch) = typed {
                    if let Some(form) = &mut self.form
                        && let Some(field) = form.fields.get_mut(form.active)
                    {
                        field.value.push(ch);
                        form.error = None;
                    }
                    cx.notify();
                }
            }
            return;
        }

        // The font picker owns the keyboard while open.
        if self.font_picker.is_some() {
            let key = event.keystroke.key.as_str();
            match key {
                "escape" => {
                    self.font_picker = None;
                    cx.notify();
                    return;
                }
                "enter" => {
                    let chosen = self
                        .font_picker
                        .as_ref()
                        .and_then(|picker| picker.names.get(picker.selected).cloned());
                    if let Some(name) = chosen {
                        self.apply_font_picker(name, cx);
                    }
                    return;
                }
                "up" => {
                    if let Some(picker) = &mut self.font_picker {
                        let count = picker.names.len().max(1);
                        picker.selected = (picker.selected + count - 1) % count;
                    }
                    cx.notify();
                    return;
                }
                "down" => {
                    if let Some(picker) = &mut self.font_picker {
                        let count = picker.names.len().max(1);
                        picker.selected = (picker.selected + 1) % count;
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
            return;
        }

        // A confirmation dialog owns the keyboard while open.
        if self.confirm.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.confirm = None;
                    cx.notify();
                }
                "enter" => self.confirm_accept(cx),
                _ => {}
            }
            return;
        }

        // The config export/import path prompt owns the keyboard while open.
        if self.config_io_prompt.is_some() {
            let key = event.keystroke.key.as_str();
            match key {
                "escape" => {
                    self.config_io_prompt = None;
                    cx.notify();
                    return;
                }
                "enter" => {
                    self.submit_config_io_prompt(cx);
                    return;
                }
                "backspace" => {
                    if let Some(prompt) = &mut self.config_io_prompt {
                        prompt.value.pop();
                        prompt.error = None;
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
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
                        let mut it = key.chars();
                        match (it.next(), it.next()) {
                            (Some(c), None) => Some(c),
                            _ => None,
                        }
                    })
                && let Some(prompt) = &mut self.config_io_prompt
            {
                prompt.value.push(ch);
                prompt.error = None;
                cx.notify();
            }
            return;
        }

        // The rename-workspace prompt owns the keyboard while open.
        if self.rename_workspace_prompt.is_some() {
            let key = event.keystroke.key.as_str();
            match key {
                "escape" => {
                    self.rename_workspace_prompt = None;
                    cx.notify();
                    return;
                }
                "enter" => {
                    if let Some((old, new)) = self.rename_workspace_prompt.take() {
                        let new = new.trim().to_string();
                        if !new.is_empty() {
                            let workspaces = session::load_workspace_store();
                            if let Some(renamed) =
                                session::rename_workspace(&workspaces, &old, &new)
                            {
                                match session::save_workspace_store(&renamed) {
                                    Ok(()) => {
                                        let mut config_changed = false;
                                        if self.config.default_workspace.as_deref()
                                            == Some(old.as_str())
                                        {
                                            self.config.default_workspace = Some(new.clone());
                                            config_changed = true;
                                        }
                                        if self.active_workspace.as_deref() == Some(old.as_str()) {
                                            self.active_workspace = Some(new.clone());
                                            self.last_workspace = None;
                                            self.last_session = None;
                                        }
                                        if config_changed {
                                            self.persist_config();
                                        }
                                        if stats_enabled() {
                                            eprintln!(
                                                "aspi-k workspace: renamed {old:?} -> {new:?}"
                                            );
                                        }
                                    }
                                    Err(err) => {
                                        eprintln!("aspi-k: could not save workspaces: {err}")
                                    }
                                }
                            }
                        }
                    }
                    cx.notify();
                    return;
                }
                "backspace" => {
                    if let Some((_, new)) = &mut self.rename_workspace_prompt {
                        new.pop();
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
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
                        let mut it = key.chars();
                        match (it.next(), it.next()) {
                            (Some(c), None) => Some(c),
                            _ => None,
                        }
                    })
                && let Some((_, new)) = &mut self.rename_workspace_prompt
            {
                new.push(ch);
                cx.notify();
            }
            return;
        }

        // The rename-tab prompt owns the keyboard while open.
        if self.rename_tab_prompt.is_some() {
            let key = event.keystroke.key.as_str();
            match key {
                "escape" => {
                    self.rename_tab_prompt = None;
                    cx.notify();
                    return;
                }
                "enter" => {
                    if let Some((index, title)) = self.rename_tab_prompt.take() {
                        let title = title.trim();
                        if let Some(tab) = self.tabs.get_mut(index) {
                            tab.custom_title = if title.is_empty() {
                                None
                            } else {
                                Some(display_title(title))
                            };
                        }
                    }
                    cx.notify();
                    return;
                }
                "backspace" => {
                    if let Some((_, title)) = &mut self.rename_tab_prompt {
                        title.pop();
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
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
                        let mut it = key.chars();
                        match (it.next(), it.next()) {
                            (Some(c), None) => Some(c),
                            _ => None,
                        }
                    })
                && let Some((_, title)) = &mut self.rename_tab_prompt
            {
                title.push(ch);
                cx.notify();
            }
            return;
        }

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

        // The workspace-name prompt owns the keyboard while open.
        if self.workspace_prompt.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.workspace_prompt = None;
                    cx.notify();
                    return;
                }
                "enter" => {
                    let name = self
                        .workspace_prompt
                        .take()
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if !name.is_empty() {
                        let exists = session::load_workspace_store()
                            .iter()
                            .any(|(existing, _)| existing == &name);
                        if exists {
                            self.confirm = Some(ConfirmPrompt {
                                action: ConfirmAction::OverwriteWorkspace(name.clone()),
                                message: format!("Overwrite saved workspace \"{name}\"?"),
                            });
                        } else {
                            self.save_workspace_named(&name, cx);
                        }
                    }
                    cx.notify();
                    return;
                }
                "backspace" => {
                    if let Some(query) = &mut self.workspace_prompt {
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
                if let Some(query) = &mut self.workspace_prompt {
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
                    self.run_command(window, cx);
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

        // The tab context menu owns the keyboard while open.
        if let Some((tab, selected, _, _)) = self.tab_menu {
            match event.keystroke.key.as_str() {
                "up" => {
                    self.tab_menu = Some((
                        tab,
                        (selected + TAB_MENU_ITEMS.len() - 1) % TAB_MENU_ITEMS.len(),
                        0.0,
                        0.0,
                    ));
                    cx.notify();
                }
                "down" => {
                    self.tab_menu = Some((tab, (selected + 1) % TAB_MENU_ITEMS.len(), 0.0, 0.0));
                    cx.notify();
                }
                "escape" => {
                    self.tab_menu = None;
                    cx.notify();
                }
                "enter" => {
                    self.run_tab_menu_item(tab, selected, cx);
                }
                _ => {}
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
            && self.run_action(&action, window, cx)
        {
            return;
        }

        // The search box owns the keyboard while it is open.
        if self.search.is_some() {
            if modifiers.control && event.keystroke.key.eq_ignore_ascii_case("i") {
                if let Some(state) = &mut self.search {
                    state.case_sensitive = !state.case_sensitive;
                }
                self.run_search(cx);
                return;
            }
            if modifiers.control && event.keystroke.key.eq_ignore_ascii_case("w") {
                if let Some(state) = &mut self.search {
                    state.whole_word = !state.whole_word;
                }
                self.run_search(cx);
                return;
            }
            if modifiers.control && event.keystroke.key.eq_ignore_ascii_case("r") {
                if let Some(state) = &mut self.search {
                    state.regex = !state.regex;
                }
                self.run_search(cx);
                return;
            }
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.remember_search();
                    let palette = self.palette;
                    self.search = None;
                    self.active_mut().refresh(&palette);
                    cx.notify();
                }
                "enter" => self.step_search(!event.keystroke.modifiers.shift, cx),
                "up" => {
                    self.search_history_step(true, cx);
                }
                "down" => {
                    self.search_history_step(false, cx);
                }
                "backspace" => {
                    if let Some(state) = &mut self.search {
                        state.query.pop();
                        state.history_pos = None;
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
                            state.history_pos = None;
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
        let flags = self.active().term.kitty_keyboard_flags();
        let event_type = if event.is_held { 2 } else { 1 };
        let app_cursor = self.active().term.application_cursor_keys();
        let Some(bytes) =
            Self::encode_key_with_options(&event.keystroke, flags, event_type, app_cursor)
        else {
            return;
        };
        self.typed += 1;
        self.last_input = Instant::now();
        self.write_input(&bytes);
    }

    /// Translate a keystroke into the bytes a terminal expects.
    ///
    /// This is deliberately a small, explicit mapping rather than a keymap file:
    /// M1 needs "I can type into it", and the full keymap with configurable
    /// bindings and the kitty protocol is M3 work. Anything unmapped is dropped
    /// rather than guessed at.
    /// Legacy (non-kitty) key encoding. Kept for tests and as the fallback when the
    /// active terminal has not enabled the kitty keyboard protocol.
    #[cfg(test)]
    #[must_use]
    pub fn encode_key(keystroke: &gpui::Keystroke) -> Option<Vec<u8>> {
        Self::encode_key_legacy(keystroke, false)
    }

    fn encode_key_legacy(keystroke: &gpui::Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
        let ctrl = keystroke.modifiers.control;
        let alt = keystroke.modifiers.alt;

        let seq = match keystroke.key.as_str() {
            "enter" => "\r".to_string(),
            "tab" => "\t".to_string(),
            "backspace" => "\x7f".to_string(),
            "escape" => "\x1b".to_string(),
            "up" => if app_cursor { "\x1bOA" } else { "\x1b[A" }.to_string(),
            "down" => if app_cursor { "\x1bOB" } else { "\x1b[B" }.to_string(),
            "right" => if app_cursor { "\x1bOC" } else { "\x1b[C" }.to_string(),
            "left" => if app_cursor { "\x1bOD" } else { "\x1b[D" }.to_string(),
            "home" => if app_cursor { "\x1bOH" } else { "\x1b[H" }.to_string(),
            "end" => if app_cursor { "\x1bOF" } else { "\x1b[F" }.to_string(),
            "pageup" => "\x1b[5~".to_string(),
            "pagedown" => "\x1b[6~".to_string(),
            "delete" => "\x1b[3~".to_string(),
            // Keypad key names that some platforms/tests pass explicitly. On
            // Linux GPUI strips the `kp_` prefix and delivers regular names, so
            // these are mostly portable fallbacks.
            "kp_0" | "numpad0" | "numpad_0" => "0".to_string(),
            "kp_1" | "numpad1" | "numpad_1" => "1".to_string(),
            "kp_2" | "numpad2" | "numpad_2" => "2".to_string(),
            "kp_3" | "numpad3" | "numpad_3" => "3".to_string(),
            "kp_4" | "numpad4" | "numpad_4" => "4".to_string(),
            "kp_5" | "numpad5" | "numpad_5" => "5".to_string(),
            "kp_6" | "numpad6" | "numpad_6" => "6".to_string(),
            "kp_7" | "numpad7" | "numpad_7" => "7".to_string(),
            "kp_8" | "numpad8" | "numpad_8" => "8".to_string(),
            "kp_9" | "numpad9" | "numpad_9" => "9".to_string(),
            "kp_decimal" | "numpaddecimal" | "numpad_decimal" | "kp_period" => ".".to_string(),
            "kp_divide" | "numpaddivide" | "numpad_divide" | "kp_div" => "/".to_string(),
            "kp_multiply" | "numpadmultiply" | "numpad_multiply" | "kp_mul" => "*".to_string(),
            "kp_subtract" | "numpadsubtract" | "numpad_subtract" | "kp_sub" => "-".to_string(),
            "kp_add" | "numpadadd" | "numpad_add" | "kp_plus" => "+".to_string(),
            "kp_equal" | "numpadequal" | "numpad_equal" => "=".to_string(),
            "kp_separator" | "numpadseparator" | "numpad_separator" => ",".to_string(),
            "kp_enter" | "numpadenter" | "numpad_enter" => "\r".to_string(),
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

    /// Kitty functional key codepoints from the protocol's private-use table.
    fn kitty_functional_key(key: &str) -> Option<u32> {
        let lower = key.to_ascii_lowercase();
        let keypad = lower
            .strip_prefix("kp_")
            .or_else(|| lower.strip_prefix("numpad_"))
            .or_else(|| lower.strip_prefix("numpad"))
            .or_else(|| lower.strip_prefix("kp"));
        if let Some(pad) = keypad {
            let mapped = match pad {
                "0" => Some(57399),
                "1" => Some(57400),
                "2" => Some(57401),
                "3" => Some(57402),
                "4" => Some(57403),
                "5" => Some(57404),
                "6" => Some(57405),
                "7" => Some(57406),
                "8" => Some(57407),
                "9" => Some(57408),
                "decimal" | "period" | "." => Some(57409),
                "divide" | "div" | "/" => Some(57410),
                "multiply" | "mul" | "*" => Some(57411),
                "subtract" | "sub" | "-" => Some(57412),
                "add" | "plus" | "+" => Some(57413),
                "enter" | "return" => Some(57414),
                "equal" | "=" => Some(57415),
                "separator" | "," => Some(57416),
                "left" => Some(57417),
                "right" => Some(57418),
                "up" => Some(57419),
                "down" => Some(57420),
                "pageup" | "prior" => Some(57421),
                "pagedown" | "next" => Some(57422),
                "home" => Some(57423),
                "end" => Some(57424),
                "insert" => Some(57425),
                "delete" => Some(57426),
                "begin" | "center" => Some(57427),
                _ => None,
            };
            if mapped.is_some() {
                return mapped;
            }
        }
        let compact = lower.replace(['_', '-'], "");
        let media = match compact.as_str() {
            "xf86audioplay" | "audioplay" | "mediaplay" => Some(57428),
            "xf86audiopause" | "audiopause" | "mediapause" => Some(57429),
            "xf86audioplaypause" | "audioplaypause" | "mediaplaypause" => Some(57430),
            "xf86audioreverse" | "audioreverse" | "mediareverse" => Some(57431),
            "xf86audiostop" | "audiostop" | "mediastop" => Some(57432),
            "xf86audioforward" | "audioforward" | "mediafastforward" => Some(57433),
            "xf86audiorewind" | "audiorewind" | "mediarewind" => Some(57434),
            "xf86audionext" | "audionext" | "mediatracknext" => Some(57435),
            "xf86audioprev" | "audioprev" | "mediatrackprevious" => Some(57436),
            "xf86audiorecord" | "audiorecord" | "mediarecord" => Some(57437),
            "xf86audiolowervolume" | "audiolowervolume" | "lowervolume" | "medialowervolume" => {
                Some(57438)
            }
            "xf86audioraisevolume" | "audioraisevolume" | "raisevolume" | "mediaraisevolume" => {
                Some(57439)
            }
            "xf86audiomute" | "audiomute" | "mutevolume" | "mediamutevolume" => Some(57440),
            _ => None,
        };
        if media.is_some() {
            return media;
        }
        match lower.as_str() {
            "escape" => Some(27),
            "enter" => Some(13),
            "tab" => Some(9),
            "backspace" => Some(127),
            "insert" => Some(57348),
            "delete" => Some(57349),
            "left" => Some(57350),
            "right" => Some(57351),
            "up" => Some(57352),
            "down" => Some(57353),
            "pageup" => Some(57354),
            "pagedown" => Some(57355),
            "home" => Some(57356),
            "end" => Some(57357),
            "capslock" | "caps_lock" => Some(57358),
            "scrolllock" | "scroll_lock" => Some(57359),
            "numlock" | "num_lock" => Some(57360),
            "printscreen" | "print_screen" => Some(57361),
            "pause" => Some(57362),
            "menu" => Some(57363),
            _ if lower.starts_with('f') => lower[1..]
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=35).contains(n))
                .map(|n| 57363 + n),
            _ => None,
        }
    }

    /// Translate a keystroke using the kitty keyboard protocol flags active on
    /// the terminal. `event_type` is 1 = press, 2 = repeat, 3 = release.
    fn encode_key_with_mode(
        keystroke: &gpui::Keystroke,
        flags: u8,
        event_type: u8,
    ) -> Option<Vec<u8>> {
        Self::encode_key_with_options(keystroke, flags, event_type, false)
    }

    fn encode_key_with_options(
        keystroke: &gpui::Keystroke,
        flags: u8,
        event_type: u8,
        app_cursor: bool,
    ) -> Option<Vec<u8>> {
        if flags == 0 {
            return Self::encode_key_legacy(keystroke, app_cursor);
        }
        let ctrl = keystroke.modifiers.control;
        let alt = keystroke.modifiers.alt;
        let shift = keystroke.modifiers.shift;
        let platform = keystroke.modifiers.platform;
        let key = keystroke.key.as_str();
        // Compose can produce multi-codepoint text (e.g. base letter + combining
        // mark). Emit it as UTF-8 text rather than collapsing it to one codepoint.
        if let Some(text) = keystroke.key_char.as_deref()
            && text.chars().count() > 1
        {
            let mut bytes = Vec::with_capacity(text.len() + 1);
            if alt {
                bytes.push(0x1b);
            }
            bytes.extend_from_slice(text.as_bytes());
            return Some(bytes);
        }
        let functional = Self::kitty_functional_key(key);
        let use_csi = flags & 8 != 0
            || flags & 2 != 0
            || flags & 4 != 0
            || functional.is_some()
            || ctrl
            || alt
            || platform;
        if !use_csi {
            return Self::encode_key_legacy(keystroke, app_cursor);
        }
        let mut mods = 0_u8;
        if shift {
            mods |= 1;
        }
        if alt {
            mods |= 2;
        }
        if ctrl {
            mods |= 4;
        }
        if platform {
            mods |= 8;
        }
        let key_char = keystroke.key_char.as_deref().and_then(|text| {
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Some(c),
                _ => None,
            }
        });
        let (base, shifted, text) = if let Some(code) = functional {
            (code, None, None)
        } else if key == "space" {
            (32_u32, None, Some(32_u32))
        } else {
            let key_chars: Vec<char> = key.chars().collect();
            let base_ch = if key_chars.len() == 1 {
                key_chars[0]
            } else if let Some(ch) = key_char {
                ch
            } else {
                return Self::encode_key_legacy(keystroke, app_cursor);
            };
            let base_cp = base_ch as u32;
            let mut shifted_cp = None;
            let mut text_cp = None;
            if shift {
                if let Some(ch) = key_char {
                    if ch != base_ch {
                        shifted_cp = Some(ch as u32);
                        text_cp = Some(ch as u32);
                    }
                } else if base_ch.is_ascii_alphabetic() {
                    let upper = base_ch.to_ascii_uppercase();
                    shifted_cp = Some(upper as u32);
                    text_cp = Some(upper as u32);
                }
            }
            if !shift && let Some(ch) = key_char {
                text_cp = Some(ch as u32);
            }
            let text_cp = if ctrl || alt {
                None
            } else {
                text_cp.or(Some(base_cp))
            };
            (base_cp, shifted_cp, text_cp)
        };
        let mut first = base.to_string();
        if flags & 4 != 0
            && let Some(shifted) = shifted
        {
            first.push(':');
            first.push_str(&shifted.to_string());
        }
        let mut out = format!("\x1b[{first}");
        let associated = text.filter(|_| event_type != 3);
        let need_mods = mods != 0 || flags & 2 != 0 || (flags & 16 != 0 && associated.is_some());
        if need_mods {
            out.push(';');
            let mod_field = mods + 1;
            if flags & 2 != 0 {
                out.push_str(&format!("{mod_field}:{event_type}"));
            } else {
                out.push_str(&mod_field.to_string());
            }
            if flags & 16 != 0
                && let Some(code) = associated
            {
                out.push(';');
                out.push_str(&code.to_string());
            }
        }
        out.push('u');
        Some(out.into_bytes())
    }

    fn send_focus_report(&mut self, focused: bool, _cx: &mut Context<Self>) {
        if !self.active().term.focus_reporting() {
            return;
        }
        let seq: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
        self.active_mut().write(seq);
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, cx: &mut Context<Self>) {
        if self.form.is_some()
            || self.key_capture.is_some()
            || self.profile_prompt.is_some()
            || self.workspace_prompt.is_some()
            || self.commands.is_some()
            || self.picker.is_some()
            || self.menu.is_some()
            || self.settings_open
        {
            return;
        }
        let flags = self.active().term.kitty_keyboard_flags();
        if flags & 2 == 0 {
            return;
        }
        if let Some(bytes) = Self::encode_key_with_mode(&event.keystroke, flags, 3) {
            self.write_input(&bytes);
            cx.notify();
        }
    }

    fn render_strip(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let update_chip = self
            .pending_update
            .as_ref()
            .map(|update| update.tag.clone())
            .filter(|tag| self.dismissed_update_tag.as_deref() != Some(tag.as_str()));
        let tabs_cfg = self.config.tabs.clone();
        let active_bg = tabs_cfg
            .active_color
            .as_deref()
            .and_then(|value| aspi_k_themes::parse_hex(value).ok())
            .map_or(TAB_ACTIVE, |color| color.to_u32());
        let inactive_bg = tabs_cfg
            .inactive_color
            .as_deref()
            .and_then(|value| aspi_k_themes::parse_hex(value).ok())
            .map_or(TAB_IDLE, |color| color.to_u32());
        let compact = tabs_cfg.compact;
        let tabs: Vec<_> = (0..self.tabs.len())
            .map(|index| {
                let is_active = index == self.active;
                let title = self.tabs[index].title();
                let exit = self.tabs[index].focused().term.last_exit_code();
                let progress = self.tabs[index].focused().term.progress();
                let bell = self.tabs[index].focused().bell;
                let logging = self.tabs[index].focused().log_file.is_some();
                let badge = self.tabs[index]
                    .focused()
                    .term
                    .badge()
                    .map(|raw| display_badge(&raw))
                    .filter(|text| !text.is_empty());
                div()
                    .id(SharedString::from(format!("tab-{index}")))
                    .role(Role::Tab)
                    .aria_label(title.clone())
                    .aria_selected(is_active)
                    .flex()
                    .items_center()
                    .gap_1()
                    .px(if compact { px(6.0) } else { px(8.0) })
                    .py(if compact { px(2.0) } else { px(4.0) })
                    .rounded(px(4.0))
                    .max_w(if compact { px(180.0) } else { px(240.0) })
                    .overflow_hidden()
                    .bg(rgb(if is_active { active_bg } else { inactive_bg }))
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
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            this.close_tab(index, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            this.menu = None;
                            this.tab_menu = Some((
                                index,
                                0,
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                            ));
                            cx.notify();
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
                            .child(SharedString::from(title.clone())),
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
                    .when(bell, |tab| {
                        tab.child(
                            div()
                                .flex_none()
                                .px_1()
                                .rounded(px(3.0))
                                .bg(rgb(0x004a_3a10))
                                .text_color(rgb(0x00fbbf24))
                                .child("●"),
                        )
                    })
                    .when(logging, |tab| {
                        tab.child(
                            div()
                                .flex_none()
                                .px_1()
                                .rounded(px(3.0))
                                .bg(rgb(0x004a_1f24))
                                .text_color(rgb(0x00ff_b4b4))
                                .child("REC"),
                        )
                    })
                    .when_some(badge, |tab, badge| {
                        tab.child(
                            div()
                                .flex_none()
                                .px_1()
                                .rounded(px(3.0))
                                .bg(rgb(0x002a_3f52))
                                .text_color(rgb(0x0084_c9f0))
                                .child(SharedString::from(badge)),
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
                            .role(Role::Button)
                            .aria_label(format!("Close tab {title}"))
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

        div()
            .id("tab-strip")
            .role(Role::TabList)
            .aria_label("Tabs")
            .flex()
            .items_center()
            .gap_1()
            .children(tabs)
            .child(
                div()
                    .id("window-new-tab")
                    .role(Role::Button)
                    .aria_label("New tab")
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
            .when(self.broadcast, |strip| {
                strip.child(
                    div()
                        .id("broadcast-indicator")
                        .role(Role::Button)
                        .aria_label("Broadcast input is on; click to disable")
                        .cursor(CursorStyle::PointingHand)
                        .px_1()
                        .rounded(px(3.0))
                        .bg(rgb(0x005c_2626))
                        .text_color(rgb(0x00ff_d0d0))
                        .child("BROADCAST")
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.toggle_broadcast(cx);
                        })),
                )
            })
            .when_some(update_chip, |strip, tag| {
                let dismiss_tag = tag.clone();
                strip.child(
                    div()
                        .id("update-chip")
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1()
                        .rounded(px(3.0))
                        .bg(rgb(0x001f_3548))
                        .text_color(rgb(0x009e_d8ff))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_this, _event: &MouseDownEvent, _window, cx| {
                                cx.stop_propagation();
                            }),
                        )
                        .child(SharedString::from(format!("Update {tag}")))
                        .child(
                            div()
                                .id("update-chip-install")
                                .role(Role::Button)
                                .aria_label(format!("Install update {tag}"))
                                .cursor(CursorStyle::PointingHand)
                                .px_1()
                                .rounded(px(2.0))
                                .bg(rgb(TAB_IDLE))
                                .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    cx.stop_propagation();
                                    this.install_update(cx);
                                }))
                                .child("Install"),
                        )
                        .child(
                            div()
                                .id("update-chip-dismiss")
                                .role(Role::Button)
                                .aria_label("Dismiss update notice")
                                .cursor(CursorStyle::PointingHand)
                                .px_1()
                                .rounded(px(2.0))
                                .hover(|s| s.bg(rgb(0x0031_3d4f)))
                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                    cx.stop_propagation();
                                    this.dismissed_update_tag = Some(dismiss_tag.clone());
                                    cx.notify();
                                }))
                                .child("×"),
                        ),
                )
            })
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
        if self.focus_subs.is_empty() {
            let weak = cx.entity().downgrade();
            let weak_in = weak.clone();
            let sub_in = window.on_focus_in(&self.focus, cx, move |_window, cx| {
                let _ = weak_in.update(cx, |app, cx| app.send_focus_report(true, cx));
            });
            let weak_out = weak;
            let sub_out = window.on_focus_out(&self.focus, cx, move |_event, _window, cx| {
                let _ = weak_out.update(cx, |app, cx| app.send_focus_report(false, cx));
            });
            self.focus_subs.push(sub_in);
            self.focus_subs.push(sub_out);
        }
        let window_bounds = window.window_bounds();
        let maximized_window = matches!(window_bounds, WindowBounds::Maximized(_));
        let bounds = window_bounds.get_bounds();
        let window_size = bounds.size;
        let geometry = session::WindowGeometry {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width: f32::from(bounds.size.width).max(320.0),
            height: f32::from(bounds.size.height).max(240.0),
            maximized: maximized_window,
        };
        if self.window_geometry != Some(geometry) {
            self.window_geometry = Some(geometry);
        }
        let band = px(RESIZE_BAND);
        let opacity = self.config.window.opacity.clamp(0.2, 1.0);
        let bg_mode = if opacity < 0.999 {
            if self.config.window.blur { 2 } else { 1 }
        } else {
            0
        };
        if self.window_bg_mode != bg_mode {
            self.window_bg_mode = bg_mode;
            window.set_background_appearance(match bg_mode {
                0 => WindowBackgroundAppearance::Opaque,
                2 => WindowBackgroundAppearance::Blurred,
                _ => WindowBackgroundAppearance::Transparent,
            });
        }
        let backdrop = if opacity < 0.999 {
            bg_hsla(self.palette.background.to_u32(), opacity)
        } else {
            bg_hsla(BG, 1.0)
        };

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
                    .bg(backdrop)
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
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        this.on_key(event, window, cx);
                    }))
                    .on_key_up(cx.listener(|this, event: &KeyUpEvent, _window, cx| {
                        this.on_key_up(event, cx);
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
                            .child(match self.config.tabs.position {
                                aspi_k_config::TabBarPosition::Top => {
                                    self.render_strip(cx).into_any_element()
                                }
                                _ => div().flex_1().into_any_element(),
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .id("window-settings")
                                            .role(Role::Button)
                                            .aria_label("Settings")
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
                                                let opening = !this.settings_open;
                                                this.settings_open = opening;
                                                if opening {
                                                    this.select_settings_page(
                                                        this.settings_page,
                                                        cx,
                                                    );
                                                } else {
                                                    cx.notify();
                                                }
                                            }))
                                            .child("⚙"),
                                    )
                                    .child(
                                        div()
                                            .id("window-close")
                                            .role(Role::Button)
                                            .aria_label("Close window")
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
                                                if this.tabs.iter().any(Tab::has_running_job) {
                                                    this.confirm = Some(ConfirmPrompt {
                                                        action: ConfirmAction::CloseWindow,
                                                        message: "Close window with running jobs?"
                                                            .to_string(),
                                                    });
                                                    cx.notify();
                                                    return;
                                                }
                                                this.request_close(window, cx);
                                                cx.notify();
                                            }))
                                            .child("×"),
                                    ),
                            ),
                    )
                    .child({
                        let maximized = self.active_tab().maximized;
                        let tree = self.active_tab().tree.root().clone();
                        if let Some(id) = maximized {
                            self.render_pane(id, cx).into_any_element()
                        } else {
                            self.render_tree(&tree, &[], cx)
                        }
                    })
                    .when(
                        self.config.tabs.position == aspi_k_config::TabBarPosition::Bottom,
                        |shell| {
                            shell.child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .px_2()
                                    .py_1()
                                    .border_t_1()
                                    .border_color(rgb(0x001c_2633))
                                    .font_family(FONT)
                                    .text_sm()
                                    .text_color(rgb(DIM))
                                    .child(self.render_strip(cx)),
                            )
                        },
                    ),
            )
            .when(self.profile_prompt.is_some(), |shell| {
                shell.child(self.render_profile_prompt())
            })
            .when(self.workspace_prompt.is_some(), |shell| {
                shell.child(self.render_workspace_prompt())
            })
            .when(self.config_io_prompt.is_some(), |shell| {
                shell.child(self.render_config_io_prompt())
            })
            .when(self.cloud_sync_login_modal.is_some(), |shell| {
                shell.child(self.render_cloud_login_modal(cx))
            })
            .when(self.cloud_review.is_some(), |shell| {
                shell.child(self.render_cloud_review(cx))
            })
            .when(self.close_review.is_some(), |shell| {
                shell.child(self.render_close_review(cx))
            })
            .when(self.rename_workspace_prompt.is_some(), |shell| {
                shell.child(self.render_rename_workspace_prompt())
            })
            .when(self.rename_tab_prompt.is_some(), |shell| {
                shell.child(self.render_rename_tab_prompt())
            })
            .when(self.commands.is_some(), |shell| {
                shell.child(self.render_commands(cx))
            })
            .when(self.settings_open, |shell| {
                shell.child(self.render_settings(window_size, cx))
            })
            .when_some(self.form.clone(), |shell, form| {
                shell.child(self.render_form(&form, cx))
            })
            .when_some(self.font_picker.clone(), |shell, picker| {
                shell.child(self.render_font_picker(&picker, cx))
            })
            .when_some(self.key_capture.clone(), |shell, action| {
                shell.child(self.render_key_capture(&action))
            })
            .when_some(self.confirm.clone(), |shell, prompt| {
                shell.child(self.render_confirm(&prompt, cx))
            })
            .when_some(self.tab_menu, |shell, (tab, selected, x, y)| {
                let rows: Vec<_> = TAB_MENU_ITEMS
                    .iter()
                    .enumerate()
                    .map(|(index, label)| {
                        div()
                            .id(SharedString::from(format!("tab-menu-{index}")))
                            .role(Role::MenuItem)
                            .aria_label(*label)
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
                                this.run_tab_menu_item(tab, index, cx);
                            }))
                            .child(SharedString::from(*label))
                    })
                    .collect();
                shell.child(
                    div()
                        .id("tab-menu")
                        .role(Role::Menu)
                        .aria_label("Tab menu")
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
                        .on_mouse_down_out(cx.listener(|this, _event, _window, cx| {
                            this.tab_menu = None;
                            cx.notify();
                        }))
                        .children(rows),
                )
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
                            .role(Role::MenuItem)
                            .aria_label(*label)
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
                        .id("pane-menu")
                        .role(Role::Menu)
                        .aria_label("Pane menu")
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
                self.search.as_ref().map(|s| {
                    (
                        s.query.clone(),
                        s.matches.len(),
                        s.current,
                        s.case_sensitive,
                        s.whole_word,
                        s.regex,
                    )
                }),
                |shell, (query, total, current, case_sensitive, whole_word, regex)| {
                    let mut mode = String::new();
                    if case_sensitive {
                        mode.push_str(" [Aa]");
                    }
                    if whole_word {
                        mode.push_str(" [W]");
                    }
                    if regex {
                        mode.push_str(" [.*]");
                    }
                    let label = if query.is_empty() {
                        format!("Find{mode}: ")
                    } else if total == 0 {
                        format!("Find{mode}: {query}  (no matches)")
                    } else {
                        format!("Find{mode}: {query}  ({}/{total})", current + 1)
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

fn print_help() {
    println!(
        "aspi-k {} — a GPU-accelerated terminal emulator in Rust + GPUI\n\
         \n\
         Usage: aspi-k [OPTIONS]\n\
         \n\
         Options:\n\
         \x20 -h, --help           Show this help\n\
         \x20 -V, --version        Print the version\n\
         \x20 --config <PATH>      Use an alternate config.toml (session/workspaces/windows live beside it)\n\
         \x20 -d, --working-directory <DIR>  Start the initial tab in DIR\n\
         \x20 -e, --command <CMD> [ARGS...]  Run CMD instead of the shell (consumes remaining args)\n\
         \x20 --profile <NAME>     Start the initial tab with profile NAME\n\
         \x20 --title <TITLE>      Set the initial tab title\n\
         \x20 --toggle             Toggle/minimize the running window via the instance IPC endpoint\n\
         \x20 --new-tab [PROFILE]  Open a new tab in the running instance (optional profile)\n\
         \x20 --new-window         Open a new window in the running instance\n\
         \x20 --send-text <TEXT>   Send text to the focused pane of the running instance\n\
         \x20 --list-tabs          Print tabs of the running instance (active + tab lines)\n\
         \x20 --focus-tab <N>      Focus tab N (1-based) in the running instance\n\
         \x20 --close-tab [N]      Close tab N (1-based, default active) in the running instance\n\
         \x20 --close-window       Close the running window\n\
         \x20 --install-desktop    Install per-user Linux .desktop entry/icons or Windows Start Menu shortcut and exit\n\
         \x20 --check-updates      Check GitHub Releases for a newer version and exit\n\
         \x20 buff <command>       Helper CLI (ssh remote setup, transfer); see `aspi-k buff --help`\n\
         \n\
         Config: $XDG_CONFIG_HOME/aspi-k/config.toml (Unix) / %APPDATA%\\aspi-k\\config.toml (Windows)\n\
         Diagnostics: ASPI_STATS=1, ASPI_FONTS=1, ASPI_DUMP=1, ASPI_RESIZE_TEST=1",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    // If this is a non-writable system binary (e.g. .deb under /usr/bin) and a
    // newer user-local update is installed, hand over to that binary before
    // parsing flags or touching the window system.
    maybe_reexec_user_local();
    // Handle CLI flags before touching the GPU/window system.
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let invoked_as_buff = std::env::var_os("ASPI_K_INVOKED_AS_BUFF").is_some()
        || std::env::args().next().is_some_and(|arg0| {
            std::path::Path::new(&arg0)
                .file_name()
                .and_then(|name| name.to_str())
                == Some("buff")
        });
    if invoked_as_buff || raw.first().map(String::as_str) == Some("buff") {
        let rest: Vec<String> = if invoked_as_buff {
            raw
        } else {
            raw.into_iter().skip(1).collect()
        };
        std::process::exit(buff::run(&rest));
    }
    let mut args = raw.into_iter().peekable();
    let mut ipc_command: Option<String> = None;
    let mut print_ipc_response = false;
    let mut install_desktop = false;
    let mut check_updates_cli = false;
    let mut launch = LaunchOptions::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-d" | "--working-directory" => {
                let Some(path) = args.next() else {
                    eprintln!("aspi-k: {arg} requires a path");
                    std::process::exit(2);
                };
                launch.cwd = Some(std::path::PathBuf::from(expand_tilde(&path)));
            }
            "--profile" => {
                let Some(profile) = args.next() else {
                    eprintln!("aspi-k: --profile requires a name");
                    std::process::exit(2);
                };
                launch.profile = Some(profile);
            }
            "--title" => {
                let Some(title) = args.next() else {
                    eprintln!("aspi-k: --title requires a value");
                    std::process::exit(2);
                };
                launch.title = Some(title);
            }
            "-e" | "--command" => {
                let command: Vec<String> = args.by_ref().collect();
                if command.is_empty() {
                    eprintln!("aspi-k: {arg} requires a command");
                    std::process::exit(2);
                }
                launch.command = Some(command);
                break;
            }
            "-h" | "--help" => {
                print_help();
                return;
            }
            "-V" | "--version" => {
                println!("aspi-k {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--install-desktop" => install_desktop = true,
            "--check-updates" => check_updates_cli = true,
            "--toggle" => ipc_command = Some("toggle".to_string()),
            "--new-window" => ipc_command = Some("new-window".to_string()),
            "--new-tab" => {
                let profile = args.peek().filter(|next| !next.starts_with('-')).cloned();
                if profile.is_some() {
                    args.next();
                }
                ipc_command = Some(match profile {
                    Some(profile) => format!("new-tab\t{profile}"),
                    None => "new-tab".to_string(),
                });
            }
            "--send-text" => {
                let Some(text) = args.next() else {
                    eprintln!("aspi-k: --send-text requires a value");
                    std::process::exit(2);
                };
                ipc_command = Some(format!("send-text\t{}", ipc_b64_encode(text.as_bytes())));
            }
            "--list-tabs" => {
                ipc_command = Some("list-tabs".to_string());
                print_ipc_response = true;
            }
            "--focus-tab" => {
                let Some(index) = args.next() else {
                    eprintln!("aspi-k: --focus-tab requires an index");
                    std::process::exit(2);
                };
                ipc_command = Some(format!("focus-tab\t{index}"));
            }
            "--close-tab" => {
                let index = args
                    .peek()
                    .filter(|next| next.parse::<usize>().is_ok())
                    .cloned();
                if index.is_some() {
                    args.next();
                }
                ipc_command = Some(match index {
                    Some(index) => format!("close-tab\t{index}"),
                    None => "close-tab".to_string(),
                });
            }
            "--close-window" => ipc_command = Some("close-window".to_string()),
            "--config" => {
                let Some(path) = args.next() else {
                    eprintln!("aspi-k: --config requires a path");
                    std::process::exit(2);
                };
                aspi_k_config::set_config_path_override(std::path::PathBuf::from(expand_tilde(
                    &path,
                )));
            }
            other if other.starts_with("--config=") => {
                let path = &other["--config=".len()..];
                if path.is_empty() {
                    eprintln!("aspi-k: --config requires a path");
                    std::process::exit(2);
                }
                aspi_k_config::set_config_path_override(std::path::PathBuf::from(expand_tilde(
                    path,
                )));
            }
            other => {
                eprintln!("aspi-k: unknown argument {other:?}\n");
                print_help();
                std::process::exit(2);
            }
        }
    }
    if launch.is_active() && ipc_command.is_some() {
        eprintln!(
            "aspi-k: launch flags (-d/-e/--profile/--title) cannot be combined with instance commands"
        );
        std::process::exit(2);
    }
    if launch.is_active() {
        let _ = LAUNCH_OPTIONS.set(launch);
    }
    if check_updates_cli {
        let Some(asset_name) = update_asset_name() else {
            eprintln!("aspi-k: auto-update is not supported on this platform");
            std::process::exit(1);
        };
        let url = "https://api.github.com/repos/aspi-k/aspi-k/releases/latest";
        let result = run_capture("curl", &["-fsSL", "--max-time", "15", url])
            .and_then(|body| parse_release_for_asset(&String::from_utf8_lossy(&body), &asset_name));
        match result {
            Ok(info) => {
                let current = env!("CARGO_PKG_VERSION");
                if version_is_newer(&info.tag, current) {
                    println!("update available: {} (current v{current})", info.tag);
                } else {
                    println!("aspi-k {current} is up to date");
                }
            }
            Err(err) => {
                eprintln!("aspi-k: update check failed: {err}");
                std::process::exit(1);
            }
        }
        return;
    }
    if install_desktop {
        match install_desktop_integration() {
            Ok(message) => println!("{message}"),
            Err(err) => {
                eprintln!("aspi-k: {err}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(command) = ipc_command {
        match send_instance_command(&command) {
            Ok(response) => {
                let trimmed = response.trim();
                if let Some(error) = trimmed.strip_prefix("error\t") {
                    eprintln!("aspi-k: {error}");
                    std::process::exit(1);
                }
                if print_ipc_response {
                    print!("{response}");
                }
            }
            Err(err) => {
                eprintln!("aspi-k: {err}");
                std::process::exit(1);
            }
        }
        return;
    }
    start_instance_listener();
    let _hotkey_manager = start_global_hotkey();
    start_tray();
    application().run(|cx: &mut App| {
        cx.set_app_identity("com.aspi-k.terminal", "aspi-k");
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

        // Persist every window's session when the app actually quits.
        cx.on_app_quit(|cx| {
            let handles: Vec<_> = cx
                .windows()
                .into_iter()
                .filter_map(|handle| handle.downcast::<TerminalApp>())
                .collect();
            let mut keep = std::collections::BTreeSet::new();
            let mut persist_scrollback = false;
            let mut separate_history = false;
            for handle in handles {
                let ids = handle
                    .update(cx, |view, _window, _cx| {
                        view.save_session();
                        view.save_scrollbacks();
                        persist_scrollback |= view.config.persist_scrollback;
                        separate_history |= view.config.separate_pane_history;
                        view.shutdown_all_panes();
                        view.pane_ids()
                    })
                    .unwrap_or_default();
                keep.extend(ids);
            }
            // Named workspaces keep their own pane state; preserve their files
            // even when those workspaces are not currently open.
            let saved_workspaces = session::load_workspace_store();
            keep.extend(session::referenced_pane_ids(&saved_workspaces));
            if persist_scrollback {
                session::cleanup_scrollbacks_in(&session::scrollback_dir(), &keep);
            }
            if separate_history {
                session::cleanup_history_in(&session::history_dir(), &keep);
                cloud_sync::cleanup_fish_history(&keep);
            }
            async {}
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(900.0), px(560.0)), cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Opaque,
                // GNOME ignores xdg-decoration; the Server default gives no chrome.
                window_decorations: Some(WindowDecorations::Client),
                app_id: Some("aspi-k".to_string()),
                icon: app_icon(),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| TerminalApp::new(window, cx)),
        );

        // Reopen saved secondary windows alongside the primary one.
        for (path, tabs, geometry) in session::load_window_sessions() {
            let bounds = saved_window_bounds(geometry.as_ref()).unwrap_or_else(|| {
                WindowBounds::Windowed(Bounds::centered(None, size(px(900.0), px(560.0)), cx))
            });
            let opening = cx.open_window(
                WindowOptions {
                    window_bounds: Some(bounds),
                    window_background: WindowBackgroundAppearance::Opaque,
                    window_decorations: Some(WindowDecorations::Client),
                    app_id: Some("aspi-k".to_string()),
                    icon: app_icon(),
                    ..Default::default()
                },
                move |window, cx| {
                    let path = path.clone();
                    let tabs = tabs.clone();
                    cx.new(|cx| TerminalApp::restored_window(window, cx, path, tabs))
                },
            );
            cx.spawn(async move |_cx| {
                if let Err(err) = opening.await {
                    eprintln!("aspi-k: could not restore window: {err:#}");
                }
            })
            .detach();
        }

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
        self.write_text_input(text);
        self.last_input = Instant::now();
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

    #[cfg(target_os = "linux")]
    #[test]
    fn global_hotkey_chords_translate_to_xdg_trigger_syntax() {
        assert_eq!(
            chord_to_xdg_trigger("ctrl+Backquote").as_deref(),
            Some("CTRL+grave")
        );
        assert_eq!(
            chord_to_xdg_trigger("Super+Space").as_deref(),
            Some("LOGO+space")
        );
        assert_eq!(
            chord_to_xdg_trigger("ctrl+shift+alt+F5").as_deref(),
            Some("CTRL+ALT+SHIFT+F5")
        );
        assert_eq!(chord_to_xdg_trigger("ctrl+a").as_deref(), Some("CTRL+a"));
        assert_eq!(
            chord_to_xdg_trigger("Ctrl+PageDown").as_deref(),
            Some("CTRL+Next")
        );
        assert_eq!(
            chord_to_xdg_trigger("Meta+Numpad5").as_deref(),
            Some("LOGO+KP_5")
        );
        assert_eq!(
            chord_to_xdg_trigger("ctrl+ctrl+Backquote").as_deref(),
            Some("CTRL+grave")
        );
        assert_eq!(chord_to_xdg_trigger("ctrl+a+b"), None);
        assert_eq!(chord_to_xdg_trigger("ctrl+UnknownKey"), None);
        assert_eq!(chord_to_xdg_trigger("Backquote"), Some("grave".to_string()));
    }

    #[test]
    fn wake_signal_notifies_waiters_and_drops_pending_ones() {
        let signal = WakeSignal::new();
        let waker = std::task::Waker::noop();
        let cx = &mut std::task::Context::from_waker(waker);
        {
            let mut fut = std::pin::pin!(signal.wait());
            assert_eq!(fut.as_mut().poll(cx), std::task::Poll::Pending);
            signal.notify();
            assert_eq!(fut.as_mut().poll(cx), std::task::Poll::Ready(()));
        }
        {
            let mut fut = std::pin::pin!(signal.wait());
            assert_eq!(fut.as_mut().poll(cx), std::task::Poll::Pending);
        }
        // Dropping the pending waiter removes it from the shared list.
        assert!(signal.state.lock().unwrap().wakers.is_empty());
    }

    #[test]
    fn symbol_map_form_parser_accepts_ranges_and_rejects_bad_entries() {
        let parsed =
            parse_symbol_map_form("U+E0A0-U+E0A3=Symbols Nerd Font; U+2500-U+257F,U+E0B0=Mono")
                .unwrap();
        assert_eq!(
            parsed.get("U+E0A0-U+E0A3").map(String::as_str),
            Some("Symbols Nerd Font")
        );
        assert_eq!(
            parsed.get("U+2500-U+257F,U+E0B0").map(String::as_str),
            Some("Mono")
        );
        assert!(parse_symbol_map_form("U+E0A0").is_err());
        assert!(parse_symbol_map_form("U+ZZZZ=Font").is_err());
        assert!(parse_symbol_map_form("U+E0A0=").is_err());
    }

    #[test]
    fn appearance_is_dark_classifies_gpui_appearances() {
        assert!(appearance_is_dark(WindowAppearance::Dark));
        assert!(appearance_is_dark(WindowAppearance::VibrantDark));
        assert!(!appearance_is_dark(WindowAppearance::Light));
        assert!(!appearance_is_dark(WindowAppearance::VibrantLight));
    }

    #[test]
    fn poll_interval_uses_fast_cadence_only_briefly_after_activity() {
        assert_eq!(poll_interval(Duration::ZERO), POLL_ACTIVE_INTERVAL);
        assert_eq!(
            poll_interval(POLL_BACKOFF_AFTER - Duration::from_millis(1)),
            POLL_ACTIVE_INTERVAL
        );
        assert_eq!(poll_interval(POLL_BACKOFF_AFTER), POLL_IDLE_INTERVAL);
        assert_eq!(
            poll_interval(POLL_BACKOFF_AFTER + Duration::from_secs(30)),
            POLL_IDLE_INTERVAL
        );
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

    fn ks_with_char(
        control: bool,
        alt: bool,
        shift: bool,
        key: &str,
        ch: Option<&str>,
    ) -> gpui::Keystroke {
        gpui::Keystroke {
            modifiers: gpui::Modifiers {
                control,
                alt,
                shift,
                platform: false,
                function: false,
            },
            key: key.to_string(),
            key_char: ch.map(str::to_string),
        }
    }

    fn kitty(spec: &'static str, flags: u8, event: u8) -> Option<Vec<u8>> {
        let ks = gpui::Keystroke::parse(spec).expect("valid keystroke");
        TerminalApp::encode_key_with_mode(&ks, flags, event)
    }

    #[test]
    fn application_cursor_mode_sends_ss3_sequences() {
        let up = gpui::Keystroke::parse("up").unwrap();
        let home = gpui::Keystroke::parse("home").unwrap();
        assert_eq!(
            TerminalApp::encode_key_with_options(&up, 0, 1, true).as_deref(),
            Some(b"\x1bOA".as_slice())
        );
        assert_eq!(
            TerminalApp::encode_key_with_options(&up, 0, 1, false).as_deref(),
            Some(b"\x1b[A".as_slice())
        );
        assert_eq!(
            TerminalApp::encode_key_with_options(&home, 0, 1, true).as_deref(),
            Some(b"\x1bOH".as_slice())
        );
    }

    #[test]
    fn kitty_disambiguates_special_and_modified_keys() {
        // Flag 1: special keys become CSI u, plain text stays legacy.
        assert_eq!(
            kitty("enter", 1, 1).as_deref(),
            Some(b"\x1b[13u".as_slice())
        );
        assert_eq!(kitty("a", 1, 1).as_deref(), Some(b"a".as_slice()));
        assert_eq!(
            kitty("alt-b", 1, 1).as_deref(),
            Some(b"\x1b[98;3u".as_slice())
        );
        assert_eq!(
            kitty("ctrl-c", 1, 1).as_deref(),
            Some(b"\x1b[99;5u".as_slice())
        );
    }

    #[test]
    fn kitty_reports_event_types_and_all_keys() {
        assert_eq!(kitty("a", 8, 1).as_deref(), Some(b"\x1b[97u".as_slice()));
        let ks = ks_with_char(false, false, false, "a", Some("a"));
        assert_eq!(
            TerminalApp::encode_key_with_mode(&ks, 3, 1).as_deref(),
            Some(b"\x1b[97;1:1u".as_slice())
        );
        assert_eq!(
            TerminalApp::encode_key_with_mode(&ks, 3, 3).as_deref(),
            Some(b"\x1b[97;1:3u".as_slice())
        );
    }

    #[test]
    fn kitty_reports_alternate_keys_and_associated_text() {
        let ks = ks_with_char(false, false, true, "a", Some("A"));
        assert_eq!(
            TerminalApp::encode_key_with_mode(&ks, 8 | 4, 1).as_deref(),
            Some(b"\x1b[97:65;2u".as_slice())
        );
        let ks = ks_with_char(false, false, false, "a", Some("a"));
        assert_eq!(
            TerminalApp::encode_key_with_mode(&ks, 8 | 16, 1).as_deref(),
            Some(b"\x1b[97;1;97u".as_slice())
        );
    }

    #[test]
    fn forward_specs_and_tunnel_args_are_built_for_ssh_profiles() {
        assert_eq!(
            parse_forward_specs("L 8080:localhost:80, R:9000:localhost:22, D 1080").unwrap(),
            vec!["L 8080:localhost:80", "R 9000:localhost:22", "D 1080"]
        );
        assert!(parse_forward_specs("8080:localhost:80").is_err());
        assert!(parse_forward_specs("L").is_err());
        assert!(parse_forward_specs("X 1:2").is_err());

        let profile = aspi_k_config::Profile {
            ssh: Some("user@host:2222".to_string()),
            args: vec!["-o".to_string(), "ServerAliveInterval=30".to_string()],
            forwards: vec!["L 8080:localhost:80".to_string(), "D 1080".to_string()],
            ..Default::default()
        };
        assert_eq!(
            ssh_tunnel_args(&profile).unwrap(),
            vec![
                "-o",
                "ServerAliveInterval=30",
                "-N",
                "-p",
                "2222",
                "-L",
                "8080:localhost:80",
                "-D",
                "1080",
                "user@host"
            ]
        );
        let no_forwards = aspi_k_config::Profile {
            ssh: Some("host".to_string()),
            ..Default::default()
        };
        assert!(ssh_tunnel_args(&no_forwards).is_none());
    }

    #[test]
    fn release_asset_and_checksum_helpers_work() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "assets": [
                {"name": "aspi-k-x86_64-unknown-linux-gnu.tar.xz",
                 "browser_download_url": "https://example.com/aspi-k.tar.xz",
                 "digest": "sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}
            ]
        }"#;
        let info = parse_release_for_asset(json, "aspi-k-x86_64-unknown-linux-gnu.tar.xz")
            .expect("release");
        assert_eq!(info.tag, "v0.2.0");
        assert_eq!(info.asset_url, "https://example.com/aspi-k.tar.xz");
        assert_eq!(info.checksum.unwrap(), "a".repeat(64));
        assert!(parse_release_for_asset(json, "missing.tar.xz").is_err());

        assert_eq!(
            parse_checksum_text(
                "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD  aspi-k.tar.xz"
            )
            .unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(parse_checksum_text("not-a-checksum file").is_none());

        let dir = std::env::temp_dir().join(format!("aspi-k-sha-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("abc.txt");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(
            sha256_file(&file).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let nested = dir.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("aspi-k"), b"bin").unwrap();
        assert!(find_file_named(&dir, "aspi-k").is_some());
        assert!(find_file_named(&dir, "missing").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ssh_test_args_include_jump_port_and_batch_options() {
        let profile = aspi_k_config::Profile {
            ssh: Some("user@host:2222".to_string()),
            jump: Some("bastion".to_string()),
            args: vec![
                "-o".to_string(),
                "StrictHostKeyChecking=accept-new".to_string(),
            ],
            ..Default::default()
        };
        assert_eq!(
            ssh_test_args(&profile).unwrap(),
            vec![
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-J",
                "bastion",
                "-p",
                "2222",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=5",
                "user@host",
                "true"
            ]
        );
        assert!(ssh_test_args(&aspi_k_config::Profile::default()).is_none());
    }

    #[test]
    fn shell_quote_and_remote_paths_are_safe() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(remote_path_expr("~/my file.txt"), "~/'my file.txt'");
        assert_eq!(remote_path_expr("~"), "\"$HOME\"");
        assert_eq!(remote_path_expr("/tmp/a b"), "'/tmp/a b'");
        assert_eq!(
            ssh_base_args(&aspi_k_config::Profile {
                ssh: Some("u@h:2222".to_string()),
                args: vec!["-o".to_string(), "BatchMode=yes".to_string()],
                ..Default::default()
            })
            .unwrap(),
            vec!["-o", "BatchMode=yes", "-p", "2222", "u@h"]
        );
    }

    #[test]
    fn version_comparison_handles_newer_equal_older_and_prerelease() {
        assert!(version_is_newer("v0.2.0", "0.1.0"));
        assert!(version_is_newer("0.10.0", "0.9.9"));
        assert!(!version_is_newer("v0.1.0", "0.2.0"));
        assert!(!version_is_newer("0.2.0", "0.2.0"));
        assert!(version_is_newer("v0.2.0", "0.2.0-rc.1"));
        assert!(!version_is_newer("v0.2.0-rc.1", "0.2.0"));
        assert!(!version_is_newer("0.2.0", "0.2.0+build"));
    }

    #[test]
    fn update_check_throttle_handles_missing_fresh_stale_and_future_stamps() {
        let day = UPDATE_CHECK_INTERVAL_SECS;
        assert!(update_check_is_due(1_000, None, day));
        assert!(!update_check_is_due(1_000, Some(1_000), day));
        assert!(!update_check_is_due(day - 1, Some(0), day));
        assert!(update_check_is_due(day, Some(0), day));
        assert!(update_check_is_due(day + 50, Some(50), day));
        // Clock skew/corrupt future stamp must not block checks forever.
        assert!(update_check_is_due(1_000, Some(9_999), day));

        let dir = std::env::temp_dir().join(format!(
            "aspi-k-update-stamp-{}-{}",
            std::process::id(),
            unix_now_secs()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("update-check");
        assert_eq!(read_update_check_stamp(&path), None);
        mark_update_checked(&path);
        let stamp = read_update_check_stamp(&path).expect("stamp written");
        assert!(stamp > 0);
        assert!(!update_check_is_due(stamp + 1, Some(stamp), day));
        std::fs::write(&path, "not-a-number\n").unwrap();
        assert_eq!(read_update_check_stamp(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn latest_release_tag_parses_github_payload() {
        assert_eq!(
            latest_release_tag(r#"{"tag_name":"v0.2.0","name":"x"}"#).unwrap(),
            "v0.2.0"
        );
        assert!(latest_release_tag(r#"{"name":"x"}"#).is_err());
        assert!(latest_release_tag("not json").is_err());
    }

    #[test]
    fn desktop_entry_replaces_exec_and_quotes_paths_with_spaces() {
        let content = desktop_entry_content("/usr/bin/aspi-k");
        assert!(content.contains("Exec=/usr/bin/aspi-k\n"));
        assert!(content.contains("Icon=aspi-k"));
        let spaced = desktop_entry_content("/home/a b/aspi-k");
        assert!(spaced.contains("Exec=\"/home/a b/aspi-k\"\n"));
    }

    #[test]
    fn osc22_pointer_shapes_map_to_gpui_cursors() {
        use gpui::CursorStyle;
        assert_eq!(pointer_cursor_for_shape(None), CursorStyle::IBeam);
        assert_eq!(
            pointer_cursor_for_shape(Some("pointer")),
            CursorStyle::PointingHand
        );
        assert_eq!(
            pointer_cursor_for_shape(Some("crosshair")),
            CursorStyle::Crosshair
        );
        assert_eq!(
            pointer_cursor_for_shape(Some("not-allowed")),
            CursorStyle::OperationNotAllowed
        );
        assert_eq!(
            pointer_cursor_for_shape(Some("ew-resize")),
            CursorStyle::ResizeLeftRight
        );
        assert_eq!(
            pointer_cursor_for_shape(Some("default")),
            CursorStyle::Arrow
        );
    }

    #[test]
    fn taskbar_progress_maps_osc94_states() {
        assert_eq!(taskbar_progress(None), None);
        assert_eq!(
            taskbar_progress(Some(&Progress {
                state: 0,
                value: Some(50)
            })),
            None
        );
        assert_eq!(
            taskbar_progress(Some(&Progress {
                state: 1,
                value: Some(40)
            })),
            Some(0.4)
        );
        assert_eq!(
            taskbar_progress(Some(&Progress {
                state: 2,
                value: Some(150)
            })),
            Some(1.0)
        );
        assert_eq!(
            taskbar_progress(Some(&Progress {
                state: 3,
                value: None
            })),
            Some(0.0)
        );
    }

    #[test]
    fn kitty_keypad_and_media_functional_keys_are_encoded() {
        assert_eq!(
            kitty("kp_0", 1, 1).as_deref(),
            Some(b"\x1b[57399u".as_slice())
        );
        assert_eq!(
            kitty("numpad5", 1, 1).as_deref(),
            Some(b"\x1b[57404u".as_slice())
        );
        assert_eq!(
            kitty("kp_decimal", 1, 1).as_deref(),
            Some(b"\x1b[57409u".as_slice())
        );
        assert_eq!(
            kitty("kp_enter", 1, 1).as_deref(),
            Some(b"\x1b[57414u".as_slice())
        );
        assert_eq!(
            kitty("kp_add", 1, 1).as_deref(),
            Some(b"\x1b[57413u".as_slice())
        );
        assert_eq!(
            kitty("KP_BEGIN", 1, 1).as_deref(),
            Some(b"\x1b[57427u".as_slice())
        );
        assert_eq!(
            kitty("xf86audioplay", 1, 1).as_deref(),
            Some(b"\x1b[57428u".as_slice())
        );
        let mute = ks_with_char(false, false, false, "media_mute_volume", None);
        assert_eq!(
            TerminalApp::encode_key_with_mode(&mute, 1, 1).as_deref(),
            Some(b"\x1b[57440u".as_slice())
        );
        // Legacy keypad names fall back to their text/control meaning.
        assert_eq!(kitty("kp_4", 0, 1).as_deref(), Some(b"4".as_slice()));
        assert_eq!(
            kitty("numpad_enter", 0, 1).as_deref(),
            Some(b"\r".as_slice())
        );
        assert_eq!(kitty("kp_subtract", 0, 1).as_deref(), Some(b"-".as_slice()));
    }

    #[test]
    fn dead_keys_and_compose_results_encode_without_loss() {
        let dead = ks_with_char(false, false, false, "dead_acute", None);
        assert_eq!(
            TerminalApp::encode_key_with_options(&dead, 0, 1, false),
            None
        );
        assert_eq!(
            TerminalApp::encode_key_with_options(&dead, 1, 1, false),
            None
        );
        assert_eq!(
            TerminalApp::encode_key_with_options(&dead, 8, 1, false),
            None
        );

        let composed = ks_with_char(false, false, false, "eacute", Some("é"));
        assert_eq!(
            TerminalApp::encode_key_with_options(&composed, 0, 1, false),
            Some("é".as_bytes().to_vec())
        );
        assert_eq!(
            TerminalApp::encode_key_with_options(&composed, 1, 1, false),
            Some("é".as_bytes().to_vec())
        );
        assert_eq!(
            TerminalApp::encode_key_with_options(&composed, 8, 1, false).as_deref(),
            Some(b"\x1b[233u".as_slice())
        );

        // Multi-codepoint compose (base + combining mark) must keep both chars.
        let combined = ks_with_char(false, false, false, "e", Some("e\u{301}"));
        assert_eq!(
            TerminalApp::encode_key_with_options(&combined, 0, 1, false).as_deref(),
            Some("e\u{301}".as_bytes())
        );
        assert_eq!(
            TerminalApp::encode_key_with_options(&combined, 8, 1, false).as_deref(),
            Some("e\u{301}".as_bytes())
        );
    }

    #[test]
    fn kitty_functional_keys_cover_locks_menu_and_f_keys() {
        assert_eq!(
            kitty("capslock", 1, 1).as_deref(),
            Some(b"\x1b[57358u".as_slice())
        );
        assert_eq!(
            kitty("menu", 1, 1).as_deref(),
            Some(b"\x1b[57363u".as_slice())
        );
        assert_eq!(
            kitty("f1", 1, 1).as_deref(),
            Some(b"\x1b[57364u".as_slice())
        );
        assert_eq!(
            kitty("f35", 1, 1).as_deref(),
            Some(b"\x1b[57398u".as_slice())
        );
    }

    #[test]
    fn output_triggers_strip_ansi_expand_captures_and_rate_limit() {
        let triggers = vec![Trigger {
            pattern: "error: (\\w+)".to_string(),
            action: TriggerAction::Bell,
            title: "Build".to_string(),
            body: "$0 / $1 / $$".to_string(),
            enabled: true,
        }];
        let compiled = compile_triggers(&triggers);
        assert_eq!(compiled.len(), 1);
        let mut stream = TriggerStream::default();
        let start = Instant::now();
        let mut events = Vec::new();
        stream.feed_at(
            b"\x1b[31merror\x1b[0m: disk\n",
            &compiled,
            start,
            &mut events,
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action, TriggerAction::Bell);
        assert_eq!(events[0].title, "Build");
        assert_eq!(events[0].body, "error: disk / disk / $");

        // Same trigger inside the 2s cooldown does not fire again.
        stream.feed_at(
            b"error: again\n",
            &compiled,
            start + Duration::from_secs(1),
            &mut events,
        );
        assert_eq!(events.len(), 1);
        stream.feed_at(
            b"error: later\n",
            &compiled,
            start + Duration::from_secs(3),
            &mut events,
        );
        assert_eq!(events.len(), 2);

        // Chunk-split CSI and OSC payloads are stripped; disabled triggers skipped.
        let ready = vec![Trigger {
            pattern: "ready".to_string(),
            action: TriggerAction::Attention,
            title: String::new(),
            body: String::new(),
            enabled: true,
        }];
        let compiled = compile_triggers(&ready);
        let mut stream = TriggerStream::default();
        let mut events = Vec::new();
        stream.feed_at(b"\x1b[31", &compiled, start, &mut events);
        stream.feed_at(b"mready\x1b]0;ignored\x07\n", &compiled, start, &mut events);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].body, "ready");
        assert!(
            compile_triggers(&[Trigger {
                pattern: "x".into(),
                enabled: false,
                ..Trigger::default()
            }])
            .is_empty()
        );
    }

    #[test]
    fn startup_commands_form_round_trips_escaped_newlines() {
        let commands = vec!["echo one".to_string(), "ls -la".to_string()];
        let formatted = format_startup_commands_form(&commands);
        assert_eq!(formatted, "echo one\\nls -la");
        assert_eq!(parse_startup_commands_form(&formatted), commands);
        assert_eq!(
            parse_startup_commands_form(" echo a \\n \\n ls\nwhoami "),
            vec!["echo a", "ls", "whoami"]
        );
    }

    #[test]
    fn trigger_form_parser_validates_fields() {
        let parsed =
            parse_triggers_form("ERROR|bell|true|Build|$0; warn|attention|false||$0").unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].action, TriggerAction::Bell);
        assert_eq!(parsed[0].title, "Build");
        assert_eq!(parsed[0].body, "$0");
        assert_eq!(parsed[1].action, TriggerAction::Attention);
        assert!(!parsed[1].enabled);
        assert_eq!(parsed[1].title, "Trigger");

        assert!(parse_triggers_form("[|notify").is_err());
        assert!(parse_triggers_form("x|explode").is_err());
        assert!(parse_triggers_form("x|notify|maybe").is_err());
        assert!(parse_triggers_form("|notify").is_err());
    }

    #[test]
    fn tcp_profile_preview_validation_and_stream_io() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let profile = aspi_k_config::Profile {
            tcp: Some("localhost:6379".into()),
            ..Default::default()
        };
        assert_eq!(profile_command_preview(&profile), "tcp localhost:6379");
        assert!(profile.is_tcp());

        let mut fields: Vec<FormField> = (0..14)
            .map(|_| FormField {
                label: "f",
                value: String::new(),
            })
            .collect();
        fields[0].value = "raw".into();
        fields[2].value = "user@host".into();
        fields[13].value = "localhost:6379".into();
        let form = ConfigForm {
            kind: FormKind::Profile { original: None },
            title: "Profile".into(),
            fields,
            active: 0,
            error: None,
        };
        assert!(
            form_warning(&form, &Config::default())
                .unwrap()
                .contains("only one")
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(b"ready!").unwrap();
            let mut buf = [0_u8; 4];
            stream.read_exact(&mut buf).unwrap();
            let mut reply = buf.to_vec();
            reply.extend_from_slice(b"ok");
            stream.write_all(&reply).unwrap();
        });
        let mut stream = connect_tcp(&addr.to_string()).unwrap();
        let reader = stream.try_clone().unwrap();
        let rx = spawn_tcp_reader(reader);
        stream.write_all(b"ping").unwrap();
        let mut received = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while received.len() < 6 && Instant::now() < deadline {
            if let Ok(chunk) = rx.try_recv() {
                received.extend_from_slice(&chunk);
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(received.starts_with(b"ready!"), "{received:?}");
        server.join().unwrap();
        assert!(connect_tcp("not-a-valid-target").is_err());
    }

    #[test]
    fn badge_display_sanitizes_and_truncates() {
        assert_eq!(display_badge("  dev\n  box "), "dev box");
        assert_eq!(
            display_badge("abcdefghijklmnopqrstuv"),
            "abcdefghijklmnopq…"
        );
        assert_eq!(display_badge("   "), "");
    }

    #[test]
    fn smart_selection_finds_urls_paths_words_and_lines() {
        let chars: Vec<char> = "see https://example.com/a?x=1, ok".chars().collect();
        // Click inside the URL near "example".
        assert_eq!(smart_selection_span(&chars, 10), (4, 28));
        // Clicking the trailing comma/whitespace selects one cell.
        assert_eq!(smart_selection_span(&chars, 29), (29, 29));
        assert_eq!(smart_selection_span(&chars, 3), (3, 3));

        let path: Vec<char> = "open /tmp/foo/bar.txt now".chars().collect();
        assert_eq!(smart_selection_span(&path, 7), (5, 20));

        let email: Vec<char> = "mail dev@example.com today".chars().collect();
        assert_eq!(smart_selection_span(&email, 8), (5, 19));

        let word: Vec<char> = "foo_bar-baz qux".chars().collect();
        assert_eq!(smart_selection_span(&word, 5), (0, 10));

        let line: Vec<char> = "  hello world   ".chars().collect();
        assert_eq!(line_selection_span(&line), (0, 12));
        assert_eq!(line_selection_span(&[' '; 8]), (0, 0));
    }

    #[test]
    fn hint_labels_and_row_scanning_work() {
        assert_eq!(hint_label(0), "a");
        assert_eq!(hint_label(25), "z");
        assert_eq!(hint_label(26), "aa");
        assert_eq!(hint_label(27), "ab");
        let row = "see https://example.com/a, and www.example.org/x.";
        let found = scan_row_hints(row);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].2, "https://example.com/a");
        assert_eq!(found[1].2, "https://www.example.org/x");
        assert!(scan_row_hints("no links here").is_empty());
    }

    #[test]
    fn ipc_base64_round_trips_binary_text() {
        for text in ["", "hello", "ls -la\n", "héllo 🌊", "a\0b"] {
            let encoded = ipc_b64_encode(text.as_bytes());
            assert_eq!(ipc_b64_decode(&encoded).unwrap(), text.as_bytes());
        }
        assert!(ipc_b64_decode("not base64!").is_none());
    }

    #[test]
    fn transfer_local_paths_support_spaces_dirs_and_quoted_lists() {
        let dir = std::env::temp_dir().join(format!("aspi-k-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let with_space = dir.join("my file.txt");
        std::fs::write(&with_space, b"x").unwrap();
        let direct = resolve_transfer_local_paths(&with_space.to_string_lossy()).unwrap();
        assert_eq!(direct, vec![with_space.clone()]);
        let other = dir.join("b.txt");
        std::fs::write(&other, b"y").unwrap();
        let raw = format!(
            "'{}' '{}'",
            with_space.to_string_lossy(),
            other.to_string_lossy()
        );
        let parsed = resolve_transfer_local_paths(&raw).unwrap();
        assert_eq!(parsed, vec![with_space, other]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_integration_injection_wraps_bash_zsh_and_fish() {
        let dir = std::env::temp_dir().join(format!("aspi-k-inject-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let env = std::collections::BTreeMap::new();

        let mut bash_args = vec!["-i".to_string()];
        assert!(inject_shell_integration(&dir, "/bin/bash", &mut bash_args, &env).is_some());
        assert_eq!(bash_args[0], "--rcfile");
        assert!(bash_args[1].contains("bash-init.sh"));
        assert!(dir.join("aspi-k.bash").is_file());

        let mut fish_args = Vec::new();
        assert!(inject_shell_integration(&dir, "/usr/bin/fish", &mut fish_args, &env).is_some());
        assert_eq!(fish_args[0], "-C");
        assert!(fish_args[1].starts_with("source "));
        assert!(dir.join("aspi-k.fish").is_file());

        let mut zsh_args = Vec::new();
        let mut zsh_env = std::collections::BTreeMap::new();
        zsh_env.insert("ZDOTDIR".to_string(), "/home/u/.config/zsh".to_string());
        let overrides =
            inject_shell_integration(&dir, "/bin/zsh", &mut zsh_args, &zsh_env).unwrap();
        assert_eq!(
            overrides,
            vec![
                (
                    "ZDOTDIR".to_string(),
                    dir.join("zsh-zdotdir").to_string_lossy().into_owned()
                ),
                (
                    "ASPI_K_REAL_ZDOTDIR".to_string(),
                    "/home/u/.config/zsh".to_string()
                )
            ]
        );
        assert!(dir.join("zsh-zdotdir/.zshrc").is_file());

        // Integration scripts are idempotent and zsh wrappers expose the real
        // ZDOTDIR to user config files while sourcing them.
        let bash = std::fs::read_to_string(dir.join("aspi-k.bash")).unwrap();
        assert!(bash.contains("__ASPI_K_BASH_INTEGRATED"));
        let zsh = std::fs::read_to_string(dir.join("aspi-k.zsh")).unwrap();
        assert!(zsh.contains("__ASPI_K_ZSH_INTEGRATED"));
        let fish = std::fs::read_to_string(dir.join("aspi-k.fish")).unwrap();
        assert!(fish.contains("__ASPI_K_FISH_INTEGRATED"));
        for file in [".zshenv", ".zprofile", ".zshrc", ".zlogin", ".zlogout"] {
            let wrapper = std::fs::read_to_string(dir.join("zsh-zdotdir").join(file)).unwrap();
            if file == ".zshrc" {
                assert!(wrapper.contains("ASPI_K_REAL_ZDOTDIR/.zshrc"));
                assert!(wrapper.contains("aspi-k.zsh"));
            }
            assert!(wrapper.contains("__aspi_k_wrapper_zdotdir"), "{wrapper}");
            assert!(
                wrapper.contains("ZDOTDIR=\"$ASPI_K_REAL_ZDOTDIR\""),
                "{wrapper}"
            );
            assert!(
                wrapper.contains("ZDOTDIR=\"$__aspi_k_wrapper_zdotdir\""),
                "{wrapper}"
            );
        }

        let mut login_bash = vec!["-l".to_string()];
        assert!(inject_shell_integration(&dir, "/bin/bash", &mut login_bash, &env).is_none());
        let mut command_bash = vec!["-c".to_string(), "echo hi".to_string()];
        assert!(inject_shell_integration(&dir, "/bin/bash", &mut command_bash, &env).is_none());

        let mut ps_args = vec!["-NoProfile".to_string()];
        assert!(
            inject_shell_integration(
                &dir,
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                &mut ps_args,
                &env
            )
            .is_some()
        );
        assert_eq!(ps_args[0], "-NoProfile");
        assert_eq!(ps_args[1], "-NoLogo");
        assert_eq!(ps_args[2], "-NoExit");
        assert_eq!(ps_args[3], "-Command");
        assert!(ps_args[4].contains("aspi-k.ps1"));
        assert!(dir.join("aspi-k.ps1").is_file());
        let mut ps_command = vec!["-Command".to_string(), "echo hi".to_string()];
        assert!(inject_shell_integration(&dir, "pwsh.exe", &mut ps_command, &env).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn bash_integration_source_is_idempotent() {
        if std::process::Command::new("bash")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let dir = std::env::temp_dir().join(format!("aspi-k-bash-int-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("aspi-k.bash");
        std::fs::write(&script, include_str!("../../../shell/aspi-k.bash")).unwrap();
        let quoted = shell_quote(&script.to_string_lossy());
        let command =
            format!(". {quoted}; . {quoted}; printf '%s\n---\n%s\n' \"$PS1\" \"$PROMPT_COMMAND\"");
        let output = std::process::Command::new("bash")
            .args(["--noprofile", "--norc", "-i", "-c", &command])
            .env("HOME", &dir)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.matches("]133;A").count(), 1, "{stdout:?}");
        assert_eq!(stdout.matches("__aspi_k_precmd").count(), 1, "{stdout:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn form_warning_catches_duplicates_and_bad_fields() {
        let mut config = Config::default();
        config.profiles.insert("work".into(), Default::default());
        let profile_form = |fields: Vec<&str>, original: Option<&str>| ConfigForm {
            kind: FormKind::Profile {
                original: original.map(str::to_string),
            },
            title: "Profile".into(),
            fields: vec![
                FormField {
                    label: "Name",
                    value: fields[0].into(),
                },
                FormField {
                    label: "Shell",
                    value: String::new(),
                },
                FormField {
                    label: "SSH target",
                    value: String::new(),
                },
                FormField {
                    label: "Remote command",
                    value: String::new(),
                },
                FormField {
                    label: "Args",
                    value: fields[1].into(),
                },
                FormField {
                    label: "Working dir",
                    value: String::new(),
                },
                FormField {
                    label: "Env",
                    value: fields[2].into(),
                },
            ],
            active: 0,
            error: None,
        };
        assert!(
            form_warning(&profile_form(vec!["work", "", ""], None), &config)
                .unwrap()
                .contains("already exists")
        );
        assert!(form_warning(&profile_form(vec!["work", "", ""], Some("work")), &config).is_none());
        assert!(
            form_warning(&profile_form(vec!["new", "\"bad", ""], None), &config)
                .unwrap()
                .contains("unterminated")
        );
        assert!(
            form_warning(&profile_form(vec!["new", "", "NOPE"], None), &config)
                .unwrap()
                .contains("KEY=VALUE")
        );

        let font = ConfigForm {
            kind: FormKind::Font,
            title: "Font".into(),
            fields: vec![
                FormField {
                    label: "Family",
                    value: String::new(),
                },
                FormField {
                    label: "Fallbacks",
                    value: String::new(),
                },
            ],
            active: 0,
            error: None,
        };
        assert!(form_warning(&font, &config).is_some());

        let theme = ConfigForm {
            kind: FormKind::Theme,
            title: "Theme".into(),
            fields: vec![
                FormField {
                    label: "Import path",
                    value: "/no/such/theme.conf".into(),
                },
                FormField {
                    label: "Foreground",
                    value: String::new(),
                },
                FormField {
                    label: "Background",
                    value: String::new(),
                },
                FormField {
                    label: "Cursor",
                    value: String::new(),
                },
                FormField {
                    label: "Selection",
                    value: String::new(),
                },
                FormField {
                    label: "ANSI",
                    value: "#000000".into(),
                },
            ],
            active: 0,
            error: None,
        };
        assert!(form_warning(&theme, &config).unwrap().contains("not found"));

        // Existing but unparsable import file is reported live.
        let tmp =
            std::env::temp_dir().join(format!("aspi-k-bad-theme-{}.conf", std::process::id()));
        std::fs::write(&tmp, "not a real kitty theme\n").unwrap();
        let mut bad_import = theme.clone();
        bad_import.fields[0].value = tmp.display().to_string();
        bad_import.fields[5].value = String::new();
        assert!(
            form_warning(&bad_import, &config)
                .unwrap()
                .starts_with("theme import:")
        );
        let _ = std::fs::remove_file(&tmp);

        let mut bad_hex = theme.clone();
        bad_hex.fields[0].value = String::new();
        bad_hex.fields[1].value = "#zzz".into();
        bad_hex.fields[5].value = String::new();
        assert!(
            form_warning(&bad_hex, &config)
                .unwrap()
                .contains("foreground")
        );

        let mut bad_ansi = theme;
        bad_ansi.fields[0].value = String::new();
        bad_ansi.fields[5].value = (0..16)
            .map(|i| format!("#{i:02x}zzzz"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(
            form_warning(&bad_ansi, &config)
                .unwrap()
                .contains("ANSI[0]")
        );
    }

    #[test]
    fn key_conflicts_reports_duplicate_chords() {
        let keys = std::collections::BTreeMap::from([
            ("new_tab".to_string(), "ctrl-shift-t".to_string()),
            ("other".to_string(), "ctrl-shift-t".to_string()),
            ("search".to_string(), "ctrl-shift-f".to_string()),
        ]);
        assert_eq!(
            key_conflicts(&keys, "new_tab", "ctrl-shift-t"),
            vec!["other".to_string()]
        );
        assert!(key_conflicts(&keys, "search", "ctrl-shift-f").is_empty());
    }

    #[test]
    fn arg_list_supports_quotes_and_escapes() {
        assert_eq!(
            parse_arg_list("-l --flag value").unwrap(),
            vec!["-l", "--flag", "value"]
        );
        assert_eq!(
            parse_arg_list("-o \"ProxyCommand=ssh -W %h:%p jump\"").unwrap(),
            vec!["-o", "ProxyCommand=ssh -W %h:%p jump"]
        );
        assert_eq!(
            parse_arg_list("'hello world' \"\"").unwrap(),
            vec!["hello world", ""]
        );
        assert_eq!(parse_arg_list("a\\ b").unwrap(), vec!["a b"]);
        assert!(parse_arg_list("\"unterminated").is_err());
    }

    #[test]
    fn split_inherits_focused_pane_profile() {
        let palette = Palette::one_dark();
        let mut config = Config::default();
        config.profiles.insert(
            "work".to_string(),
            aspi_k_config::Profile {
                shell: Some("/bin/sh".to_string()),
                ..Default::default()
            },
        );
        let mut tab = Tab::new_with_profile(&palette, &config, Some("work"));
        assert_eq!(tab.focused().profile.as_deref(), Some("work"));
        let new_id = tab
            .split(&palette, &config, split::Direction::Horizontal)
            .expect("split");
        assert_eq!(tab.pane(new_id).profile.as_deref(), Some("work"));
        assert_eq!(tab.focused, new_id);
        for pane in tab.panes.values_mut() {
            if let Some(pty) = pane.pty.as_mut() {
                let _ = pty.kill();
            }
        }
    }

    #[test]
    fn pane_maximize_only_toggles_when_split_and_clears_on_focus_change() {
        let palette = Palette::one_dark();
        let mut config = Config::default();
        config.profiles.insert(
            "work".to_string(),
            aspi_k_config::Profile {
                shell: Some("/bin/sh".to_string()),
                ..Default::default()
            },
        );
        let mut tab = Tab::new_with_profile(&palette, &config, Some("work"));
        tab.toggle_maximize();
        assert_eq!(tab.maximized, None, "single pane cannot maximize");
        let new_id = tab
            .split(&palette, &config, split::Direction::Horizontal)
            .expect("split");
        tab.toggle_maximize();
        assert_eq!(tab.maximized, Some(new_id));
        tab.toggle_maximize();
        assert_eq!(tab.maximized, None);
        tab.toggle_maximize();
        tab.focus(0);
        assert_eq!(tab.maximized, None, "focus change unmaximizes");
        for pane in tab.panes.values_mut() {
            if let Some(pty) = pane.pty.as_mut() {
                let _ = pty.kill();
            }
        }
    }

    #[test]
    fn ssh_target_parsing_splits_port_and_keeps_ipv6() {
        assert_eq!(
            parse_ssh_target("user@host"),
            ("user@host".to_string(), None)
        );
        assert_eq!(
            parse_ssh_target("user@host:2222"),
            ("user@host".to_string(), Some("2222".to_string()))
        );
        assert_eq!(
            parse_ssh_target("example.com:22"),
            ("example.com".to_string(), Some("22".to_string()))
        );
        assert_eq!(
            parse_ssh_target("[::1]:2200"),
            ("[::1]".to_string(), Some("2200".to_string()))
        );
        assert_eq!(parse_ssh_target("[::1]"), ("[::1]".to_string(), None));
        // Non-numeric suffix is part of the destination, not a port.
        assert_eq!(
            parse_ssh_target("user@host:ssh"),
            ("user@host:ssh".to_string(), None)
        );
    }

    #[test]
    fn env_list_parses_pairs_and_rejects_garbage() {
        let env = parse_env_list(" EDITOR=nvim, FOO=bar , ").unwrap();
        assert_eq!(env.get("EDITOR").map(String::as_str), Some("nvim"));
        assert_eq!(env.get("FOO").map(String::as_str), Some("bar"));
        assert!(parse_env_list("").unwrap().is_empty());
        assert!(parse_env_list("NOPE").is_err());
        assert!(parse_env_list("=value").is_err());
    }

    #[test]
    fn ansi_list_requires_sixteen_colours() {
        assert!(parse_ansi_list("").unwrap().is_none());
        let sixteen = (0..16)
            .map(|i| format!("#{i:02x}0000"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            parse_ansi_list(&sixteen).unwrap().map(|v| v.len()),
            Some(16)
        );
        assert!(parse_ansi_list("#000000, #ffffff").is_err());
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

#[cfg(test)]
mod divider_drag_tests {
    use super::*;
    use aspi_k_view::GridGeometry;

    fn geom(x: f32, y: f32, w: f32, h: f32) -> GridGeometry {
        GridGeometry {
            origin_x: x,
            origin_y: y,
            cell_w: 8.0,
            cell_h: 16.0,
            cols: 10,
            rows: 10,
            width: w,
            height: h,
        }
    }

    #[test]
    fn divider_span_uses_all_leaves_for_nested_splits() {
        // Four equal columns in a 1000px-wide split, 4px dividers between them.
        let cols = vec![
            geom(0.0, 0.0, 246.0, 400.0),
            geom(250.0, 0.0, 246.0, 400.0),
            geom(500.0, 0.0, 246.0, 400.0),
            geom(750.0, 0.0, 246.0, 400.0),
        ];
        let span = divider_axis_span(&cols, split::Direction::Horizontal).unwrap();
        // Leaf outer edges span 996px; excluding the dragged split's 4px
        // divider leaves 992px for the flex-grow shares (not 246/0.5).
        assert!((span - 992.0).abs() < 0.01, "span was {span}");

        let rows = vec![geom(0.0, 0.0, 500.0, 196.0), geom(0.0, 200.0, 500.0, 196.0)];
        let span = divider_axis_span(&rows, split::Direction::Vertical).unwrap();
        assert!((span - 392.0).abs() < 0.01, "span was {span}");
    }

    #[test]
    fn split_tree_leaves_under_matches_drag_paths() {
        let mut tree = split::SplitTree::new();
        let one = tree.split(0, split::Direction::Horizontal).unwrap();
        let two = tree.split(one, split::Direction::Horizontal).unwrap();
        assert_eq!(tree.leaves_under(&[]), Some(vec![0, one, two]));
        assert_eq!(tree.leaves_under(&[true]), Some(vec![one, two]));
        assert_eq!(tree.leaves_under(&[false]), None);
    }
}

#[cfg(test)]
mod shell_env_tests {
    use super::*;

    #[test]
    fn shell_env_spec_round_trips_and_rejects_invalid_values() {
        let state = parse_shell_env_spec("conda=inference;venv=").unwrap();
        assert_eq!(state.conda.as_deref(), Some("inference"));
        assert_eq!(
            format_shell_env_spec(&state).as_deref(),
            Some("conda=inference;venv=")
        );
        let venv = parse_shell_env_spec("conda=;venv=/home/me/env").unwrap();
        assert_eq!(venv.venv.as_deref(), Some("/home/me/env"));
        let empty = parse_shell_env_spec("conda=;venv=").unwrap();
        assert_eq!(format_shell_env_spec(&empty), None);
        assert!(parse_shell_env_spec("conda=bad name;venv=").is_none());
        assert!(parse_shell_env_spec("conda=x;venv=relative").is_none());
        assert!(parse_shell_env_spec("conda=x;venv=/tmp/bad\npath").is_none());
        assert!(parse_shell_env_spec("garbage").is_none());
    }

    #[test]
    fn shell_env_activation_commands_are_quoted_and_safe() {
        let conda = ShellEnvState {
            conda: Some("inference".into()),
            venv: None,
        };
        assert_eq!(
            shell_env_activation_command(&conda, "/bin/bash").as_deref(),
            Some("conda activate 'inference'")
        );
        let venv = ShellEnvState {
            conda: None,
            venv: Some("/home/me/my env".into()),
        };
        assert_eq!(
            shell_env_activation_command(&venv, "/bin/bash").as_deref(),
            Some("source '/home/me/my env/bin/activate'")
        );
        assert_eq!(
            shell_env_activation_command(&venv, "/usr/bin/fish").as_deref(),
            Some("source '/home/me/my env/bin/activate.fish'")
        );
        let win_venv = ShellEnvState {
            conda: None,
            venv: Some("C:\\Users\\me\\my env".into()),
        };
        assert_eq!(
            shell_env_activation_command(
                &win_venv,
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
            )
            .as_deref(),
            Some("& 'C:\\Users\\me\\my env\\Scripts\\Activate.ps1'")
        );
        assert_eq!(
            shell_env_activation_command(&win_venv, r"C:\Windows\System32\cmd.exe").as_deref(),
            Some("\"C:\\Users\\me\\my env\\Scripts\\activate.bat\"")
        );
        let conda_ps = ShellEnvState {
            conda: Some("inference".into()),
            venv: None,
        };
        assert_eq!(
            shell_env_activation_command(&conda_ps, r"C:\Program Files\PowerShell\7\pwsh.exe")
                .as_deref(),
            Some("conda activate 'inference'")
        );
        let win_venv_parse = parse_shell_env_spec("conda=;venv=C:\\Users\\me\\env").unwrap();
        assert_eq!(win_venv_parse.venv.as_deref(), Some("C:\\Users\\me\\env"));
        let injection = ShellEnvState {
            conda: Some("x';rm -rf /".into()),
            venv: None,
        };
        assert!(shell_env_activation_command(&injection, "/bin/bash").is_none());
    }

    #[test]
    fn shell_integration_scripts_report_shell_env_and_pane_history() {
        let bash = include_str!("../../../shell/aspi-k.bash");
        let zsh = include_str!("../../../shell/aspi-k.zsh");
        let fish = include_str!("../../../shell/aspi-k.fish");
        let ps = include_str!("../../../shell/aspi-k.ps1");
        for script in [bash, zsh, fish, ps] {
            assert!(script.contains("aspi_shell_env"));
        }
        assert!(ps.contains("Set-PSReadLineOption"));
        assert!(ps.contains("SaveIncrementally"));
        assert!(ps.contains("ASPI_K_HISTORY_FILE"));
        assert!(ps.contains("]133;A"));
        assert!(ps.contains("]7;"));
        assert!(ps.contains("SetUserVar=aspi_shell_env"));
        for script in [bash, zsh] {
            assert!(script.contains("ASPI_K_HISTORY_FILE"));
            assert!(script.contains("HISTFILE=\"$ASPI_K_HISTORY_FILE\""));
        }
        assert!(zsh.contains("INC_APPEND_HISTORY"));
        assert!(fish.contains("ASPI_K_HISTORY_SESSION"));
        assert!(fish.contains("fish_history"));
    }
}

#[cfg(test)]
mod pane_scroll_tests {
    use super::*;

    #[test]
    fn scrolling_hovered_pane_does_not_scroll_focused_pane() {
        let palette = Palette::one_dark();
        let mut config = Config::default();
        config.profiles.insert(
            "work".to_string(),
            aspi_k_config::Profile {
                shell: Some("/bin/sh".to_string()),
                ..Default::default()
            },
        );
        let mut tab = Tab::new_with_profile(&palette, &config, Some("work"));
        let second = tab
            .split(&palette, &config, split::Direction::Horizontal)
            .expect("split");
        assert_eq!(tab.focused, second, "new split takes focus");
        for pane in tab.panes.values_mut() {
            for i in 0..60 {
                pane.term.feed(format!("line{i}\r\n").as_bytes());
            }
            let _ = pane.term.take_damage();
        }
        assert!(tab.pane(0).term.history_size() > 0);
        assert!(tab.pane(second).term.history_size() > 0);

        // Wheel/touchpad input over pane 0 must scroll pane 0, even though
        // pane `second` is focused.
        assert!(scroll_pane_by(&mut tab, 0, 3, &palette));
        assert!(tab.pane(0).term.display_offset() > 0);
        assert_eq!(
            tab.pane(second).term.display_offset(),
            0,
            "focused pane must not scroll"
        );
        for pane in tab.panes.values_mut() {
            if let Some(pty) = pane.pty.as_mut() {
                let _ = pty.kill();
            }
        }
    }
}

#[cfg(test)]
mod user_local_update_tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aspi-k-update-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn user_local_reexec_selects_only_newer_copy_and_never_loops() {
        let dir = temp_dir("reexec");
        let root = dir.join("local");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        let local_bin = user_local_binary_path(&root);
        std::fs::write(&local_bin, b"binary").unwrap();
        std::fs::write(user_local_version_path(&root), "v0.3.1\n").unwrap();
        let system_bin = dir.join("system").join("aspi-k");
        std::fs::create_dir_all(system_bin.parent().unwrap()).unwrap();
        std::fs::write(&system_bin, b"binary").unwrap();

        assert_eq!(
            user_local_reexec_binary(&root, &system_bin, "0.3.0"),
            Some(local_bin.clone())
        );
        assert_eq!(
            user_local_reexec_binary(&root, &system_bin, "0.3.1"),
            None,
            "same version must let the system binary run"
        );
        assert_eq!(
            user_local_reexec_binary(&root, &system_bin, "0.4.0"),
            None,
            "system update must take over"
        );
        assert_eq!(
            user_local_reexec_binary(&root, &local_bin, "0.3.0"),
            None,
            "already running the user-local copy must not re-exec"
        );
        std::fs::remove_file(user_local_version_path(&root)).unwrap();
        assert_eq!(user_local_reexec_binary(&root, &system_bin, "0.3.0"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_to_user_local_replaces_binary_and_writes_version() {
        let dir = temp_dir("install");
        let root = dir.join("aspi-k-local");
        let new_binary = dir.join("downloaded-aspi-k");
        std::fs::write(&new_binary, b"new-binary").unwrap();
        let dest = install_to_user_local(&root, &new_binary, "v0.3.1").unwrap();
        assert_eq!(dest, user_local_binary_path(&root));
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-binary");
        assert_eq!(
            std::fs::read_to_string(user_local_version_path(&root)).unwrap(),
            "v0.3.1\n"
        );
        // A later update replaces the same stable path and marker.
        std::fs::write(&new_binary, b"newer-binary").unwrap();
        install_to_user_local(&root, &new_binary, "v0.3.2").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"newer-binary");
        assert_eq!(
            std::fs::read_to_string(user_local_version_path(&root)).unwrap(),
            "v0.3.2\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn executable_dir_probe_and_bin_link_behaviour() {
        let dir = temp_dir("probe");
        let exe = dir.join("aspi-k");
        std::fs::write(&exe, b"binary").unwrap();
        assert!(executable_dir_is_writable(&exe));

        #[cfg(unix)]
        {
            let local_bin = dir.join("local-bin");
            let dest = dir.join("real-aspi-k");
            std::fs::write(&dest, b"binary").unwrap();
            install_user_bin_link_at(&local_bin, &dest);
            let link = local_bin.join("aspi-k");
            assert!(
                std::fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read_link(&link).unwrap(), dest);
            // A real file is never overwritten.
            std::fs::remove_file(&link).unwrap();
            std::fs::write(&link, b"keep-me").unwrap();
            install_user_bin_link_at(&local_bin, &dest);
            assert_eq!(std::fs::read(&link).unwrap(), b"keep-me");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
