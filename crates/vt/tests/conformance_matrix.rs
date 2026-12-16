// SPDX-License-Identifier: AGPL-3.0-or-later

//! Integration conformance matrix for DEC private modes and wide-glyph edges.

use aspi_k_vt::{CursorShape, MouseReporting, Terminal};

#[test]
fn dec_private_mode_matrix_toggles() {
    let mut t = Terminal::new(10, 3, 0);
    assert_eq!(t.mouse_reporting(), MouseReporting::Off);
    assert!(!t.sgr_mouse());
    assert!(t.cursor_visible());
    assert_eq!(t.cursor_shape(), CursorShape::Block);
    assert!(!t.alt_screen());
    assert!(!t.bracketed_paste());
    assert!(!t.focus_reporting());
    assert!(!t.application_cursor_keys());

    t.feed(b"\x1b[?1000h\x1b[?1006h\x1b[?25l\x1b[?1049h\x1b[?2004h\x1b[?1004h\x1b[?1h");
    assert_eq!(t.mouse_reporting(), MouseReporting::Click);
    assert!(t.sgr_mouse());
    assert!(!t.cursor_visible());
    assert_eq!(t.cursor_shape(), CursorShape::Hidden);
    assert!(t.alt_screen());
    assert!(t.bracketed_paste());
    assert!(t.focus_reporting());
    assert!(t.application_cursor_keys());
    t.feed(b"\x1b[?25h\x1b[5 q");
    assert!(t.cursor_visible());
    assert_eq!(t.cursor_shape(), CursorShape::Bar);

    t.feed(b"\x1b[?1000l\x1b[?1006l\x1b[?1049l\x1b[?2004l\x1b[?1004l\x1b[?1l\x1b[2 q");
    assert_eq!(t.mouse_reporting(), MouseReporting::Off);
    assert!(!t.sgr_mouse());
    assert!(t.cursor_visible());
    assert!(!t.alt_screen());
    assert!(!t.bracketed_paste());
    assert!(!t.focus_reporting());
    assert!(!t.application_cursor_keys());
    assert_eq!(t.cursor_shape(), CursorShape::Block);
}

#[test]
fn wide_glyph_exact_fit_and_right_margin_wrap() {
    let mut exact = Terminal::new(2, 2, 0);
    exact.feed("你".as_bytes());
    assert_eq!(exact.lines()[0], "你");
    assert_eq!(exact.lines()[1], "");

    let mut wrap = Terminal::new(3, 2, 0);
    wrap.feed("ab你".as_bytes());
    let lines = wrap.lines();
    assert_eq!(lines[0], "ab");
    assert_eq!(lines[1], "你");
}

#[test]
fn overwriting_wide_glyph_left_cell_does_not_leave_orphan_spacer() {
    let mut t = Terminal::new(4, 2, 0);
    t.feed("你".as_bytes());
    t.feed(b"\x1b[1;1Hx");
    assert_eq!(t.lines()[0], "x");
}

#[test]
fn combining_mark_stays_on_previous_cell() {
    let mut t = Terminal::new(8, 2, 0);
    t.feed("e\u{301}x".as_bytes());
    assert_eq!(t.cursor().1, 2);
    assert_eq!(t.lines()[0].chars().next(), Some('e'));
}

#[test]
fn cursor_save_restore_and_erase_operations() {
    let mut t = Terminal::new(6, 3, 0);
    t.feed(b"abc\r\nde");
    t.feed(b"\x1b7\x1b[1;1HXY\x1b8Z");
    let lines = t.lines();
    assert_eq!(lines[0], "XYc");
    assert_eq!(lines[1], "deZ");

    let mut e = Terminal::new(4, 2, 0);
    e.feed(b"abcd\x1b[1;1H\x1b[1C\x1b[K");
    assert_eq!(e.lines()[0], "a");
    e.feed(b"\x1b[1;1H\x1b[2CX");
    assert_eq!(e.lines()[0], "a X");
}

#[test]
fn alternate_screen_restores_primary_contents() {
    let mut t = Terminal::new(8, 2, 0);
    t.feed(b"main\x1b[?1049hALT\x1b[?1049l!");
    assert_eq!(t.lines()[0], "main!");
    assert!(!t.alt_screen());
}
