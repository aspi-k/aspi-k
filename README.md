<div align="center">

<img src="website/public/banner.png" alt="aspi-k — Native GPU Terminal · Rust + GPUI" width="100%">

**A GPU-accelerated terminal emulator in Rust, built on GPUI.**

Tabs · splits · profiles · themes · workspaces · session persistence — without shipping a browser.

[![Website](https://img.shields.io/badge/website-aspi--k.com-blue.svg)](https://aspi-k.com)
[![CI](https://github.com/aspi-k/aspi-k/actions/workflows/ci.yml/badge.svg)](https://github.com/aspi-k/aspi-k/actions/workflows/ci.yml)
[![License: AGPL-3.0-or-later](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg)](LICENSE)
[![Status: alpha](https://img.shields.io/badge/status-alpha-orange.svg)](#status)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg)](CONTRIBUTING.md)

</div>

---

> ## Status
>
> **Latest release: v0.5.0** — [website](https://aspi-k.com) ·
> [release notes](https://github.com/aspi-k/aspi-k/releases/latest) ·
> [changelog](https://aspi-k.com/changelog/) (Linux/macOS/Windows builds,
> `.deb`, `.AppImage`, `.dmg`, Windows zip/PowerShell installer, shell installer;
> includes one-click GitHub Cloud Sync with review-based selective sync). Alpha software: expect rough edges and
> missing advanced emulator features. Read [`ARCHITECTURE.md`](ARCHITECTURE.md)
> or pick up a [`good first issue`](https://github.com/aspi-k/aspi-k/labels/good%20first%20issue).
> If aspi-k doesn't fit your workflow, the [comparison](https://aspi-k.com/comparison/)
> maps the many mature terminals to different needs.

## Why aspi-k

The terminal landscape is crowded with excellent projects optimized for different
points. aspi-k's niche is a **native GPU desktop terminal with batteries included**:
Rust for the process, PTY and emulation; [GPUI](https://zed.dev) (the UI toolkit
behind Zed) for GPU-painted text; one binary that starts fast without shipping a
browser runtime.

- **Fast.** GPU-painted text, damage-driven repaints, coalesced PTY redraws and an
  event-driven idle loop (measured ~0.3% CPU and ~110 MB RSS on GNOME Wayland).
- **Correct.** A real VT emulator built on `alacritty_terminal`, with snapshot and
  OSC tests, headless `vttest`/`esctest2` conformance checks, a fuzz target and
  archived quality/performance methodology.
- **Batteries included.** Settings UI, command palette, themes/importers, font
  controls, output triggers, workspaces and session restore — without a JavaScript/
  WASM plugin runtime.
- **Yours.** No aspi-k account, no telemetry, no hosted cloud dependency; plain
  `config.toml` plus a settings panel for discoverability, and optional
  review-based sync through your own private GitHub repository.

## What makes aspi-k different

These are built in by default and rare or absent as defaults in other terminals
(see the [comparison matrix](docs/COMPARISON.md#capability-comparison-by-category)):

- **State survives restarts** — restored panes bring back their **colored
  scrollback**, independent **per-pane up-arrow shell history**, cwd, profiles,
  and the **active conda/venv environment** (enabled by default; `conda activate`/venv
  activation runs safely after the new prompt, before startup commands). Named
  **workspaces** auto-save their live state (tabs/splits, cwd, env, per-pane
  history and scrollback) and reopen with it via `default_workspace`. Optional
  **Cloud Sync** with one-click **Sign in with GitHub** (OS keychain OAuth
  tokens, auto-provisioned private `aspi-k-settings` repo) reviews cloud
  workspace/tab/pane changes at startup and before closing, lets you
  tick/untick additions, edits and deletions before applying, merges per-pane
  command history, and checks for concurrent cloud changes before Push.
- **Pointer-targeted panes & solid splits** — wheel/touchpad scrolling affects
  the pane under the cursor (not the focused one); nested split dividers drag
  with correct full-allocation math; pane arrangement presets and auto-saved workspaces included.
- **Automatic checks + rootless in-app updates for `.deb`/system installs** —
  aspi-k checks GitHub Releases every 24h on startup (or on demand from
  Settings → General → About); non-writable installations update to
  `~/.local/aspi-k` without sudo, and the system launcher automatically re-execs
  the newer copy (an `apt` update of equal/newer version takes over again).
- **Integrated remote workspace** — shell, SSH (jump hosts, tunnel retry,
  connection test, recursive tar transfers), serial and raw TCP profiles, plus
  the `buff` remote shell-integration/transfer helper.
- **Modern terminal compatibility** — kitty keyboard protocol, emoji/ZWJ mode
  2027, OSC 66 text sizing, OSC 133 and iTerm2 OSC 1337 features, synchronized output,
  truecolor, hyperlinks, mouse protocols, combining marks preserved.
- **Desktop niceties without Electron** — notifications/triggers/badges, copy
  mode/link hints, smart selection, per-style fonts/symbol maps/minimum contrast,
  follow-system light/dark themes, session logging/export, global hotkey/tray.
- **Focused scope** — English-only; deliberately no plugin runtime, hosted
  account/AI services, or Sixel/Kitty inline graphics. Initial Windows support is available
  (shipped in v0.3.0: build, ConPTY, PowerShell integration, IPC, updater and packaging; see
  [`docs/PLATFORM.md`](docs/PLATFORM.md) for remaining polish). See
  [Not included and known limitations](docs/FEATURES.md#not-included-and-known-limitations).

## At a glance

| I want to… | aspi-k gives you |
|---|---|
| Run shells, SSH, serial or raw TCP sessions | Tabs/splits with shell, SSH (jump hosts, tunnels, connection test), serial and raw TCP profiles |
| Copy output without fighting the mouse | Drag selection, smart double-click/triple-click, keyboard copy mode, link/path hints, PRIMARY selection and middle-click paste |
| Organize lots of work | Tabs, splits, draggable dividers, pane arrangement presets, auto-saved named workspaces, session/window restore, tab colours/positions |
| Keep state across restarts | Workspace/session restore with **colored per-pane scrollback**, independent **per-pane up-arrow shell history**, saved cwd, and default-on **conda/venv reactivation** in restored panes |
| Sync settings between machines | One-click **Sign in with GitHub** auto-creates/uses a private `aspi-k-settings` repo; startup/Pull/Push-conflict review popups let you tick/untick workspace, tab, pane and settings changes (deletions off by default), merge per-pane command history, and review before closing |
| Connect and move files remotely | System `ssh` (honours `~/.ssh/config`/agent), tunnels, recursive tar uploads/downloads, `buff` remote shell helpers |
| Get notified when something happens | Regex output triggers → desktop notification, bell or attention; OSC notifications/badges |
| Work with many servers at once | Broadcast input to all panes in the active tab; independent shell history per pane; startup commands per profile |
| Make it look and read right | Built-in themes + importers, follow OS light/dark, per-style fonts, Nerd Font symbol maps, OpenType features, minimum contrast |
| Use modern terminal apps | Kitty keyboard protocol, emoji/ZWJ clustering mode 2027, OSC 66 text sizing, iTerm2 OSC 1337, truecolor, hyperlinks, mouse protocols |
| Automate it | CLI launch flags, Unix-socket IPC commands, plain `config.toml` hot reload, startup commands, output triggers, `buff` CLI |
| Install and update easily | Linux `.deb`/`.AppImage`/tarball, macOS DMG/tarballs, shell installer, per-user desktop integration, verified self-update; `.deb` installs update via `~/.local/aspi-k` without sudo and the system launcher re-execs the new copy |

## Install

Release builds are produced by `cargo-dist` and published on
[GitHub Releases](https://github.com/aspi-k/aspi-k/releases); the packaging
workflow adds `.deb`, `.AppImage` and `.dmg` assets. Linux needs Vulkan/EGL plus
Wayland or X11 libraries installed by your distribution.

```bash
# Linux x86_64 / macOS arm64 or x86_64 — shell installer
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/aspi-k/aspi-k/releases/latest/download/aspi-k-installer.sh | sh
```

Prefer a package? Download `aspi-k_<version>_amd64.deb`,
`aspi-k-<version>-x86_64.AppImage` or the macOS `.dmg` from
[Releases](https://github.com/aspi-k/aspi-k/releases). Or build from source:

```bash
cargo build --release -p aspi-k
```

**Updating `.deb` installs:** aspi-k checks GitHub Releases once every 24h on
startup (configurable with `auto_update_check`), shows a lightweight tab-strip
chip when an update is available, and has **Check for updates** /
**Install update** in Settings → General → About. Installing verifies SHA-256
and updates a user-local copy at `~/.local/aspi-k` (no sudo); the existing
desktop entry/launcher re-execs the newer binary automatically.
Users on v0.2.1 can update to the latest release in-app (v0.2.1 has the manual
command-palette check; v0.2.2+ adds automatic 24h checks, the Settings → General
→ About button and the tab-strip notice), or install the latest `.deb` manually
if they prefer to update the system package. Windows builds ship as a portable
`.zip` and PowerShell installer; in-app updates stage the replacement binary and
swap it in after the current process exits. Users coming from v0.2.0 must
install v0.2.1+ manually once because 0.2.0's updater predates the fallback.

## Footprint

Measured on the v0.2.1 release binary (Linux x86_64, GNOME Wayland, one idle
shell pane, 4 s warm-up + 10 s window): **~36 MB installed** (~12 MB `.deb` /
~16 MB AppImage compressed), **~110 MB idle RSS**, **~0.3% idle CPU of one
core**, and 134 voluntary context switches in 10 s. See
[`docs/PERFORMANCE.md`](docs/PERFORMANCE.md) for methodology and the headless
benchmark (`~55.7 MiB/s` feed in the 120×40 test).

## How aspi-k compares

aspi-k sits between GPU minimalists and desktop suites: native GPU rendering and
plain `config.toml`, plus desktop features and persistence in one binary without
a JS plugin runtime.

| If you need… | Look at… |
|---|---|
| smallest single-window GPU renderer | Alacritty, foot, Rio |
| deep protocols, multiplexing or scripting | kitty, WezTerm, Ghostty |
| platform-native desktop defaults | Konsole, GNOME Terminal, Windows Terminal, iTerm2, Terminal.app |
| extensible IDE-like terminal with JS plugins | Tabby, Hyper |
| one native GPU terminal with built-in remote profiles, persistent state, modern protocols and rootless updates | **aspi-k** |

The full ranked landscape, RAM/CPU footprint column, per-category capability
matrix and standout capabilities are in [`docs/COMPARISON.md`](docs/COMPARISON.md).

## Documentation

Documentation lives at **[aspi-k.com](https://aspi-k.com)**; the Markdown source is in this repository.

| Document | What it covers |
|---|---|
| [Features & protocols](https://aspi-k.com/features/) | Complete feature & protocol reference, limitations |
| [Comparison](https://aspi-k.com/comparison/) | Landscape, ranked feature map, capability matrix, footprint |
| [Configuration](https://aspi-k.com/configuration/) | `config.toml`, keybindings, files, shell integration, CLI/IPC |
| [Performance](https://aspi-k.com/performance/) | Benchmarks, idle RAM/CPU methodology and measurements |
| [Quality & testing](https://aspi-k.com/quality/) | Test/quality gates, smoke matrix, release verification |
| [Platform & packaging](https://aspi-k.com/platform/) | Linux/macOS platform behavior, packaging, updates |
| [Changelog](https://aspi-k.com/changelog/) | Per-release history and technical change list |
| [Roadmap](https://aspi-k.com/roadmap/) | Scope, milestones and non-goals |
| [Architecture](https://aspi-k.com/architecture/) | Crates, invariants and decision log |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | Setup, checks, commit/PR conventions |

## Development

```bash
scripts/dev.sh                  # cargo run -p aspi-k with isolated ~/.config/aspi-k-dev
ASPI_DEV_COPY_CONFIG=1 scripts/dev.sh   # once: copy config.toml into dev dir

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --release -p aspi-k-vt --example bench

npm --prefix website ci
npm --prefix website run build   # website + docs (see website/README.md)
```

See [`CONTRIBUTING.md`](CONTRIBUTING.md) for setup, house rules and release
mechanics, and [`website/README.md`](website/README.md) for Cloudflare Workers
Builds/Pages, Email Routing and site development. Security issues go to
[`SECURITY.md`](SECURITY.md), never a public issue. Snapshots and screenshots
are welcome.

## License & community

**AGPL-3.0-or-later.** Using aspi-k yourself or at work has no obligations;
forking/modifying requires publishing the fork under AGPL; embedding in a closed
product or closed SaaS needs a commercial license (contact **hello@aspi-k.com**).
See [`LICENSE`](LICENSE), [`CLA.md`](CLA.md), [`GOVERNANCE.md`](GOVERNANCE.md),
[`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) and [`TRADEMARK.md`](TRADEMARK.md).

aspi-k is **not** affiliated with, endorsed by, or derived from Alacritty, kitty,
WezTerm, Ghostty, Rio, foot, Konsole, GNOME Terminal/Console, Windows Terminal,
iTerm2, Terminal.app, Tabby, Hyper, Warp or Zed Industries. GPUI is used under
Apache-2.0; no code from Zed's GPL-3.0 `terminal` crate is used.

---

<div align="center">
<sub>Built with Rust and too much coffee.</sub>
</div>
