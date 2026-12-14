// SPDX-License-Identifier: AGPL-3.0-or-later

//! aspi-k — a GPU-accelerated terminal emulator built on GPUI.
//!
//! Milestone M1: a real GPUI window, a real shell on a real pty, the pty's bytes
//! interpreted by `aspi-k-vt`, and the resulting grid painted by `aspi-k-view`.
//! See `ROADMAP.md` and `ARCHITECTURE.md`.
//!
//! # Threading and repaint model
//!
//! The pty reader runs on its own thread and pushes chunks into an `mpsc` channel.
//! A single task on the app's background executor ticks every [`POLL_INTERVAL`],
//! drains whatever arrived, and calls `cx.notify()` **at most once per tick** —
//! never once per byte (invariant I2). With no output there is no work and no
//! repaint, so an idle terminal costs nothing.
//!
//! # Diagnostics
//!
//! - `ASPI_STATS=1` — per-frame paint/shaping cost and grid geometry
//! - `ASPI_FONTS=1` — fonts GPUI can actually see

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use aspi_k_pty::{Exit, Pty, PtyConfig, default_shell};
use aspi_k_view::{LayoutWatcher, ShapedCache, TerminalView};
use aspi_k_vt::{Palette, Snapshot, Terminal};
use gpui::{
    App, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, Render,
    ResizeEdge, SharedString, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use gpui_platform::application;

/// Background, the same near-black most terminal themes settle on.
const BG: u32 = 0x000b_0f14;
/// Muted text for the status bar.
const DIM: u32 = 0x006b_7a8f;
/// Monospace family. M3 replaces this with a user-configured font + fallback chain.
const FONT: &str = "DejaVu Sans Mono";

/// How often we drain the pty channel. One frame at 120 Hz is 8.3 ms; polling at
/// 8 ms means at most one extra frame of latency, and we never `notify()` per byte
/// (invariant I2 in `ARCHITECTURE.md` §6).
const POLL_INTERVAL: Duration = Duration::from_millis(8);

/// Scrollback retained by the emulator, in lines.
const SCROLLBACK: usize = 10_000;

/// Upper bound on how much pty output one tick will consume.
///
/// `drain` must never loop until the channel is empty: a firehose producer
/// (`yes`, `cat bigfile`, a build log) refills faster than we can consume, so an
/// unbounded loop never returns — no resize, no snapshot rebuild, no paint, and the
/// window looks frozen while the process burns CPU. Bounding the batch guarantees a
/// frame between batches, which is also what turns back-pressure into the pty
/// blocking the child instead of freezing the UI.
const MAX_CHUNKS_PER_TICK: usize = 64;
const MAX_BYTES_PER_TICK: usize = 256 * 1024;

/// Grid size used for the very first frame, before layout has been measured.
const COLS: u16 = 100;
const ROWS: u16 = 30;

fn stats_enabled() -> bool {
    std::env::var_os("ASPI_STATS").is_some()
}

struct TerminalApp {
    /// `None` once the child exits; kept so the window survives the shell.
    pty: Option<Pty>,
    rx: Receiver<Vec<u8>>,
    /// The emulator. Bytes from the pty go in here, never straight to the UI.
    term: Terminal,
    /// Grid snapshot, rebuilt only when the terminal changes — never per frame
    /// (`ARCHITECTURE.md` rule R5).
    snapshot: Arc<Snapshot>,
    palette: Palette,
    /// Grid size as actually laid out, published by the element (see C6).
    layout: LayoutWatcher,
    /// Shaped rows, shared across frames. Elements are rebuilt every frame, so the
    /// cache must live here or it would never hit.
    cache: ShapedCache,
    exit: Option<Exit>,
    shell: String,
    /// Keyboard focus. Without a focused handle the window receives no key events.
    focus: FocusHandle,
    /// Modifier-only keystrokes and other noise are ignored before they reach the pty.
    typed: u64,
}

impl TerminalApp {
    fn new(cx: &mut Context<Self>) -> Self {
        let shell = default_shell();
        let shell_name = shell.display().to_string();
        let config = PtyConfig::new(shell_name.clone());

        let (pty, rx) = match Pty::spawn(&config) {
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

        let term = Terminal::new(COLS, ROWS, SCROLLBACK);
        let palette = Palette::one_dark();
        let snapshot = Arc::new(term.snapshot(&palette));

        let app = Self {
            pty,
            rx,
            term,
            snapshot,
            palette,
            layout: LayoutWatcher::new(),
            cache: ShapedCache::new(),
            exit: None,
            shell: shell_name,
            focus: cx.focus_handle(),
            typed: 0,
        };

        Self::spawn_poll_task(cx);
        app
    }

    /// One task drives everything: drain, resize, repaint.
    fn spawn_poll_task(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut ticks: u64 = 0;
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                ticks += 1;

                // One update per tick: drain, then act on any geometry change.
                let outcome = this.update(cx, |app, cx| {
                    let alive = app.drain(cx);
                    app.sync_grid(cx);
                    alive
                });
                match outcome {
                    Ok(true) => {}
                    Ok(false) => {
                        if stats_enabled() {
                            eprintln!("aspi-k: session ended after {ticks} ticks");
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

    /// Pull everything currently buffered out of the pty channel.
    ///
    /// Returns `false` once the session is over and the poll task can stop.
    fn drain(&mut self, cx: &mut Context<Self>) -> bool {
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

                    // Bounded batch: leave the rest for the next tick so a frame can
                    // be painted in between. See MAX_CHUNKS_PER_TICK.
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
                        self.refresh(cx);
                    }
                    return false;
                }
            }
        }

        if got_data {
            self.refresh(cx);
        }
        true
    }

    /// Apply a grid size published by the view element: resize the emulator *and*
    /// the pty, so full-screen programs get the right `SIGWINCH`.
    fn sync_grid(&mut self, cx: &mut Context<Self>) {
        let Some((cols, rows)) = self.layout.take() else {
            return;
        };
        if stats_enabled() {
            eprintln!("aspi-k sync_grid: saw {cols}x{rows}");
        }
        let cols = cols.clamp(1, usize::from(u16::MAX)) as u16;
        let rows = rows.clamp(1, usize::from(u16::MAX)) as u16;
        if usize::from(cols) == self.term.cols() && usize::from(rows) == self.term.rows() {
            return;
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
        self.refresh(cx);
    }

    /// Rebuild the snapshot and ask for a frame.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.snapshot = Arc::new(self.term.snapshot(&self.palette));
        cx.notify();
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

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(bytes) = Self::encode_key(&event.keystroke) else {
            return;
        };
        if let Some(pty) = self.pty.as_mut()
            && let Err(err) = pty.write(&bytes)
        {
            eprintln!("aspi-k: write to pty failed: {err}");
        }
        self.typed += 1;
        let _ = cx;
    }

    fn status(&self) -> String {
        match (&self.exit, self.pty.as_ref()) {
            (Some(exit), _) if exit.success() => format!("{} · exited 0", self.shell),
            (Some(exit), _) => match &exit.signal {
                Some(signal) => format!("{} · killed by {signal}", self.shell),
                None => format!("{} · exited {}", self.shell, exit.code),
            },
            (None, Some(pty)) => match pty.pid() {
                Some(pid) => format!("{} · pid {pid}", self.shell),
                None => self.shell.clone(),
            },
            (None, None) => self.shell.clone(),
        }
    }
}

impl Render for TerminalApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(BG))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_key(event, cx);
            }))
            // No compositor decorations on GNOME, so we provide the resize border.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, event: &MouseDownEvent, window, _cx| {
                    if let Some(edge) = edge_at(event.position, window.bounds().size, 6.0) {
                        window.start_window_resize(edge);
                    }
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_this, _event: &MouseDownEvent, window, _cx| {
                            window.start_window_move();
                        }),
                    )
                    .font_family(FONT)
                    .text_sm()
                    .text_color(rgb(DIM))
                    .border_b_1()
                    .border_color(rgb(0x001c_2633))
                    .child(SharedString::from(self.status())),
            )
            .child(
                // The grid fills the remaining space and paints itself.
                div().flex().flex_col().flex_1().overflow_hidden().child(
                    TerminalView::new(self.snapshot.clone(), self.palette)
                        .on_layout(self.layout.clone())
                        .with_cache(self.cache.clone()),
                ),
            )
    }
}

/// Which window edge the pointer is within `margin` px of, if any.
///
/// GNOME does not implement `xdg-decoration`, and GPUI never draws client-side
/// decorations, so the compositor gives us no titlebar and no resize border. A
/// terminal that cannot be moved or resized is unusable on the default Ubuntu/Fedora
/// desktop, so we supply both ourselves: this picks the resize edge, and the status
/// bar is the drag handle.
fn edge_at(
    position: gpui::Point<gpui::Pixels>,
    size: gpui::Size<gpui::Pixels>,
    margin: f32,
) -> Option<ResizeEdge> {
    let x = f32::from(position.x);
    let y = f32::from(position.y);
    let w = f32::from(size.width);
    let h = f32::from(size.height);

    let left = x < margin;
    let right = x > w - margin;
    let top = y < margin;
    let bottom = y > h - margin;

    Some(match (top, bottom, left, right) {
        (true, _, true, _) => ResizeEdge::TopLeft,
        (true, _, _, true) => ResizeEdge::TopRight,
        (_, true, true, _) => ResizeEdge::BottomLeft,
        (_, true, _, true) => ResizeEdge::BottomRight,
        (true, _, _, _) => ResizeEdge::Top,
        (_, true, _, _) => ResizeEdge::Bottom,
        (_, _, true, _) => ResizeEdge::Left,
        (_, _, _, true) => ResizeEdge::Right,
        _ => return None,
    })
}

fn main() {
    application().run(|cx: &mut App| {
        // `ASPI_FONTS=1` dumps what GPUI can actually see. A terminal that silently
        // falls back to a proportional font is unreadable in a way that looks like a
        // geometry bug, so make it inspectable.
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
                ..Default::default()
            },
            |_, cx| cx.new(TerminalApp::new),
        );

        // Not `detach_and_log_err`: that routes through the `log` crate, and we
        // install no logger, so a failure to open a window would be completely
        // silent. A terminal that fails to start must say why on stderr.
        cx.spawn(async move |cx| match opening.await {
            Ok(handle) => {
                // `ASPI_RESIZE_TEST=1` resizes the window from code and logs the
                // bounds and grid before/after. That separates "the resize pipeline
                // is broken" from "the compositor gives us no edge to drag", which
                // are indistinguishable from the outside.
                if std::env::var_os("ASPI_RESIZE_TEST").is_some() {
                    let h = handle;
                    cx.spawn(async move |cx| {
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        let _ = h.update(cx, |_, window, cx| {
                            eprintln!("aspi-k resize-test: before {:?}", window.bounds().size);
                            window.resize(gpui::size(px(760.0), px(430.0)));
                            cx.notify();
                        });
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        let _ = h.update(cx, |_, window, _| {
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

    fn at(x: f32, y: f32) -> Option<ResizeEdge> {
        edge_at(
            gpui::point(px(x), px(y)),
            gpui::size(px(900.0), px(560.0)),
            6.0,
        )
    }

    #[test]
    fn window_edges_are_detected() {
        assert_eq!(at(3.0, 3.0), Some(ResizeEdge::TopLeft));
        assert_eq!(at(897.0, 3.0), Some(ResizeEdge::TopRight));
        assert_eq!(at(3.0, 557.0), Some(ResizeEdge::BottomLeft));
        assert_eq!(at(897.0, 557.0), Some(ResizeEdge::BottomRight));
        assert_eq!(at(450.0, 2.0), Some(ResizeEdge::Top));
        assert_eq!(at(450.0, 558.0), Some(ResizeEdge::Bottom));
        assert_eq!(at(2.0, 280.0), Some(ResizeEdge::Left));
        assert_eq!(at(898.0, 280.0), Some(ResizeEdge::Right));
    }

    #[test]
    fn the_middle_of_the_window_is_not_a_resize_handle() {
        assert_eq!(at(450.0, 280.0), None);
        assert_eq!(at(20.0, 100.0), None);
    }

    #[test]
    fn tab_sends_tab() {
        assert_eq!(bytes("tab").as_deref(), Some(b"\t".as_slice()));
    }
}
