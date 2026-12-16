# Roadmap

This file is the authoritative public roadmap.

> Pre-alpha: feature-complete as a local terminal emulator, **not yet installable**.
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

## Now

| Milestone | Goal | Done when |
|---|---|---|
| **M4b. Packaging** | `cargo-dist`, deb/AppImage/dmg, signing/notarisation, **v0.1.0** | a stranger can install and launch it |

## Next

**P1 (polish):** kitty keyboard protocol, OSC 52 clipboard, ligatures, theme
importers for iTerm2/Windows Terminal/base16, `vttest`/`esctest` conformance runner,
dirty-row tracking, Windows testing.

**P2 (remote):** SSH client (system `ssh` first, then `russh`), SFTP file browser,
port forwarding, serial profiles, quake mode / tray / global hotkey, auto-update.

## Later

**P3 (probably never):** plugin system, cloud sync, sixel/kitty graphics,
full Windows parity, accessibility.

## Won't do

- An Electron/Tauri shell.
- A JS plugin runtime.
- Closed-source *client* features. Only the backend is closed.
