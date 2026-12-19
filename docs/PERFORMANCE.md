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
feed:      ~36 MiB/s
snapshot:  ~0.10 ms/frame
dirty snapshot: ~0.10 ms/frame
scrollback: 10000 lines
search:    ~10.5 ms (9,939 matches)
export:    ~13 ms (592.4 KiB)
select all: ~10 ms (592.4 KiB)
paste:     ~1.6 ms (976.6 KiB)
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

### Current validation measurement (2026-12-19)

Release build, one shell pane, 4 s warm-up + 10 s window: **4 CPU ticks/10 s
(~0.4% CPU), 133 voluntary context switches/10 s, ~112 MB RSS**. Headless
benchmark: feed ~52 MiB/s, full/dirty snapshot ~0.06 ms/frame, scrollback
search ~10.8 ms, export ~12.3 ms, select-all ~13.9 ms, ~1 MiB paste ~1.3 ms.

### Earlier idle measurement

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
