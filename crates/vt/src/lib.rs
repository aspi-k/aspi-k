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

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Line, Point};
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;

/// Default scrollback, in lines. 10k is the usual "you will never miss it, and it
/// costs `10k * cols * sizeof(Cell)`" tradeoff — roughly 16 MB at 200 columns.
pub const DEFAULT_SCROLLBACK: usize = 10_000;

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

/// A terminal: a grid, a parser, and the modes an application has switched on.
///
/// Feed it bytes with [`Terminal::feed`]; read the visible screen with
/// [`Terminal::lines`]. All methods are `&mut self` or `&self` on plain fields — no
/// interior mutability, no threads (rule R2).
pub struct Terminal {
    term: Term<VoidListener>,
    processor: Processor,
    cols: usize,
    rows: usize,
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
        let term = Term::new(config, &size, VoidListener);

        Self {
            term,
            processor: Processor::new(),
            cols,
            rows,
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
        self.processor.advance(&mut self.term, bytes);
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

    /// Number of lines currently held in scrollback, above the visible screen.
    #[must_use]
    pub fn history_size(&self) -> usize {
        self.term.grid().history_size()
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
    fn zero_sized_terminal_is_clamped() {
        let t = Terminal::new(0, 0, 10);
        assert_eq!((t.cols(), t.rows()), (1, 1));
    }
}
