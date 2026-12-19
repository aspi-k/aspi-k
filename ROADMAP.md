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

## Now — reassessed plan after rows O–AK

Rows O–AK delivered the post-release protocol/SSH/shell/clipboard/tabs/font
batches, the automated P0 quality baseline, package/AppStream polish, Wayland
portal hotkey and the first conformance/input hardening passes. The plan is now:

### P0. Quality baseline — automated portion done; manual matrix remains
Completed:
- Headless benchmark expanded (feed/snapshot/scrollback search/export/select/
  paste); idle path trimmed and made event-driven (measured ~1.3% → ~0.7% idle
  CPU, 28 → 13 context switches/s); methodology in `docs/PERFORMANCE.md`.
- Hostile OSC/DCS/APC bounds, scrollback/paste stress tests, oversized URI/
  command limits, DECRQCRA/DECSTR and scroll-region cursor fixes.
- Smoke tooling: `packaging/smoke.sh` (CLI/desktop/AppStream/.deb),
  `packaging/smoke-gui.sh` (real app IPC/tabs/session restore),
  `packaging/smoke-apps.sh` (installed apps through PTY conformance),
  `--check-updates` live verification; fixed `-e` command launch title.
- CI gates: tests/fmt/clippy, packaging metadata validators, gated esctest2
  (158 passing tests; CI fails on esctest failure summaries), licenses/SPDX.

Remaining manual/environment-bound checks (record per release; not a reason to
block conformance polish):
- Interactive real-app matrix on a real display: `vim`/`nvim`, `tmux`, `htop`,
  `less`, `fzf` (resize, colors, mouse, copy/paste, bracket paste, OSC 52/8/133).
- Compositor/window matrix: Wayland + X11 where available, multi-monitor, mixed
  DPI, transparency/blur, maximize/fullscreen/minimize, multi-window session
  restore; Wayland portal consent dialog on GNOME/KDE.
- Non-headless measurements: input-to-echo latency after idle, frame time under
  large output, startup RSS.
- Fresh-package install/run smoke: actual `.deb` install, AppImage run, DMG mount
  (where tooling/host allows).
- Keep adding a regression test for every fixed bug.

### P1. Remaining targeted tracks
1. **Release/platform hardening — essentially complete**
   - Done: validated AppStream metadata in `.deb`/AppImage + CI packaging
     lint; Wayland GlobalShortcuts portal hotkey; `docs/PLATFORM.md` evaluation
     of macOS Secure Keyboard Entry/native menu/tray/dock (deferred on GPUI API
     gaps).
   - Blocked externally: macOS signing/notarisation credentials.
   - Remaining: release-workflow AppImage/DMG/package verification and manual
     Wayland portal dialog check.
2. **Conformance/font polish — active next track**
   - Further `esctest2`/`vttest` coverage; explicitly decide on remaining
     excluded protocol gaps (left/right margins `DECLRMM`/`DECSLRM`, DECSCA
     selective erase/protection, DECSCL, reverse-wrap edge cases, DECBI/DECFI)
     — implement high-value ones or keep documented exclusions.
   - Font/emoji/grapheme edge cases: variation selectors, skin-tone/flag
     sequences, combining marks over wide glyphs, grapheme width limits;
     document/keep full ZWJ clustering in P2.
   - Shell-integration edge-case audit: bash/zsh/fish wrappers with custom
     rc/login/custom args, existing shell-integration conflicts, remote `buff`
     bootstrap scripts.
   - Kitty keyboard: dead/compose/keypad/media done; remaining limitation is
     GPUI Linux stripping physical `kp_` prefixes (documented); verify on macOS
     and add regression tests for any new mapping.

### Deferred — P2 (start only after the active P1 conformance/font track or on demand)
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
- Rows **AD–AK** closed the **automated** P0 baseline (measured performance/idle
  wake, stress tests, smoke scripts, install-update smoke), P1 package/platform
  items and the first conformance/input fixes. Automated P0 is now marked done;
  what remains in P0 is a manual environment matrix to record per release.
- **Active next track is P1 conformance/font polish.** Release/platform
  hardening has no remaining code work except external macOS signing and
  release-package verification; avoid redoing it.
- Conformance must stay honest: CI already fails on esctest failure summaries;
  any newly added tests must pass or be explicitly excluded and documented.
- **Keep P2 deferred** until conformance/font polish is declared reasonably
  complete or a concrete user demand prioritizes an item.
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
