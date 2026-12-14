// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GPUI terminal view: layout, painting, cursor, selection, IME.
//!
//! This is one of only three crates allowed to depend on GPUI
//! (`ARCHITECTURE.md` rule R1). It renders a grid produced by `aspi-k-vt` and feeds
//! keystrokes back to `aspi-k-pty`.
//!
//! # Status
//!
//! Skeleton. The grid `Element` lands at milestone M1.

#![forbid(unsafe_code)]

/// Re-exported so downstream crates can name the same `gpui` version we pinned,
/// instead of adding a second, possibly different, dependency on it.
pub use gpui;
