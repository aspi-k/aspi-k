# Roadmap

This file is the authoritative public roadmap.

> Pre-alpha: feature-complete as a local terminal emulator. The `v0.1.0` release
> pipeline is wired; the first public build is pending the `v0.1.0` tag.
> Dates are deliberately absent — sequence, not schedule.

## Done

| Milestone | What shipped |
|---|---|
| **A. Launch infra** | Public repo, AGPL + CLA, CI (fmt, clippy, tests ubuntu+macos, deny, audit, SPDX, CLA) |
| **B. Toolchain** | Rust 1.100.1 pinned, `gpui` 0.3 from crates.io, GPUI confined to `app`/`view` |
| **C. M0** | GPUI window + PTY echo |
| **D. M1** | Grid renderer + VT core on `alacritty_terminal`; 60 fps gate passed |
| **E. M2** | Tabs (drag-reorder), configurable keymap, selection, copy/paste, search, scrollback + scrollbar |
| **F. M3** | Profiles, config + hot reload, 4 themes + kitty/alacritty import, font fallback, zoom, IME, OSC 0/2/7/8/133/9;4 |
| **G. M4** | Splits (equal rebalancing, draggable dividers), command palette, settings panel (persisted), named layouts + default layout, session restore, multi-window |
| **H. Protocol polish** | OSC 52 clipboard (write + opt-in read), kitty keyboard protocol (flags/events/alternate/associated text), OSC 133 command blocks, headless `vttest` conformance runner in CI, `cargo fuzz` target |
| **I. Dirty-row tracking** | `vt` exposes `alacritty_terminal` damage; snapshot updates only damaged rows; view reuses prepared runs in a shared row cache; bench reports incremental snapshot; perf smoke job in CI |
| **J. SSH profiles (first slice)** | `ssh = "[user@]host[:port]"` profiles via system `ssh`, optional `remote_command`; profile editor/picker/session restore/save-profile support; extra `args` become ssh options |
| **K. CLI, importers & packages** | `--help`/`--version`, About/version + source link in settings; iTerm2/Windows Terminal/base16 theme importers; `.deb`/`.AppImage`/`.dmg` packaging workflow + notarisation hooks; local packaging scripts |
| **M. Accessibility** | `TerminalView` registers an AccessKit `Role::Terminal` node with visible screen text; tabs, titlebar controls, settings panel/tabs/switches, profile/keybinding buttons, palette, picker and pane menu carry roles, labels and selected/toggled state |
| **L. UX & efficiency polish** | Adaptive idle poll loop (8 ms active → 40 ms idle), session save time-based, strip release binary, ligature toggle (`[font] ligatures`), reopen closed tab, duplicate tab, pane maximize, OSC 133 output extraction + palette copy/scroll actions, visual bell tab indicator, middle-click tab close, quoted profile args, per-window session files under `windows/` with multi-window restore on startup (secondary close removes its file; primary close quits gracefully and saves all windows), keybinding duplicate-chord warnings, persistent custom tab titles (`rename_tab` palette action), multi-window session restore under `windows/`, window opacity/blur settings (`[window] opacity/blur`), right-click tab context menu, monospace font family picker, per-window geometry (size/position/maximized) persisted in session files, palette config reload/open, layout rename/delete actions, live settings-form validation warnings (including theme import parse + hex), window minimize/maximize/fullscreen palette actions, palette preview swatches, scheduled fuzz workflow, Layouts settings page (load/default/rename/delete/save), pane swap actions (`swap_pane_next`/`prev`), pane grow/shrink (`grow_pane`/`shrink_pane`) and `rotate_split`, duplicate profile button, clear scrollback action (`Ctrl+Shift+K`) with OSC 8/133 anchor rebasing, select-all (`Ctrl+Shift+A`), reset terminal + copy visible screen actions, extra VT conformance tests (DECAWM, scroll regions, reflow, DECOM, IRM, alt-screen restore, DECSC/DECRC, HTS tab stops), clickable palette swatches, config export/import prompts, clear-selection action, settings-page palette entries, layouts and profiles export/import with name merge, config load normalization, wide-char wrap + SGR colon/underline + combining-mark conformance tests, SGR underline/strikethrough rendering fix, confirmation dialog for config reset/layout overwrite, open config folder action, DECCKM application cursor keys (SS3 arrows), focus reporting (DECSET 1004), palette copy config/layouts path + open layouts folder, SGR dim/hidden/reset conformance tests, case-sensitive and whole-word search toggles (`Ctrl+I` / `Ctrl+W` in Find), search history (↑/↓), copy current line, session folder/path actions, profile reordering (`profile_order` + Settings ↑/↓), DEC private-mode matrix + wide-glyph integration tests, CLI `--config <path>` override, embedded installable bash/zsh/fish shell-integration scripts, regex search mode (`Ctrl+R` / `[.*]`), serial profiles via `serial2`, SSH port-forward manager (`ssh -N`) + profile groups, full GitHub-release auto-update (download/SHA-256/atomic replace), Unix-socket `--toggle` instance switch, global hotkey + Linux StatusNotifierItem tray, SFTP-style single-file transfer over system `ssh`, `.app` bundle DMG + deb maintainer scripts |

## Now

| Milestone | Goal | Done when |
|---|---|---|
| **M4b. Packaging** | `cargo-dist` (shell installer, Linux/macOS tarballs) **wired**; deb/AppImage/dmg, macOS signing/notarisation, tag **v0.1.0** | a stranger can install and launch it |

## Next

**P1 (polish):** full `esctest` driver adapter, Windows testing.

**P2 (remote):** native `russh` client, SFTP file browser, port forwarding, serial
profiles, quake mode / tray / global hotkey, auto-update.

## Later

**P3 (probably never):** plugin system, cloud sync, sixel/kitty graphics,
full Windows parity, screen-reader navigation of terminal output beyond value text.

## Won't do

- An Electron/Tauri shell.
- A JS plugin runtime.
- Closed-source *client* features. Only the backend is closed.
