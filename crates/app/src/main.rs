// SPDX-License-Identifier: AGPL-3.0-or-later

//! aspi-k — a GPU-accelerated terminal emulator built on GPUI.
//!
//! # Milestone M0
//!
//! This is deliberately the smallest thing that proves the whole stack works
//! end to end: a real GPUI window, a real shell on a real pty, and the shell's bytes
//! painted by the GPU. See `ROADMAP.md`.
//!
//! It renders raw pty output as monospace text with no grid, no colors, and no
//! input handling. All three arrive at M1 with `aspi-k-vt` and a real
//! `Element` implementation (`ARCHITECTURE.md` §5).

#![forbid(unsafe_code)]

use std::sync::mpsc::Receiver;
use std::time::Duration;

use aspi_k_pty::{Exit, Pty, PtyConfig, default_shell};
use gpui::{
    App, Bounds, Context, Render, SharedString, Window, WindowBounds, WindowOptions, div,
    prelude::*, px, rgb, size,
};
use gpui_platform::application;

/// Background, the same near-black most terminal themes settle on.
const BG: u32 = 0x000b_0f14;
/// Foreground.
const FG: u32 = 0x00d6_dde8;
/// Muted text for the status bar.
const DIM: u32 = 0x006b_7a8f;
/// Monospace family. M3 replaces this with a user-configured font + fallback chain.
const FONT: &str = "DejaVu Sans Mono";

/// How often we drain the pty channel. One frame at 120 Hz is 8.3 ms; polling at
/// 8 ms means at most one extra frame of latency, and we never `notify()` per byte
/// (invariant I2 in `ARCHITECTURE.md` §6).
const POLL_INTERVAL: Duration = Duration::from_millis(8);

/// Upper bound on retained scrollback for M0. M1 replaces this with a real ring
/// buffer inside `aspi-k-vt`.
const MAX_OUTPUT_BYTES: usize = 512 * 1024;

/// How many lines we hand to GPUI. The element tree is rebuilt on notify, so an
/// unbounded line count would be O(scrollback) per frame.
const MAX_RENDERED_LINES: usize = 120;

struct TerminalApp {
    /// `None` once the child exits; kept so the window survives the shell.
    pty: Option<Pty>,
    rx: Receiver<Vec<u8>>,
    output: String,
    exit: Option<Exit>,
    shell: String,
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
                    // A disconnected receiver keeps the UI alive and shows the
                    // failure instead of panicking out of `render`.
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

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let alive = this.update(cx, |app, cx| app.drain(cx)).unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();

        Self {
            pty,
            rx,
            output: String::new(),
            exit: None,
            shell: shell_name,
        }
    }

    /// Pull everything currently buffered out of the pty channel.
    ///
    /// Returns `false` once the session is over and the UI can stop polling.
    fn drain(&mut self, cx: &mut Context<Self>) -> bool {
        let mut got_data = false;
        loop {
            match self.rx.try_recv() {
                Ok(chunk) => {
                    self.output.push_str(&String::from_utf8_lossy(&chunk));
                    got_data = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if self.exit.is_none() {
                        self.exit = self.pty.as_mut().and_then(|p| p.try_wait().ok().flatten());
                        got_data = true;
                    }
                    self.pty = None;
                    if got_data {
                        cx.notify();
                    }
                    return false;
                }
            }
        }

        if got_data {
            self.trim();
            cx.notify();
        }
        true
    }

    /// Keep `output` bounded, trimming on a char boundary.
    fn trim(&mut self) {
        if self.output.len() <= MAX_OUTPUT_BYTES {
            return;
        }
        let cut = self.output.len() - MAX_OUTPUT_BYTES;
        let boundary = self
            .output
            .char_indices()
            .map(|(i, _)| i)
            .find(|&i| i >= cut)
            .unwrap_or(self.output.len());
        self.output.drain(..boundary);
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
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let lines: Vec<SharedString> = self
            .output
            .lines()
            .rev()
            .take(MAX_RENDERED_LINES)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(SharedString::from)
            .collect();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(BG))
            .font_family(FONT)
            .text_sm()
            .text_color(rgb(FG))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(0x001c_2633))
                    .text_color(rgb(DIM))
                    .child(SharedString::from(self.status())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .px_3()
                    .py_2()
                    .gap_0()
                    .overflow_hidden()
                    .children(lines),
            )
    }
}

fn main() {
    application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(900.0), px(560.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(TerminalApp::new),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
