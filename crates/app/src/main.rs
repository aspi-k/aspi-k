// SPDX-License-Identifier: AGPL-3.0-or-later

//! aspi-k — a GPU-accelerated terminal emulator built on GPUI.
//!
//! Milestone M0 replaces this stub with: open a GPUI window, spawn `$SHELL` on a
//! pty via `portable-pty`, and render the byte stream. See `PLAN.md` §11, Phase C.

#![forbid(unsafe_code)]

fn main() {
    println!(
        "aspi-k {} (pre-alpha) — no window yet; see PLAN.md §11 for the M0 checklist",
        env!("CARGO_PKG_VERSION")
    );
}
