# Roadmap

The authoritative version lives in [`PLAN.md`](PLAN.md) §3 (scope tiers) and §7
(milestones). This file is the short version.

> Pre-alpha. Nothing is installable yet. Dates are deliberately absent — sequence,
> not schedule.

## Now

| Milestone | Goal | Done when |
|---|---|---|
| **A. Launch infra** | Legal, CLA, CI, repo settings | repo is public and contribution-ready — *in progress* |
| **B. Toolchain** | Workspace builds, GPUI pinned | `cargo run` opens a window |
| **C. M0** | PTY echo | `$SHELL` output visible in a GPUI window |

## Next

| Milestone | Goal | Done when |
|---|---|---|
| **D. M1** | Real grid renderer + VT core | `vim`, `tmux`, `htop` usable; **60 fps gate passed** |
| **E. M2** | Tabs, keybindings, selection, search | maintainer daily-drives it |
| **F. M3** | Profiles, themes, config, IME, OSC 133 | a stranger keeps it installed |
| **G. M4** | Splits, palette, packaging | **v0.1.0 released** |

## Later

**P1:** split panes refinements, ligatures, mouse reporting polish.
**P2:** SSH (russh), SFTP, port forwarding, serial, quake mode, tray, auto-update.
**P3 (probably never):** plugin system, cloud sync, sixel/kitty graphics, Windows
parity, accessibility.

## Won't do

- An Electron/Tauri shell.
- A JS plugin runtime.
- Closed-source *client* features. Only the backend is closed.
