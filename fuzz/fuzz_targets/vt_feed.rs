// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_main]

use aspi_k_vt::{Palette, Terminal};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut term = Terminal::new(80, 24, 1000);
    term.feed(data);
    let _ = term.lines();
    let _ = term.snapshot(&Palette::one_dark());
    let _ = term.take_replies();
    let _ = term.take_clipboard_stores();
    let _ = term.take_clipboard_loads(None);
    let _ = term.commands();
    if data.len().is_multiple_of(4) {
        term.resize(40, 12);
        term.feed(data);
        let _ = term.text();
    }
});
