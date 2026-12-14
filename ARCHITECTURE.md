# Architecture

How aspi-k is put together, and the rules that keep it that way. This document is
**binding**: see §9 for how it changes. Read it before opening a non-trivial PR.

- [`ROADMAP.md`](ROADMAP.md) — what is being built, in what order, and what is out of scope
- [`CONTRIBUTING.md`](CONTRIBUTING.md) — setup, house rules, PR process
- [`GOVERNANCE.md`](GOVERNANCE.md) — who decides

---

## 1. The pipeline

```
child process ──fd──► pty reader thread ──bytes──►  vt  ──► Terminal { grid, modes }
                                                              │
                                                    dirty row bitset
                                                              │
                                                  coalescing timer (~8 ms)
                                                              ▼
                                               view::TerminalView (GPUI Entity)
                                                              │
                                        prepaint: reshape dirty rows only
                                        paint:    quads + cached shaped glyphs
                                                              ▼
                                                          GPU frame

keystroke ──► keymap ──► escape sequence ──► pty writer ──► child
```

## 2. Crates

| Crate | Responsibility | May depend on GPUI? |
|---|---|---|
| `aspi-k` (`app`) | binary: window, menus, CLI, tray, updater | yes |
| `aspi-k-ui` | tabs, splits, titlebar, palette, settings UI | yes |
| `aspi-k-view` | the terminal `Element`: layout, paint, cursor, selection, IME | yes |
| `aspi-k-vt` | parser glue, grid, scrollback, selection model, terminal modes | **never** |
| `aspi-k-pty` | spawn/write/resize/reap a child on a pty | **never** |
| `aspi-k-config` | serde schema, hot reload, platform dirs | **never** |
| `aspi-k-themes` | colour schemes + importers (Tabby/iTerm/Windows Terminal) | **never** |
| `aspi-k-ssh` | (later) `russh`, known_hosts, agent, sftp, tunnels | **never** |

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

**R5 — the paint path allocates nothing per frame.** Reuse buffers, cache shaped
lines, repaint only dirty rows. Performance regressions here are treated as bugs,
not as "later".

## 4. Dependencies, and why

| Need | Crate | Why this one |
|---|---|---|
| VT parser + grid | `alacritty_terminal` 0.26 | The engine behind Alacritty and Zed. Upstream, from crates.io, pinned by `Cargo.lock`. Zed uses a *fork* of it (`zed-industries/alacritty`); we stay upstream until we need a patch. |
| PTY | `portable-pty` | One API for Unix pty and Windows ConPTY; same as WezTerm |
| UI | `gpui` + `gpui_platform` (0.3, crates.io) | GPU paint, text system, window/event loop. `gpui_platform` supplies the per-OS `application()` entry point |
| Widgets (maybe) | `gpui-component` | Tabs, dock/splits, inputs. Evaluated at M2 |
| Cell widths | `unicode-width`, `unicode-segmentation` | wide CJK = 2 cells, combining marks = 0 |
| Config | `serde`, `toml`, `notify` | hot reload |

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
2. **Accumulate x from the shaped widths** (`x += shaped.width()`), never compute it
   as `col × cell_w`. A run then cannot be drawn before its predecessor's right
   edge, whatever the shaper decides.
3. **Trim trailing blanks before shaping.** A row is mostly padding; painting 80
   space glyphs per row is pure waste. This alone halved cells/frame from 2,862 to
   1,485.
4. Cache keyed by (text, per-run style, font size) — *not* by row index, which would
   return stale glyphs as content scrolls.

Result on the worst case we can construct (colour-heavy output scrolling every row,
108 runs/frame): **~8–10 ms/frame**, over the 60 fps gate, with no custom atlas
(decision D11).

**Escape hatch, unchanged:** if this ever stops being fast enough, replace glyph
painting with our own atlas on a `wgpu`/`blade` surface inside the same `Element`.
That decision is made by measurement, not preference.

### 5.2 Emulation correctness

Use a library parser; spend effort on the modes people actually hit: alternate
screen, `DECCKM`, bracketed paste, mouse reporting (1000/1002/1003/1006), focus
events, SGR (including curly/dotted underline and colon-form params), OSC 7/8/52/133,
and the kitty keyboard protocol.

Gates: `vttest` and iTerm2's `esctest` run against a headless pty in CI, plus manual
smoke tests in `vim`, `tmux`, `htop`, `less`, `fzf`. Reflow-on-resize is deliberately
deferred — it is a known sinkhole.

### 5.3 Input and IME

The terminal view implements GPUI's `EntityInputHandler`. It is the only sane path to
CJK IME, dead keys, and paste. Keybindings live in a user-editable file that maps
chords to escape sequences.

### 5.4 Cell metrics and fonts

A terminal needs a rigid grid; GPUI's text system is built for rich text. Measure the
advance width to derive cell size, fall back per-codepoint for emoji/CJK/powerline,
treat wide chars as 2 cells and combining marks as 0. Ligatures are out of scope
until there is a real shaping pass — they break naive cell painting.

## 6. Invariants and traps

These have all bitten someone already. Do not "clean them up".

| # | Invariant | What breaks |
|---|---|---|
| I1 | **Drop the pty slave fd after spawning.** | The reader never sees EOF; the terminal hangs on exit. Covered by `reader_channel_closes_promptly_on_child_exit`. |
| I2 | **Never `notify()` per byte of pty output.** | UI thread melts under `yes`/`cat bigfile`. Batch and coalesce at ~8 ms. |
| I3 | **Ignore zero-sized resizes.** | `TIOCSWINSZ 0x0` wedges full-screen apps like `vim` and `htop`. |
| I4 | **`vt` holds no I/O and no threads.** | Snapshot tests and fuzzing become impossible. See R2. |
| I5 | **Pasted text and typed text take the same path** through bracketed-paste handling. | Shell injection when an app has requested bracketed paste but we ignore it. |
| I8 | **Window drag starts from a mouse *move*, not from the press.** | On Wayland the compositor wants to be mid-grab; `start_window_move()` called from `on_mouse_down` is ignored. Arm a flag on press, call it on the first move while the button is held (gpui-component's titlebar does this). |
| I9 | **Resize cursors come from `.cursor()` on overlay divs, not `set_cursor_style`.** | `set_cursor_style` only applies to the hovered hitbox; the grid's hitbox is inset and does not cover the border, so the arrow never appears. Edge zones with `.cursor(ResizeLeftRight)` etc. do. |
| I7 | **Never drain the pty channel until empty.** Bound the batch per tick. | A firehose producer (`yes`, `cat bigfile`, a build log) refills faster than you consume, so `drain()` never returns: no resize, no snapshot, no frame — the window freezes while the CPU burns. Bound it and the pty's own buffer provides back-pressure. |
| I6 | **`gpui_platform` needs the `wayland` and `x11` features explicitly.** | They are opt-in, not default. Without them the binary builds, starts, and runs an empty event loop forever — no window, no error, no warning. If the window never appears, check this first. |

## 7. Testing

| Layer | Tool | Notes |
|---|---|---|
| `vt` parsing | `insta` snapshots | Feed a captured byte stream, snapshot the grid as text |
| `vt` conformance | `vttest`, `esctest` | Headless, over a pty, in CI |
| `vt` robustness | `cargo fuzz` | The parser is the only place untrusted bytes enter |
| `pty` | unit tests | Spawn, write, resize, reap, EOF |
| throughput | `criterion`, vtebench-style | `cat 100MB`, `yes`, `htop` scroll |
| paint | manual + frame timing | A headless CI run cannot measure this |

## 8. Decision log

Architectural decisions only. Format: decision, alternative rejected, why.

| # | Decision | Rejected | Why |
|---|---|---|---|
| D1 | Rust + GPUI | Electron/Tauri, egui, iced | Native perf, GPU paint, production-proven UI |
| D2 | `gpui` from **crates.io 0.3**, exact version pinned by `Cargo.lock` | Git rev of `zed-industries/zed` | GPUI was extracted into its own published crate; a Zed commit no longer contains it. Registry + lockfile gives the same reproducibility with a far smaller fetch |
| D3 | GPUI confined to `app`/`ui`/`view` | GPUI everywhere | Keeps the emulator headless-testable (§3 R1) |
| D4 | `vt` is UI-free: bytes in, grid out | Rendering inside the emulator | Only way to fuzz and snapshot-test the hardest component |
| D5 | `alacritty_terminal` 0.26 from crates.io | `avt`, hand-rolled, `wezterm-term` | The crate named `avt` on crates.io is **asciinema's** virtual terminal — an unrelated project. Zed's VT code is a *fork* of `alacritty_terminal` (`zed-industries/alacritty`), not a published crate. Upstream 0.26 is license-clean and lockfile-pinned; switch to the fork only if a feature is missing |
| D6 | `portable-pty` | `nix::pty` + manual ConPTY | One API for Unix and Windows, battle-tested |
| D7 | Shell out to system `ssh` first; `russh` later | `russh` from day one | Weeks saved; native only needed for SFTP UI and tunnels |
| D8 | Rust pinned to `1.100.1`, `Cargo.lock` committed | Follow `stable`, don't commit the lockfile | Local/CI parity; this is a binary, not a library |
| D10 | MSRV declared as `1.100` | A lower MSRV | The resolver downgrades crates to fit the declared MSRV; claiming 1.85 silently pulled stale versions. Lower it only deliberately |
| D9 | Squash-merge only, PR-gated `main` | Direct pushes | Reviewable history; the same rules for everyone |
| D11 | **Stay on GPUI text shaping; no custom glyph atlas yet.** | Own atlas + `wgpu`/`blade` surface | Measured at M1: worst case (colour-heavy output scrolling every row, 108 style runs, 2862 cells/frame) is ~9–11 ms/frame ≈ 90 fps on this machine. Over the 60 fps gate, so the escape hatch in §5.1 is not needed yet. Revisit only if damage tracking does not buy the expected headroom. |
| D12 | Shape cache keyed by (text, weight, style, decorations, colour) | No cache / cache by row index | Shaping costs ~130 µs per run. A colour-heavy frame has ~100 runs; on a static screen every one of them is redundant. Measured 72% hit rate on scrolling output, which is the *worst* case for reuse — an idle prompt is ~100%. |

## 9. Amending this document

Rules R1–R5 and the decision log change only through the process in
[`GOVERNANCE.md`](GOVERNANCE.md) — in practice: an issue, then a PR that edits this
file, merged by the owner. A PR that violates a rule without changing it is closed,
however good the code.
