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
}
