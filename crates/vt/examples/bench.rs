// SPDX-License-Identifier: AGPL-3.0-or-later

//! Throughput benchmark for the headless emulator: feed ~32 MiB of coloured
//! shell-like output and time `snapshot()` per frame.
//!
//! Run with `cargo run --release -p aspi-k-vt --example bench`.

use std::hint::black_box;
use std::time::Instant;

use aspi_k_vt::{Palette, Terminal};

fn main() {
    let palette = Palette::one_dark();
    let mut term = Terminal::new(120, 40, 10_000);

    let line = b"\x1b[32muser@host\x1b[0m:\x1b[34m~/projects/aspi-k\x1b[0m$ cargo test --workspace --locked\r\n";
    let mut chunk = Vec::with_capacity(line.len() * 200);
    for _ in 0..200 {
        chunk.extend_from_slice(line);
    }

    let target = 32 * 1024 * 1024;
    let mut fed = 0usize;
    let start = Instant::now();
    while fed < target {
        term.feed(&chunk);
        fed += chunk.len();
    }
    let elapsed = start.elapsed();
    let mib = fed as f64 / (1024.0 * 1024.0);
    println!(
        "feed:     {mib:.1} MiB in {elapsed:.2?} = {:.1} MiB/s",
        mib / elapsed.as_secs_f64()
    );

    let frames = 100;
    let snap_start = Instant::now();
    for _ in 0..frames {
        let snapshot = term.snapshot(&palette);
        black_box(&snapshot);
    }
    let snap_elapsed = snap_start.elapsed();
    println!(
        "snapshot: {frames} frames in {snap_elapsed:.2?} = {:.2} ms/frame",
        snap_elapsed.as_secs_f64() * 1000.0 / frames as f64
    );

    // Incremental path: one small output line per frame, updating only the rows
    // the emulator marked damaged instead of rebuilding the whole snapshot.
    let mut dirty_snapshot = term.snapshot(&palette);
    let _ = term.take_damage();
    let dirty_start = Instant::now();
    for _ in 0..frames {
        term.feed(b"\r\nok");
        let damage = term.take_damage();
        term.update_snapshot(&palette, &mut dirty_snapshot, &damage);
        black_box(&dirty_snapshot);
    }
    let dirty_elapsed = dirty_start.elapsed();
    println!(
        "dirty snapshot: {frames} frames in {dirty_elapsed:.2?} = {:.2} ms/frame",
        dirty_elapsed.as_secs_f64() * 1000.0 / frames as f64
    );

    // Full-history operations on the capped scrollback left by the feed above.
    println!("scrollback: {} lines", term.history_size());

    let search_start = Instant::now();
    let matches = term.search("cargo test --workspace");
    let search_elapsed = search_start.elapsed();
    black_box(&matches);
    println!(
        "search:   {} matches in {search_elapsed:.2?} = {:.2} ms",
        matches.len(),
        search_elapsed.as_secs_f64() * 1000.0
    );

    let export_start = Instant::now();
    let text = term.scrollback_text();
    let export_elapsed = export_start.elapsed();
    let exported_bytes = text.len();
    black_box(&text);
    println!(
        "export:   {:.1} KiB in {export_elapsed:.2?} = {:.2} ms",
        exported_bytes as f64 / 1024.0,
        export_elapsed.as_secs_f64() * 1000.0
    );

    term.select_all();
    let select_start = Instant::now();
    let selected = term.selection_text().unwrap_or_default();
    let select_elapsed = select_start.elapsed();
    black_box(&selected);
    println!(
        "select all: {:.1} KiB in {select_elapsed:.2?} = {:.2} ms",
        selected.len() as f64 / 1024.0,
        select_elapsed.as_secs_f64() * 1000.0
    );

    // Pasting a large block only wraps it (bracketed paste) or clones it; this
    // measures the UI-side preparation cost for a 1 MiB paste.
    term.feed(b"\x1b[?2004h");
    let paste_payload = "paste-data\n".repeat(1_000_000 / 11);
    let paste_start = Instant::now();
    let wrapped = term.prepare_paste(&paste_payload);
    let paste_elapsed = paste_start.elapsed();
    black_box(&wrapped);
    println!(
        "paste:    {:.1} KiB in {paste_elapsed:.2?} = {:.2} ms",
        wrapped.len() as f64 / 1024.0,
        paste_elapsed.as_secs_f64() * 1000.0
    );
}
