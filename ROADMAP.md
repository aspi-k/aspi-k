# Roadmap

This file is the authoritative public roadmap. Dates are deliberately absent —
sequence, not schedule.

> **v0.1.0 is released** (tarballs, `.deb`, `.AppImage`, `.dmg`). Current focus is
> stability and dev workflow depth, not new graphics protocols. Sixel/Kitty
> graphics are explicitly out of scope (see “Explicit non-goals” below).

## Done

| Milestone | What shipped |
|---|---|
| **A. Launch infra** | Public repo, AGPL + CLA, CI (fmt, clippy, tests ubuntu+macos, deny, audit, SPDX, CLA) |
| **B. Toolchain** | Rust 1.100.1 pinned, `gpui` 0.3 from crates.io, GPUI confined to `app`/`view` |
| **C. M0** | GPUI window + PTY echo |
| **D. M1** | Grid renderer + VT core on `alacritty_terminal`; 60 fps gate passed |
| **E. M2** | Tabs (drag-reorder), configurable keymap, selection, copy/paste, search, scrollback + scrollbar |
| **F. M3** | Profiles, config + hot reload, 4 themes + kitty/alacritty/iTerm2/Windows Terminal/base16 importers, font fallback, zoom, IME, OSC 0/2/7/8/133/9;4 |
| **G. M4** | Splits (equal rebalancing, draggable dividers), command palette, settings panel (persisted), named layouts + default layout, session restore, multi-window |
| **H. Protocol polish** | OSC 52 clipboard (write + opt-in read), kitty keyboard protocol (flags/events/alternate/associated text), OSC 133 command blocks, headless `vttest` conformance runner + `esctest2` subset in CI, `cargo fuzz` target |
| **I. Dirty-row tracking** | `vt` exposes `alacritty_terminal` damage; snapshot/view incremental updates and shared row cache; bench/perf smoke CI |
| **J. SSH & serial profiles** | System `ssh` profiles + `remote_command`, serial profiles via `serial2`, SSH tunnel profiles (`ssh -N`), profile groups/order, save-profile support |
| **K. CLI, importers & packages** | `--config <PATH>` override, `--help`/`--version`, packaging scripts for `.deb`/`.AppImage`/`.dmg`, desktop/icon integration, maintainer hooks, shell integration scripts |
| **L. UX & efficiency polish** | Adaptive idle polling, command palette/settings/layouts/profiles/keymap editing, search history + regex/whole-word/case toggles, confirmations, theme import/validation, session/window geometry, multi-window restore, visual bell/progress/exit badges, accessibility roles/labels |
| **M. v0.1.0 release** | GitHub Release `v0.1.0` published with Linux/macOS tarballs + checksums, shell installer, `.deb`, `.AppImage`, `.dmg`; packaging workflow dispatchable |
| **N. Post-0.1.0 hardening** | Auto-update (download + SHA-256 verify + atomic replace), global hotkey + Linux StatusNotifierItem tray, `--toggle`/`--new-tab`/`--new-window`/`--send-text` IPC, `buff` helper (`buff ssh` remote shell-integration setup + rc hooks, `buff setup-remote`, `buff transfer` recursive `scp -r`), link/path hints mode (`Ctrl+Shift+H`), mouse protocols 1005/1015/1016, extra kitty functional keys, desktop notifications (OSC 99/777/9), icon coverage across window/tray/deb/AppImage/DMG/desktop, toml 1.2 bump |
| **O. Protocol queries & launch flags** | OSC 4/10/11/12 (+104/110/111/112) colour-query replies from active palette/overrides, XTWINOPS `CSI 14/18 t` size replies, synchronized output DECSET 2026 with 120 ms flush, CLI launch flags `-e/--command`, `-d/--working-directory`, `--profile`, `--title` |
| **P. Shell & clipboard workflow** | Local bash/zsh/fish shell-integration auto-injection with wrappers under `<config-dir>/shell`, PRIMARY selection updates on mouse selection, middle-click PRIMARY paste, `copy_on_select` option/settings toggle, multi-line paste confirmation |
| **Q. Safety, alerts & IPC** | Close confirmation for tabs/panes/windows with running jobs, audible bell option + OS window attention (unfocused), request/reply instance IPC with `--list-tabs`, `--focus-tab`, `--close-tab`, `--close-window` |
| **R. SSH workflow depth** | Profile `jump`/`-J` support across panes/tunnels/tests/transfers, tunnel auto-retry (3×5 s) with status notices, palette SSH connection test diagnostic, recursive/multi-path transfer UI over ssh tar streams |
| **S. Query/capability replies** | DCS tap for XTGETTCAP + DECRQSS, XTWINOPS `CSI 16 t` cell size and `CSI 20/21 t` title/icon reports |
| **T. Tab bar options** | `[tabs]` position top/bottom/hidden, compact mode, active/inactive color overrides, Appearance controls + palette commands |
| **U. Taskbar progress** | Linux Unity `LauncherEntry` D-Bus progress reporting from OSC 9;4 (best effort; no-op on platforms without an API) |
| **V. Copy mode & OSC 133 UX** | Keyboard vi-style copy mode, palette prompt jump + select last command output, anchored command output selection API |
| **W. Desktop integration** | `--install-desktop` / palette action writing per-user `.desktop` entry + hicolor icons 16–1024px and cache refresh |
| **X. Font features** | `[font] features` OpenType overrides (`+ss01`, `-calt`, `tag=N`), font form validation/editing, shaping cache invalidation |
| **Y. Remote shell polish & robustness** | `buff status-remote`/`uninstall-remote`, `ASPI_CONFIG` env propagation, oversized OSC/scrollback robustness tests |
| **Z. Logging & scrollback export** | Per-pane raw session logging toggle + REC tab badge, full scrollback text export prompt/action |
| **AA. Update-check CLI & platform notes** | `--check-updates` live release validation, README platform/update-channel documentation |
| **AB. Conformance/font test expansion** | Expanded esctest2 CI subset (cursor/erase/scroll-region/margins/modes), Unicode ZWJ/flag/combining robustness test, kitty functional-key assertions |
| **AC. OSC 22 pointer shape** | Parsed OSC 22 shape state, GPUI cursor mapping, reset/RIS clearing + tests |
| **AD. P0 baseline (perf/robustness)** | Expanded headless bench (search/export/select/paste), idle poll trim (300 ms backoff, replies only on data), hostile OSC/DCS/APC bounds, scrollback/paste stress tests, `docs/PERFORMANCE.md` + `docs/QUALITY.md` |
| **AE. Event-driven idle wake** | PTY/serial/IPC wake signal (`spawn_reader_with_wake`), 100 ms idle housekeeping timer, wake/generation tests, measured idle CPU/context-switch reduction |
| **AF. GUI/app smoke + command title fix** | Real-app IPC/session smoke script (`packaging/smoke-gui.sh`), headless PTY app smoke (`packaging/smoke-apps.sh`), fixed `-e` command launch default title |
| **AG. P1 package polish** | Added validated AppStream metainfo (`com.aspik.terminal`), install in `.deb`/AppImage, CI `packaging metadata` job, smoke checks for desktop/AppStream metadata |
| **AH. P1 conformance polish** | DECSTR soft reset + DECRQCRA checksum replies; CI now fails on esctest failure summaries; expanded gated esctest2 subset to 124 passing tests |
| **AI. P1 platform evaluation** | Wayland GlobalShortcuts portal hotkey via ashpd + trigger translation tests; X11/macOS fallback retained; `docs/PLATFORM.md` documents Wayland portal and macOS Secure Keyboard Entry/menu/tray/dock evaluation |
| **AJ. P1 kitty keyboard edge cases** | Keypad/media functional keys + legacy aliases, dead-key suppression, compose single/multi-codepoint handling, tests; documented GPUI keypad-prefix limitation |
| **AK. P1 scroll-region cursor movement** | DECSTBM margin tracking and xterm-compatible CUU/CUD/CNL/CPL clamping; unit test; expanded gated esctest2 CI subset to 158 passing tests |

## Now — reassessed plan after rows O–AC

Rows O–AC shipped the post-release protocol, SSH, shell, clipboard, tabs,
copy-mode, font, desktop install, logging/export, update-check, conformance and
OSC 22 batches. Remaining work is consolidation: finish the measured quality
baseline, then only two targeted P1 tracks.

### P0. Quality baseline (active priority)
- **Performance**: measure and reduce idle CPU/redraw cost, large-output
  throughput, input latency, startup memory and large-scrollback cost; keep
  `ASPI_STATS`/perf-smoke numbers recorded and honest.
- **Robustness/smoke matrix**: stress large output/paste/scrollback/selection/
  hints/copy mode; resize/compositor edge cases on Wayland/X11 and multi-monitor;
  session/layout restore across multi-window; exercise real apps (`vim`, `tmux`,
  `htop`, `less`, `fzf`, Neovim); fresh smoke of packages, `--install-desktop`
  and `--check-updates`.
- **Regression coverage**: add a test for every fixed bug; keep
  `fmt`/`clippy`/tests/conformance green.

### P1. Remaining targeted tracks (after P0 baseline)
1. **Release/platform hardening**: AppStream metadata and Wayland portal hotkey
   are done; macOS Secure Keyboard Entry/native menu/tray evaluation is
   documented in `docs/PLATFORM.md` and deferred on GPUI API gaps. macOS
   signing/notarisation remains blocked on external credentials.
2. **Conformance/font polish**: more `esctest2`/`vttest` coverage, font/emoji/
   grapheme edge cases, remaining kitty keyboard edge cases (dead keys, compose,
   keypad); shell-integration edge-case audit stays ongoing.

### Deferred — P2 (do not start until P0/P1 are clear)
- Native `russh`/SFTP browser/key vault (system `ssh` + `buff` cover the core
  workflow; revisit only if that becomes the bottleneck).
- Scriptable sessions/startup commands, broadcast input, additional tiling layouts.
- Font controls: symbol maps, per-style font families, minimum contrast,
  automatic light/dark theme switching, full grapheme/ZWJ emoji clustering.
- Bidi/RTL support (large; demand-driven).
- OSC 66 text sizing, mode 2027/grapheme clustering, OSC 1337 iTerm2 user vars/badges.
- Triggers/events on output and smart selection/semantic history.
- macOS native menu bar/dock badge polish; Windows port if ever requested.
- Telnet/raw TCP profiles, ZMODEM, native multiplexer/remote domains, and
  cosmetic renderer extras (background images/cursor trails).

### Reassessment decisions
- Rows **Y–AC** closed remote shell polish, session logging/export, update-check
  CLI/platform notes, conformance expansion and OSC 22 pointer shapes; the P1
  list is now only release/platform hardening + conformance/font polish.
- **Keep P0 quality baseline first**: no new P2 features until measured perf,
  robustness matrix and install/update smoke are completed.
- **Defer** native SFTP/key vault and niche protocol extensions further; system
  SSH + `buff` remain the supported remote workflow.
- **External blockers**: Apple signing/notarisation credentials; Windows skipped.
- Keep no plugin/JS/Python runtime; CLI IPC + `buff` stay the scripting story.

## Explicit non-goals / probably never

- **Sixel, Kitty graphics, iTerm2 inline images, image animation, Unicode image placeholders** — excluded deliberately after review: large complexity, low everyday developer value for aspi-k’s positioning.
- Plugin/JS/Python/WASM runtime.
- Cloud sync, accounts, AI assistant / cloud-first workflows.
- An Electron/Tauri/browser shell.
- Full Windows parity (currently skipped; no release targets/tests).
- Screen-reader browse/navigation of terminal output beyond AccessKit value text (revisit only with concrete demand).
