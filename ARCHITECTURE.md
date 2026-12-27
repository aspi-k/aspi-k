# Architecture

How aspi-k is put together, and the rules that keep it that way. This document is
**binding**: see §9 for how it changes. Read it before opening a non-trivial PR.

- [`ROADMAP.md`](ROADMAP.md) — what is being built, in what order, and what is out of scope
- [`CONTRIBUTING.md`](CONTRIBUTING.md) — setup, house rules, PR process
- [`GOVERNANCE.md`](GOVERNANCE.md) — who decides

---

## 1. The pipeline

```
child process ──fd──► pty reader thread ──chunks──► bounded channel
                                                        │
                                 poll task (8 ms active / 100 ms idle, bounded batch — I7)
                                                        ▼
                                        vt::feed → alacritty_terminal
                                          │  OSC tap beside the emulator:
                                          │  OSC 8 links, 133 prompts/exit,
                                          │  7 cwd, 9;4 progress (anchored, D13)
                                          ▼
                                 Terminal { grid, scrollback, modes }
                                          │  snapshot rebuilt only on change
                                          ▼
                                view::TerminalView (GPUI Element)
                                          │
                    prepaint: measure cell from a 32-cell probe, publish geometry
                    paint:    bg/selection/cursor/link/scrollbar quads + per-run
                              shaped lines from a (text, style, size) cache
                                          │
                                          ▼
                                      GPU frame

keystroke ──► overlays ──► [keys] action keymap (D14) ──► action | encode_key → pty writer
mouse      ──► tab drag · divider drag · scrollbar drag · selection · Ctrl+click link
```

## 2. Crates

| Crate | Responsibility | May depend on GPUI? |
|---|---|---|
| `aspi-k` (`app`) | binary: windows, tabs, splits, chrome, keymap dispatch, palette/settings overlays, session and workspaces | yes |
| `aspi-k-view` | the terminal `Element`: layout, paint, cursor, selection, hyperlinks, scrollbar, IME | yes |
| `aspi-k-vt` | parser glue, grid, scrollback, selection model, search, terminal modes, OSC tap | **never** |
| `aspi-k-pty` | spawn/write/resize/reap a child on a pty | **never** |
| `aspi-k-config` | serde schema, hot reload, theme resolution, default keymap | **never** |
| `aspi-k-themes` | colour schemes, hex parsing, overrides, kitty/alacritty importers | **never** |
| `aspi-k-ssh` | (planned) `russh`, known_hosts, agent, sftp, tunnels; until then SSH profiles launch system `ssh` on the pty (D7) | **never** |

## 3. Binding rules

**R1 — `vt` and `pty` must never depend on GPUI**, directly or transitively. This is
the whole reason the emulator is testable: no display needed for snapshot tests,
fuzzing, or benchmarks. Enforced in review, and in `deny.toml` once the crates exist.

**R2 — `vt` is a pure function of bytes.** `bytes in → grid state out`. No I/O, no
threads, no clock, no globals. If it needs to know something about the outside world,
the caller tells it.

**R3 — no `unsafe` in `vt`, `pty`, `config`, `themes`.** These crates carry
`#![forbid(unsafe_code)]`. `view` may use `unsafe` only with a `// SAFETY:` comment
explaining the invariant, and reviewer sign-off.

**R4 — every dependency is pinned.** Registry crates are pinned exactly by the
committed `Cargo.lock`; anything pulled from git is pinned to a **rev**, never a
branch or a range. Rust itself is pinned in `rust-toolchain.toml`. CI builds with
`--locked`, so an unpinned bump cannot land silently.

**R5 — the paint path must not reshape unchanged text.** Shaped runs are cached
keyed by `(text, style, font)` (D12); the grid snapshot is rebuilt only when the
terminal changes; frame time is measured with `ASPI_STATS=1`. Performance
regressions on this path are treated as bugs, not as "later".

## 4. Dependencies, and why

| Need | Crate | Why this one |
|---|---|---|
| VT parser + grid | `alacritty_terminal` 0.26 | The engine behind Alacritty and Zed. Upstream, from crates.io, pinned by `Cargo.lock`. Zed uses a *fork* of it (`zed-industries/alacritty`); we stay upstream until we need a patch. |
| PTY | `portable-pty` | One API for Unix pty and Windows ConPTY; same as WezTerm |
| UI | `gpui` + `gpui_platform` (0.3, crates.io) | GPU paint, text system, window/event loop. `gpui_platform` supplies the per-OS `application()` entry point |
| Widgets (maybe) | `gpui-component` | Tabs, dock/splits, inputs. Evaluated at M2 |
| Cell widths | `unicode-width`, `unicode-segmentation` | wide CJK = 2 cells, combining marks = 0 |
| Config | `serde`, `toml` | schema + mtime-polled hot reload |

> **GPUI moved.** In 2026 GPUI was extracted from the Zed monorepo into its own crate
> (`zed-industries/gpui`, published as `gpui` 0.3). It is no longer a `crates/gpui`
> member of `zed-industries/zed`. Do not pin it to a Zed commit — that path no longer
> exists.

New dependencies must survive `cargo deny check licenses` (see `deny.toml` for the
allowlist) and be justified in the PR description.

## 5. The hard problems

### 5.1 Painting the grid fast

Measured facts (M1, this machine):

| | |
|---|---|
| Shaping one short run | ~60–130 µs |
| Shaping a full 106-cell row | ~2 ms |
| Cell advance | exactly `cols × cell_w`, delta 0.000 |

Two attempts at the same problem, and why the second one won:

**Per-row shaping** (one shaped line containing every run of the row) removes all
intra-row positioning by construction — the shaper lays the row out contiguously.
It is also *much* slower on scrolling output: a row's text changes every frame, so
the cache hit rate collapses to ~1% and the frame goes to 22–27 ms.

**Per-run shaping** keeps a useful cache (75% hit even on a firehose, ~100% on a
static screen) but needs per-run positions. The rule that makes that safe:

1. **Measure `cell_w` by shaping a 32-cell probe**, never by asking for a glyph's
   advance. Two sources of truth for the same geometry always drift; that drift is
   what made text spread out and then overlap.
2. **Lay runs out on the grid**: each run advances by its **cell width**
   (`cols × cell_w`), never by the shaped width of trimmed text. Trimming trailing
   blanks makes a shaped run narrower than its cells; using that width shifted every
   following run one cell left while the cursor stayed on its grid column — the
   "cursor one cell ahead of the text" bug.
3. **Trim trailing blanks before shaping.** A row is mostly padding; painting 80
   space glyphs per row is pure waste. This alone halved cells/frame from 2,862 to
   1,485.
4. Cache keyed by (text, per-run style, font, size) — *not* by row index, which
   would return stale glyphs as content scrolls.

Result on the worst case we can construct (colour-heavy output scrolling every row,
108 runs/frame): **~8–10 ms/frame**, over the 60 fps gate, with no custom atlas
(decision D11). Headless numbers (`examples/bench.rs`, 120×40): **56.8 MiB/s** feed
through the parser and OSC tap, **0.05 ms** per `snapshot()`. The app now uses
`vt::take_damage()` + `update_snapshot()` and a shared `RowCache` so only damaged
rows are re-snapshotted and re-prepared; `ASPI_STATS` reports rows rebuilt/frame
and the bench example also measures the incremental snapshot path.

**Escape hatch, unchanged:** if this ever stops being fast enough, replace glyph
painting with our own atlas on a `wgpu`/`blade` surface inside the same `Element`.
That decision is made by measurement, not preference.

### 5.2 Emulation correctness

Use a library parser (`alacritty_terminal`); spend effort on the modes people
actually hit: alternate screen, `DECCKM`, bracketed paste, mouse reporting
(1000/1002/1003/1006), focus events, SGR (including curly/dotted underline and
colon-form params).

Implemented beyond the emulator itself (via the `vt` OSC tap, D13): **OSC 7** cwd,
**OSC 8** hyperlinks (spans stored as history-anchored grid lines, resolved to
visible rows for underline/click), **OSC 133** prompt marks, command blocks
(typed command text, output start/end anchors, exit code) and exit code,
**OSC 9;4** progress, **OSC 52** clipboard (own tap with a 1 MiB decoded limit;
writes always handled, reads gated by `clipboard_read`). **Kitty keyboard
protocol** state is parsed by `alacritty_terminal` (`kitty_keyboard: true`); the
app encodes keys from the active `TermMode` flags, including event types and
alternate keys.

Gates: the headless `vttest` smoke runner (`cargo run -p aspi-k-vt --example
conformance`) runs in CI against a real pty; the same runner accepts an `esctest`
CLI when installed (its full driver adapter is still pending). `vt` is covered by
unit tests and snapshot-style assertions plus a `cargo fuzz` target
(`fuzz/fuzz_targets/vt_feed.rs`) and manual smoke tests in `vim`, `tmux`, `htop`,
`less`, `fzf`.

### 5.3 Input and IME

The terminal view implements GPUI's `EntityInputHandler`, used for IME commits.
Printable text is sent from **key events** (immediate — going through the IME
handler made characters arrive one keystroke late); the input handler drops a bare
ASCII character it also receives, so text is sent once (I11). Keymap: `config.toml`
`[keys]` maps **action names** to chords, overriding `config::default_keys()`; bound
chords run through one action dispatcher before terminal encoding, so unbound keys
still reach `encode_key`. `Alt+1..9` and overlay/search editing stay hardcoded.

### 5.4 Cell metrics and fonts

A terminal needs a rigid grid; GPUI's text system is built for rich text. Measure the
advance width to derive cell size, fall back per-codepoint for emoji/CJK/powerline
via GPUI's `Font::fallbacks` (config `[font] fallbacks`, D15), treat wide chars as 2
cells and combining marks as 0. Font zoom multiplies the configured point size.
Ligatures are controlled by `[font] ligatures` (OpenType `calt` via GPUI
`FontFeatures`), default enabled when the font supplies them; per-run shaping
uses grid-width run positions so ligature width stays cell-aligned.

## 6. Invariants and traps

These have all bitten someone already. Do not "clean them up".

| # | Invariant | What breaks |
|---|---|---|
| I1 | **Drop the pty slave fd after spawning.** | The reader never sees EOF; the terminal hangs on exit. Covered by `reader_channel_closes_promptly_on_child_exit`. |
| I2 | **Never `notify()` per byte of pty output.** | UI thread melts under `yes`/`cat bigfile`. Batch and coalesce on the poll tick (8 ms active, backing off to 100 ms when idle). |
| I3 | **Ignore zero-sized resizes.** | `TIOCSWINSZ 0x0` wedges full-screen apps like `vim` and `htop`. |
| I4 | **`vt` holds no I/O and no threads.** | Snapshot tests and fuzzing become impossible. See R2. |
| I5 | **Pasted text and typed text take the same path** through bracketed-paste handling. | Shell injection when an app has requested bracketed paste but we ignore it. |
| I6 | **`gpui_platform` needs the `wayland` and `x11` features explicitly.** | They are opt-in, not default. Without them the binary builds, starts, and runs an empty event loop forever — no window, no error, no warning. If the window never appears, check this first. |
| I7 | **Never drain the pty channel until empty.** Bound the batch per tick. | A firehose producer (`yes`, `cat bigfile`, a build log) refills faster than you consume, so `drain()` never returns: no resize, no snapshot, no frame — the window freezes while the CPU burns. Bound it and the pty's own buffer provides back-pressure. |
| I8 | **Window drag starts from a mouse *move*, not from the press.** | On Wayland the compositor wants to be mid-grab; `start_window_move()` called from `on_mouse_down` is ignored. Arm a flag on press, call it on the first move while the button is held. |
| I9 | **Resize cursors come from `.cursor()` on overlay divs/dividers, not the terminal view's window-edge check.** | `TerminalView` only sets the terminal pointer shape (I-beam/OSC 22) on its hitbox; window-edge resize cursors belong to the floating-window overlay zones and split-divider cursors to the dividers. Comparing pointer coordinates to restore bounds on maximized windows made panes show resize arrows everywhere. |
| I10 | **Grid lines are viewport-relative and shift as scrollback grows.** Stored OSC 8/133 spans use **anchor** lines (`grid line + history_size` at capture) and resolve through current history + display offset (`hyperlink_at`, `jump_to_prompt`). | Underlines/prompts drift upward by one row per line scrolled off. |
| I11 | **One text path.** Key events send printable text; the IME input handler carries commits (multi-char/non-ASCII) and ignores a bare ASCII character it also receives. | Sending from both doubles every key; sending text only through the IME handler delays each character by one keypress. |
| I12 | **Resize zones only for client-side decorations on a floating window** (`!is_maximized() && !is_fullscreen()`). | Maximized/fullscreen content reaches the window edges; invisible resize bands cover the titlebar buttons and swallow clicks while showing the resize cursor. |
| I13 | **Split cell wrappers are flex columns and leaves fill with `flex_1`; every pane syncs its grid each tick; split/close rebalances that direction.** | Percentage sizing collapses panes to black in small windows; only syncing the focused pane leaves others at stale emulator dimensions; closing a pane out of 3 leaves 1/3 + 2/3 instead of halves. |

## 7. Testing

| Layer | Tool | Notes |
|---|---|---|
| `vt` parsing, modes, OSC | unit tests with snapshot-style grid assertions | `cargo test -p aspi-k-vt` — includes OSC 8/133/7/9;4, scroll anchoring, hyperlink/prompt resolution |
| `vt` conformance | `vttest`, `esctest` | headless `vttest` + gated `esctest2` subset run in CI |
| `vt` robustness | `cargo fuzz` | `fuzz/fuzz_targets/vt_feed.rs` feeds the parser; the parser is the only place untrusted bytes enter |
| `pty` | unit tests | spawn, write, resize, reap, EOF |
| split tree | unit tests | split/close rebalancing, `set_ratio`/`leaf_under`, clamping |
| config/themes/session | unit tests | parse, theme resolution + import, keymap resolve, round-trips |
| throughput | example bench | `cargo run --release -p aspi-k-vt --example bench` — reference: 55.7 MiB/s feed, 0.08 ms/snapshot at 120×40; perf smoke job reports numbers in CI |
| paint | manual + `ASPI_STATS=1` | headless CI cannot measure GPU frame cost |

## 8. Decision log

Architectural decisions only. Format: decision, alternative rejected, why.

| # | Decision | Rejected | Why |
|---|---|---|---|
| D1 | Rust + GPUI | Electron/Tauri, egui, iced | Native perf, GPU paint, production-proven UI |
| D2 | `gpui` from **crates.io 0.3**, exact version pinned by `Cargo.lock` | Git rev of `zed-industries/zed` | GPUI was extracted into its own published crate; a Zed commit no longer contains it. Registry + lockfile gives the same reproducibility with a far smaller fetch |
| D3 | GPUI confined to `app` and `view` | GPUI everywhere | Keeps the emulator headless-testable (§3 R1) |
| D4 | `vt` is UI-free: bytes in, grid out | Rendering inside the emulator | Only way to fuzz and snapshot-test the hardest component |
| D5 | `alacritty_terminal` 0.26 from crates.io | `avt`, hand-rolled, `wezterm-term` | The crate named `avt` on crates.io is **asciinema's** virtual terminal — an unrelated project. Zed's VT code is a *fork* of `alacritty_terminal` (`zed-industries/alacritty`), not a published crate. Upstream 0.26 is license-clean and lockfile-pinned; switch to the fork only if a feature is missing |
| D6 | `portable-pty` | `nix::pty` + manual ConPTY | One API for Unix and Windows, battle-tested |
| D7 | Shell out to system `ssh` first; `russh` later | `russh` from day one | Weeks saved; native only needed for SFTP UI and tunnels |
| D8 | Rust pinned to `1.100.1`, `Cargo.lock` committed | Follow `stable`, don't commit the lockfile | Local/CI parity; this is a binary, not a library |
| D10 | MSRV declared as `1.100` | A lower MSRV | The resolver downgrades crates to fit the declared MSRV; claiming 1.85 silently pulled stale versions. Lower it only deliberately |
| D9 | Squash-merge only, PR-gated `main` | Direct pushes | Reviewable history; the same rules for everyone |
| D11 | **Stay on GPUI text shaping; no custom glyph atlas yet.** | Own atlas + `wgpu`/`blade` surface | Measured at M1: worst case (colour-heavy output scrolling every row, 108 style runs, 2862 cells/frame) is ~9–11 ms/frame ≈ 90 fps on this machine. Over the 60 fps gate, so the escape hatch in §5.1 is not needed yet. Revisit only if damage tracking does not buy the expected headroom. |
| D12 | Shape cache keyed by (text, weight, style, decorations, colour) | No cache / cache by row index | Shaping costs ~130 µs per run. A colour-heavy frame has ~100 runs; on a static screen every one of them is redundant. Measured 72% hit rate on scrolling output, which is the *worst* case for reuse — an idle prompt is ~100%. |
| D13 | **Tap OSC beside the emulator inside `vt::feed`**: a small state machine watches the byte stream (batching plain runs into one `advance`) and records OSC 8 hyperlinks, 133 prompts/exit code, 7 cwd and 9;4 progress, using history-anchored grid lines. | Patching/forking `alacritty_terminal` for hyperlink hooks, or parsing OSC in the app from pty chunks | Upstream has no `EventListener` hook for OSC 8/133/7/9;4; a scanner in `vt` stays UI-free, testable, and chunk-boundary safe. Anchors fix the line drift documented in I10. |
| D14 | **Configurable keymap `[keys]`**: action → chord overrides of `config::default_keys()`, dispatched through one action runner before terminal encoding. | Raw escape-sequence keymaps / hardcoded chords | Actions survive layout/binding changes, stay bounded in number, and unbound keys still reach `encode_key`. Defaults cover tabs, splits, focus, clipboard, search, picker, palette, zoom and prompt jumps; `settings` is available unbound. |
| D15 | **Font fallback via GPUI `Font::fallbacks`** from `[font] fallbacks` (default `Noto Color Emoji`, `Symbols Nerd Font`, `DejaVu Sans`). | Custom per-codepoint fallback loop | GPUI's shaper already tries fallback families; passing the list keeps emoji/powerline working without owning a glyph atlas. |
| D16 | **Sessions and named workspaces are plain-text files** (`session`, `workspaces`) sharing one tree grammar; `config.default_workspace` selects a workspace at launch, and each active workspace auto-saves its latest live state (pane IDs/cwd/shell env/tabs) while export/import strips runtime state. Legacy `layouts`/`default_layout` migrate automatically. | JSON/TOML blobs | Human-readable, hand-editable, diff-friendly; same parser/serialiser as session restore (tested round-trips incl. splits, quotes, malformed lines), and named workspaces behave like persistent sessions instead of stale snapshots. |
| D17 | **Client-side window chrome**: resize zones only rendered when decorations are client-side and the window floats; titlebar double-click calls `window.zoom_window()`. | Always-on edge zones / custom hit-testing | Maximized/fullscreen windows fall back to server decorations and content reaches the edges (I12); zones must not cover UI then. |
| D18 | **Split trees rebalance same-direction ratios on split and close; dividers are draggable 4px gutters** using paint-registered global mouse listeners; ratios clamp 8–92%. | Fixed 50/50 splits / percentage layouts | Matches user expectation of equal bands when splitting down/right repeatedly, while letting drags customise and keeping geometry derivable from the pane's layout watcher. |

## 9. Amending this document

Rules R1–R5 and the decision log change only through the process in
[`GOVERNANCE.md`](GOVERNANCE.md) — in practice: an issue, then a PR that edits this
file, merged by the owner. A PR that violates a rule without changing it is closed,
however good the code.
