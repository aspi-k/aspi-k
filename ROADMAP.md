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
| **AL. P1 combining marks preserved** | `StyledCell` carries zero-width chars; combining marks/variation selectors preserved in lines/snapshot/export/OSC 133 text/shaping/accessibility with VT/view tests |
| **AM. P1 shell-integration audit** | Idempotent bash/zsh/fish scripts, zsh real-ZDOTDIR wrapper semantics, XDG-aware remote buff hooks/fish config, bash runtime idempotence + wrapper tests |
| **AN. P1 DECALN semantics** | DECALN homes cursor, clears origin and resets scroll margins; unit test; gated esctest2 subset expanded to 160 passing tests |
| **AO. P2 follow-system themes** | Built-in `one-light`, `[theme] follow_system/light/dark`, window appearance observer live palette switch, palette/Apperance/Theme-form controls, config tests |
| **AP. P2 per-style font families** | `[font] bold_family/italic_family/bold_italic_family`, view per-style family selection + shaping cache keying, Font form fields, config tests |
| **AQ. P2 minimum contrast** | `[font] minimum_contrast`, WCAG contrast enforcement in VT cell styling, config normalize/tests, Font form validation, Appearance summary |
| **AR. P2 symbol maps** | `[font.symbol_map]` range validation/parser, view run segmentation + shaping by symbol family, cache keying, Font form field, tests |
| **AS. P2 smart selection** | Double-click URL/path/email/IP/word smart spans, triple-click line selection, `Terminal::select_range`, tests |
| **AT. P2 OSC 1337 iTerm2** | SetUserVar, SetBadgeFormat (user-var expansion + tab badge), CurrentDir, RequestAttention; bounded state, reset, tests |
| **AU. P2 output triggers** | `[[triggers]]` regex/action/title/body/enabled config, ANSI-stripped stream + cooldown + capture templates, notify/bell/attention dispatch, trigger form/settings/palette, tests |
| **AV. P2 OSC 66 text sizing** | Metadata parse/validation, anchored scaled blocks, base-cell hiding + grid reservation, cursor advance, view scaled/aligned overlay painting, reset/scrollback handling, tests |
| **AW. P2 mode 2027 grapheme clustering** | DECSET 2027 state + streaming UTF-8/grapheme segmentation, cluster cell storage/wide promotion, split-chunk handling, tests (emoji/ZWJ/flags/VS16/combining) |
| **AX. P2 startup commands + broadcast** | Top-level/profile `startup_commands` (OSC 133 prompt/800 ms fallback), Profile form `\n` editing, broadcast input routing (keys/paste/IME/IPC), palette/key/indicator toggle, tests |
| **AY. P2 tiling layout presets** | Columns, Rows, 2-column grid, Main + stack arrangements preserving pane ids/order; palette commands; Main+stack spawns missing pane; split-tree tests |
| **AZ. P2 raw TCP profiles** | `Profile.tcp` host:port, direct TCP pane/connect timeout/reader/write/drain, Profile form + validation/preview/save, tests |

## Now — reassessed plan after rows O–AT

Rows O–AT shipped the post-release protocol/SSH/shell/tabs/font/selection
batches, the automated P0 baseline, package/platform hardening, conformance and
input fixes, and the first selected P2 features (follow-system themes, per-style
fonts, minimum contrast, symbol maps, smart selection, OSC 1337). The plan is
now:

### P0. Quality baseline — automated done; manual validation per release
Completed: expanded perf benchmark, event-driven idle wake (~1.3% → ~0.7% idle
CPU, 28 → 13 context switches/s), hostile OSC/DCS/APC bounds, stress tests,
`docs/PERFORMANCE.md`, smoke scripts (`smoke.sh`, `smoke-gui.sh`,
`smoke-apps.sh`), live `--check-updates`, packaging/AppStream validation, and
hard CI gates (tests, fmt, clippy, 160-test esctest2 subset that fails on
failure summaries, licenses, SPDX).

Remaining manual/environment checks (record per release, not blocking):
- Interactive real-app matrix (`vim`/`nvim`, `tmux`, `htop`, `less`, `fzf`) and
  compositor/multi-monitor/mixed-DPI/transparency checks on Wayland + X11 where
  available.
- Non-headless input-to-echo latency, frame time under large output, startup RSS.
- Fresh install/run smoke: actual `.deb` install, AppImage run, DMG mount;
  Wayland portal consent dialog on GNOME/KDE.
- Add a regression test for every fixed bug.

### P1. Status — planned scope complete; no active implementation track
1. **Release/platform hardening — complete except external blockers**
   - Done: validated AppStream metadata in `.deb`/AppImage + CI packaging lint;
     Wayland GlobalShortcuts portal hotkey; `docs/PLATFORM.md` evaluation of
     macOS Secure Keyboard Entry/native menu/tray/dock.
   - Blocked externally: macOS signing/notarisation credentials.
   - Remaining: release-workflow AppImage/DMG/package verification and manual
     Wayland portal dialog check.
2. **Conformance/font polish — complete for planned scope**
   - Done: DECSTR/DECRQCRA/DECALN, scroll-region cursor clamping, 160-test gated
     esctest2 subset, combining marks/variation selectors preserved through
     snapshots/exports/shaping/accessibility, kitty keypad/media/dead/compose
     keys, shell-integration idempotence/zsh real-ZDOTDIR/remote XDG hooks.
   - Residual VT gaps remain documented and excluded in CI: left/right margins
     (`DECLRMM`/`DECSLRM`), DECSCA selective erase/protection, DECSCL,
     reverse-wrap edge cases, DECBI/DECFI. Implement only with concrete demand.
   - Full grapheme/ZWJ/skin-tone/flag clustering is tracked in P2 below.

### P2. Active backlog — ordered
1. **Output triggers/events** — regex/config triggers on terminal output
   (notify/bell/attention/run action), settings/form validation, tests.
2. **OSC 66 text sizing + mode 2027/grapheme clustering** — including full emoji
   ZWJ/skin-tone/flag clusters (large; split into protocol state + view shape).
3. **Scriptable sessions/startup commands, broadcast input, additional tiling
   layouts**.
4. **Native `russh`/SFTP browser/key vault** — revisit only if system `ssh` +
   `buff` becomes the bottleneck.
5. **Bidi/RTL support** — large; demand-driven.
6. **macOS native menu bar/dock badge polish; Windows port** if requested.
7. **Telnet/raw TCP profiles, ZMODEM, native multiplexer/remote domains, and
   cosmetic renderer extras** (background images/cursor trails).

### Reassessment decisions
- Rows **AD–AT** closed automated P0, P1 release/platform/conformance polish and
  shipped selected P2 font/theme/selection/OSC 1337 features. Automated P0 and
  planned P1 scope are marked complete; what remains in P0 is a manual release
  validation matrix.
- **Active next track is P2, starting with output triggers/events**, then the
  larger OSC 66 / mode 2027 / grapheme-clustering track.
- Residual esctest exclusions and GPUI keypad-prefix limits stay documented and
  CI-gated; no silent expansion.
- **External blockers unchanged**: Apple signing/notarisation credentials;
  Windows skipped. No plugin/JS/Python runtime; CLI IPC + `buff` remain the
  scripting story.

## Explicit non-goals / probably never

- **Sixel, Kitty graphics, iTerm2 inline images, image animation, Unicode image placeholders** — excluded deliberately after review: large complexity, low everyday developer value for aspi-k’s positioning.
- Plugin/JS/Python/WASM runtime.
- Cloud sync, accounts, AI assistant / cloud-first workflows.
- An Electron/Tauri/browser shell.
- Full Windows parity (currently skipped; no release targets/tests).
- Screen-reader browse/navigation of terminal output beyond AccessKit value text (revisit only with concrete demand).
