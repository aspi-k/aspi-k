// SPDX-License-Identifier: AGPL-3.0-or-later

//! Headless terminal emulation core.
//!
//! This crate is deliberately **UI-free**: it must never depend on GPUI, and it
//! must stay usable without a display. The contract is deliberately narrow:
//!
//! ```text
//! bytes from the pty  ->  parser  ->  Terminal  ->  grid snapshot / dirty rows
//! ```
//!
//! Keeping this crate headless is what makes the hardest part of the project
//! testable: snapshot tests feed real captured byte streams in and diff the grid,
//! `cargo fuzz` exercises the parser, and benchmarks run in CI without a GPU.
//! See `ARCHITECTURE.md` §3, rules R1 and R2.
//!
//! # Status
//!
//! Scaffolding only. The grid, parser glue, scrollback, selection, and mode
//! handling land at milestone M1 (see `ROADMAP.md`).

#![forbid(unsafe_code)]

/// Placeholder so the crate compiles and `cargo test` has something to run.
///
/// Replaced at M1 by `Terminal`, `Grid`, and the `avt` integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    /// The current version of the emulation core.
    pub const fn current() -> Self {
        Self {
            major: 0,
            minor: 0,
            patch: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_pre_release() {
        assert_eq!(Version::current().major, 0);
    }
}
