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

## Now — post-v0.1.0 priorities

Ordered by day-to-day developer value.

### P0. Stability, performance & polish
- Idle CPU/redraw tuning, large-output throughput, input latency and memory bounds.
- Resize/compositor edge cases, multi-monitor geometry, session/restore reliability.
- Regression coverage from real bugs; keep `fmt`/`clippy`/tests/conformance green.

### P1. SSH / remote workflow depth
- Later optional native SFTP browser/key vault.
- Remote shell integration polish and profile/session restore behavior.

### P1. Developer text workflow
- Audit bash/zsh/fish shell-integration edge cases as users report them.

### P1. Small automation surface
- Keep no embedded Python/JS runtime; document `buff` + CLI IPC as the scripting story.
- Extend IPC only when a concrete workflow needs another command.

### P1. Release & platform hardening
- macOS signing/notarisation once credentials exist (external blocker).
- Package/installer polish and update-channel validation.
- macOS Secure Keyboard Entry and native menu/tray evaluation.
- Wayland/X11 hotkey/tray behavior documentation; Wayland global-hotkey portal evaluation.

### P1. Targeted protocol & conformance work
- More `esctest2`/`vttest` coverage and font/emoji/grapheme fixes driven by real applications; remaining kitty keyboard edge cases (dead keys, compose, keypad).

## Later (P2 candidates)

- Native `russh`/SFTP stack (file browser, transfers, key vault) if system-ssh ergonomics become the bottleneck.
- Scriptable sessions/startup commands, broadcast input, additional tiling layouts.
- Font controls (symbol maps, per-style font families), minimum contrast, automatic light/dark theme switching.
- Bidi/RTL support (large; evaluate demand first).
- OSC 66 text sizing, OSC 22 pointer shape, mode 2027/grapheme clustering, OSC 1337 iTerm2 user vars/badges.
- Triggers/events on output and smart selection/semantic history (open file:line in editor); keep separate from any plugin runtime.
- Session logging and scrollback/export-to-file UI.
- macOS native menu bar, dock progress/badge; Windows port if ever requested (currently skipped).
- Telnet/raw TCP profiles and ZMODEM (Tabby/Hyper niche; low priority).
- Native multiplexer/remote domains (WezTerm-style) — prefer tmux/zellij unless there is strong demand.
- Background images/cursor trails and other purely cosmetic renderer extras (only on demand).

## Explicit non-goals / probably never

- **Sixel, Kitty graphics, iTerm2 inline images, image animation, Unicode image placeholders** — excluded deliberately after review: large complexity, low everyday developer value for aspi-k’s positioning.
- Plugin/JS/Python/WASM runtime.
- Cloud sync, accounts, AI assistant / cloud-first workflows.
- An Electron/Tauri/browser shell.
- Full Windows parity (currently skipped; no release targets/tests).
- Screen-reader browse/navigation of terminal output beyond AccessKit value text (revisit only with concrete demand).
