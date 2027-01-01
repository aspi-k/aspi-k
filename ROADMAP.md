# Roadmap

This file is the authoritative public roadmap. Dates are deliberately absent —
sequence, not schedule.

> **v0.5.0 is released** (Linux/macOS/Windows builds, `.deb`, `.AppImage`, `.dmg`, Windows zip/PowerShell installer, shell installer).
> v0.5.0 delivers review-based Cloud Sync (base snapshot, startup/pre-close
> review popups, selective workspace/tab/pane apply, three-way history merge and
> pre-push conflict review). Feature scope remains frozen; maintenance is bug
> fixes/regression tests only. Sixel/Kitty graphics and the removed items below
> are explicitly out of scope.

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
| **BA. Phase 1 validation record** | Local validation matrix executed/recorded in `docs/QUALITY.md`: tests, packaging/.deb/desktop/update smoke, Wayland+X11 GUI smoke, app PTY conformance, startup/TCP smoke, bench/idle measurements; skipped environment items documented; `smoke-apps.sh` adds vi/nano |
| **BB. v0.2.0 release** | ✅ Tag `v0.2.0` and GitHub Release published; verified tarballs, installer, `.deb`, `.AppImage`, DMGs and per-asset SHA-256 sidecars; live update check up to date; record in `docs/QUALITY.md` |
| **BC. v0.2.1 patch release** | ✅ Scrollback/colors persistence, per-pane history, opt-in conda/venv restore, pointer-targeted scrolling, settings/divider fixes, dev config isolation and user-local update fallback for non-writable `.deb` installs |
| **BD. v0.2.2 patch release** | ✅ Automatic 24h update checks + Settings controls, stateful named layouts (history/scrollback/env), default-on conda/venv restore with migration, maximized-window resize cursor fix |
| **BE. v0.2.3 feature release** | ✅ Auto-saved stateful named workspaces (replaces layouts), per-workspace live state/history/scrollback/env, legacy migration, settings reorder, dependency updates |
| **BF. v0.3.0 Windows release** | ✅ Initial Windows support (ConPTY/PowerShell integration, config paths, IPC, updater, packaging, hotkey/tray/toast/bell/Start Menu shortcut), Windows CI/tests and cross-target clippy |
| **BG. Cloud Sync** | Manual Push/Pull backup to a private GitHub repo (fine-grained PAT in OS keychain), config/profiles + portable workspaces + per-pane shell history with pane IDs preserved, cross-shell history seeding, Check cloud status, local-changes/new-cloud-backup button badges, explicit overwrite confirmations, no auto-sync/merge |
| **BH. One-click GitHub login** | GitHub OAuth Device Flow (public client ID, no backend), OS keychain access + rotating refresh tokens with auto-refresh, automatic private `aspi-k-settings` repo creation/reuse and default-branch detection, auto initial Push/empty cloud and fresh-install Pull, Sign out, Advanced custom repo/PAT fallback |
| **BI. v0.4.0 Cloud Sync release** | ✅ Manual private-GitHub-repo Push/Pull Cloud Sync (config/profiles + portable workspaces preserving pane IDs + per-pane shell history with cross-shell seeding, status badges, overwrite prompts) plus one-click GitHub OAuth login, auto repo provisioning/refresh tokens, Sign out and Advanced PAT fallback |
| **BJ. v0.5.0 review-based Cloud Sync release** | ✅ Local base snapshot, startup/manual/Pull review popup with selective Settings/workspace/tab/pane items, conflicts and off-by-default deletions, tree-level apply with split-pane insertion and shell_env preservation, three-way history merge (live-pane direct materialization), pre-push conflict review + force path/409 conflict handling, pre-close review with restore-deleted, full-restore fresh-device flow |

## Final plan — scope locked after rows O–AZ

Feature scope is **frozen**. Rows O–AZ delivered the post-release protocol, SSH,
shell, tabs, fonts/themes, selection, OSC 1337, triggers, OSC 66, mode 2027,
startup commands, broadcast, layout presets, raw TCP profiles and the automated
P0/P1 baseline. The remaining work is validation and release, not new features.

### Phase 1 — Manual validation matrix (before release)
Record results in PRs/release notes; do not claim unrun checks.
- Real applications on a display: `vim`/`nvim`, `tmux`, `htop`, `less`, `fzf`
  (resize, colors, mouse, copy/paste, bracketed paste, OSC 52/8/133, alternate
  screen).
- Window/compositor: Wayland and X11 where available, multi-monitor, mixed DPI,
  transparency/blur, maximize/fullscreen/minimize, tabs/splits/layout presets,
  multi-window session/layout restore, broadcast indicator.
- Wayland GlobalShortcuts portal consent dialog on GNOME/KDE.
- Measurements: input-to-echo latency after idle, frame time under large output,
  startup RSS/idle CPU with `ASPI_STATS=1` and `ps`; update
  `docs/PERFORMANCE.md`.
- Package/install smoke: actual `.deb` install/run, AppImage run, DMG mount and
  `.app` bundle check where possible; `--install-desktop`, `--check-updates`,
  update asset/checksum path.
- Known documented limitations (no further feature work planned):
  - excluded esctest gaps (`DECLRMM`/`DECSLRM`, DECSCA, DECSCL, reverse-wrap,
    DECBI/DECFI);
  - OSC 66 multi-cell editing/cursor-block semantics approximate;
  - GPUI Linux strips physical `kp_` prefixes;
  - English-only target; macOS AppKit menu/tray/dock/Secure Keyboard Entry not
    implemented.

### Phase 2 — v0.2.0 release
- Freeze features; bump workspace version to `0.2.0`, update CHANGELOG/README/
  ROADMAP.
- Run full CI gates: fmt, clippy, tests Ubuntu+macOS, gated esctest2 (160
  passing tests, fail on failures), vttest, packaging metadata, perf smoke,
  licenses/SPDX, package smoke.
- Tag and publish release; verify GitHub Release assets, checksums, shell
  installer, `.deb`, `.AppImage`, `.dmg`, and live `--check-updates`.
- macOS signing/notarisation remains an external dependency on Apple
  credentials/secrets; if unavailable, ship unsigned and document it.

### Phase 3 — Post-release maintenance
- Bug fixes and regression tests only for the frozen scope.
- Removed/deferred items below stay out unless concrete user demand reopens them
  with a new scope decision.

### Scope decisions — removed from the final plan
- **Bidi/RTL** — English-only target.
- **Native `russh`/SFTP browser/key vault** — system `ssh` + `buff` remain the
  supported remote workflow.
- **Telnet protocol negotiation** — raw TCP profiles retained instead.
- **macOS native menu bar/tray/dock badge/Secure Keyboard Entry** — needs AppKit/
  Carbon bridge unavailable in GPUI 0.3 and untestable locally; documented in
  `docs/PLATFORM.md`.
- **ZMODEM** — use existing transfers or manual `sz`/`rz`.
- **Native multiplexer / remote domains** — use `tmux`/`zellij`/`screen`.
- **Cosmetic extras** (background images, cursor trails, shader effects).
- **Named script-session files** — profiles + `startup_commands` + named layouts
  + layout presets + CLI/IPC cover the workflow.
- **Windows port** — initial support shipped in v0.3.0 (Windows build/ConPTY/
  shell integration, IPC, updater, packaging and hotkey/tray/notification/bell
  helpers; taskbar progress and real-hardware window polish still pending).

## Explicit non-goals / removed from final scope

- **Sixel, Kitty graphics, iTerm2 inline images, image animation, Unicode image placeholders** — excluded deliberately after review: large complexity, low everyday developer value for aspi-k’s positioning.
- Plugin/JS/Python/WASM runtime.
- Hosted aspi-k accounts/cloud service, AI assistant / cloud-first workflows
  (manual backup/sync to a user-owned private GitHub repo is supported).
- An Electron/Tauri/browser shell.
- Full Windows parity (initial Windows support shipped in v0.3.0; taskbar
  progress and real-hardware window/transparency/IME validation remain pending).
- Bidi/RTL reordering (English-only target).
- Native `russh`/SFTP browser/key vault; system `ssh` + `buff` are supported.
- Telnet protocol negotiation (raw TCP profiles are supported instead).
- Native multiplexer/remote domains (use `tmux`/`zellij` inside panes).
- ZMODEM file transfer integration.
- macOS native `NSMenu`/tray/dock badge/Secure Keyboard Entry (GPUI 0.3 API gap; documented in `docs/PLATFORM.md`).
- Background images, cursor trails, shader/cosmetic renderer extras.
- Named script-session file format (profiles, startup commands, layouts and presets cover it).
- Screen-reader browse/navigation of terminal output beyond AccessKit value text (revisit only with concrete demand).
