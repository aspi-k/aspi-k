# Performance baseline

aspi-k keeps performance claims measurable and report-only in CI. Numbers vary
with CPU frequency, load and font setup; compare runs on the same host and record
the environment alongside them.

## Headless emulator benchmark

```bash
cargo run --release -p aspi-k-vt --example bench
```

The benchmark feeds 32 MiB of coloured shell-like output into a 120×40 terminal
with 10,000 lines of scrollback, then measures:

- `feed` — VT parser/emulator throughput (MiB/s).
- `snapshot` — full visible-grid snapshot (`ms/frame`).
- `dirty snapshot` — damage-tracked incremental snapshot (`ms/frame`).
- `scrollback` — capped history line count after the feed.
- `search` — case-insensitive search across full scrollback (matches and total ms).
- `export` — `scrollback_text()` export of full history (KiB and ms).
- `select all` — select-all + `selection_text()` extraction (KiB and ms).
- `paste` — bracketed-paste wrapping/preparation for a ~1 MiB payload (ms).

The `perf smoke` CI job runs this benchmark on `ubuntu-latest` and appends the
output to the job summary. It is report-only: thresholds are avoided because
shared-runner noise is larger than typical regressions.

### Sample local run

Release build on the development host (single run; indicative only):

```text
feed:      32.0 MiB in 575.17ms = 55.7 MiB/s
snapshot:  100 frames in 7.79ms = 0.08 ms/frame
dirty snapshot: 100 frames in 8.15ms = 0.08 ms/frame
scrollback: 10000 lines
search:    9939 matches in 8.34ms = 8.34 ms
export:    592.4 KiB in 9.59ms = 9.59 ms
select all: 592.4 KiB in 8.12ms = 8.12 ms
paste:     976.6 KiB in 1.02ms = 1.02 ms
```

## GUI idle and latency checks

There is no headless display in CI, so measure the interactive app manually:

```bash
# Frame/paint diagnostics (stderr)
ASPI_STATS=1 aspi-k

# Idle CPU and RSS sample (Linux)
pid=$(pgrep -n aspi-k)
ps -o pid,%cpu,%mem,rss,etime -p "$pid"
sleep 30
ps -o pid,%cpu,%mem,rss,etime -p "$pid"

# Wakeup context switches over 30s (optional, if perf is installed)
perf stat -p "$pid" -e context-switches -- sleep 30
```

Current cadence design (in `crates/app/src/main.rs` and `crates/pty/src/lib.rs`):

- Active drain/blink cadence: `8 ms` (~120 Hz), held for `300 ms` after PTY
  output or keyboard input (previously `800 ms`).
- Idle wait is **event-driven**: PTY readers (`spawn_reader_with_wake`), serial
  readers and IPC wake the poll task immediately; otherwise a `100 ms`
  housekeeping timer (10 wakeups/s) runs cursor blink, config mtime checks,
  session persistence and tunnel retries. Previously the poll task woke every
  `40 ms` (25 wakeups/s) even when nothing changed.
- Emulator replies (cursor/device/size queries) are flushed only when bytes were
  drained or a pane closes, avoiding listener lock traffic on idle ticks.
- Session persistence only writes when the encoded session or window geometry
  changed; config hot-reload checks mtime at most once per second.

Measurements to capture for a baseline: idle CPU %, RSS, wakeups/s, output
latency after idle, input-to-echo latency while idle, and frame time under
large output (`cat`/`yes`/`cargo build`).

### Latest validation measurement — v0.2.1 build (2026-12-19)

No new performance measurement has been recorded since this run; the numbers
below remain the latest measured baseline. Release build `aspi-k 0.2.1`,
Linux x86_64 GNOME Wayland, one idle local shell
pane, 4 s warm-up + 10 s sample window: **3 CPU ticks/10 s (~0.3% CPU of one
core), 134 voluntary context switches/10 s, 112,620 KB RSS (~110 MiB)**.
Headless v0.2.1 benchmark: feed 55.7 MiB/s, full/dirty snapshot 0.08 ms/frame,
scrollback 10,000 lines, search 9,939 matches in 8.34 ms, export 592.4 KiB in
9.59 ms, select-all 592.4 KiB in 8.12 ms, ~1 MiB paste in 1.02 ms.

For comparison, an isolated Xvfb software-rendering run of the same v0.2.1
binary (no DRI3/GPU) measured ~2.1% CPU and ~181 MiB RSS — software Vulkan costs
are not representative of a Wayland/GPU desktop session, so the GNOME Wayland
numbers above are the baseline.

### Earlier idle measurement (v0.2.0-era)

Linux development host, release build, one shell pane, 5 s warm-up then 10 s
steady-state window (`/proc/<pid>/stat` ticks at 100 Hz and
`voluntary_ctxt_switches`):

| Build | CPU ticks / 10 s | Steady CPU | Voluntary context switches / 10 s | RSS |
| --- | ---: | ---: | ---: | ---: |
| 300 ms backoff, 40 ms fixed idle poll | 13 | ~1.3% | 281 (28/s) | ~112 MB |
| + event-driven wake, 100 ms idle timeout | 7 | ~0.7% | 132 (13/s) | ~112 MB |

A delayed OSC 2 title update from an otherwise idle shell (`sleep 1; printf
'\033]2;WAKE_OK\007'`) was observed immediately in `ASPI_STATS=1` stderr,
confirming output wakes the idle task.

## Memory expectations

- Scrollback cost is `scrollback_lines × columns × cell_size`; 10,000 lines at
  200 columns is roughly 16 MB.
- Raw OSC payloads are bounded (1.5 MB raw OSC, 4 KB DCS, 1 MB OSC 52), while
  retained state is tightly capped: notification fragments, title/body sizes,
  hyperlink URIs, cwd paths, and OSC 133 command text all have upper bounds.
