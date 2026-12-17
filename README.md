<div align="center">

# aspi-k

**A GPU-accelerated terminal emulator in Rust, built on GPUI.**

Tabs · splits · profiles · themes · layouts — without shipping a browser.

[![CI](https://github.com/aspi-k/aspi-k/actions/workflows/ci.yml/badge.svg)](https://github.com/aspi-k/aspi-k/actions/workflows/ci.yml)
[![License: AGPL-3.0-or-later](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg)](LICENSE)
[![Status: pre-alpha](https://img.shields.io/badge/status-pre--alpha-orange.svg)](#status)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg)](CONTRIBUTING.md)

</div>

---

> ## Status
>
> **Pre-alpha.** Local terminal use is feature-complete — see
> [What works today](#what-works-today). The **v0.1.0** release pipeline is wired
> (`cargo-dist`: GitHub release, shell installer, macOS/Linux tarballs); pushing a
> `v0.1.0` tag publishes the first build. Watch the repo, read
> [`ARCHITECTURE.md`](ARCHITECTURE.md), or pick up a
> [`good first issue`](https://github.com/aspi-k/aspi-k/labels/good%20first%20issue).
>
> Until the first release is published, use
> [Alacritty](https://github.com/alacritty/alacritty),
> [WezTerm](https://wezterm.org), or [Tabby](https://tabby.sh) for your daily driver.

## Why

Tabby is excellent, and it is built on Electron. That costs ~200 MB of RAM before you
open a second tab, a 100 MB download, and a startup that you feel.

The alternative to Electron doesn't have to be a compromise: Rust for the process,
PTY, and emulation; GPUI (the renderer behind [Zed](https://zed.dev)) for GPU-painted
text; and a native binary that starts in milliseconds. That's the whole premise.

**What aspi-k aims to be:**

- **Fast.** 120 Hz-capable painting, no per-frame allocations, coalesced PTY redraws.
- **Correct.** A real VT emulator built on `alacritty_terminal`, with snapshot and
  OSC tests in CI, a headless `vttest` conformance smoke runner, a `cargo fuzz`
  target, and (planned) an `esctest` driver adapter — not "good enough for npm".
- **Batteries included.** Profiles, splits, themes, SSH, SFTP, serial — the things
  you install Tabby for in the first place.
- **Yours.** No account, no telemetry, no cloud dependency, config in a text file.

## What works today

Pre-0.1.0, everything below is implemented and covered by the test suite:

- **Terminal core** — `alacritty_terminal`-backed grid and scrollback, selection
  (including select-all across scrollback), copy/paste, bracketed paste, mouse reporting (1000/1002/1003/1006), cursor shapes
  and blink, search, scrollback with a click/drag scrollbar, font fallback,
  font zoom, IME input, **kitty keyboard protocol** (flags, queries, event types,
  alternate keys, associated text), **OSC 52 clipboard** (writes always; reads
  opt-in via `clipboard_read`), **OSC 133 command blocks** (command text,
  prompt/output anchors, exit code; palette can copy last command/output or
  scroll to output), SGR underline variants (single/double/curly/dotted/dashed)
  and strikethrough rendering, **ligature toggle** (`[font] ligatures`), **visual bell**
  indicator on tabs, clear scrollback with OSC 8/133 anchor rebasing; **AccessKit accessibility** exposing each terminal as
  `Role::Terminal` with its visible screen text, plus roles/labels/state for tabs,
  tab strip, window controls, settings tabs, switches, forms, profile/keybinding
  buttons, command palette, profile picker and pane menu.
  **Damage-driven snapshot/view updates**:
  only rows the emulator marked damaged are re-snapshotted and re-shaped; a shared
  row cache reuses prepared runs for unchanged rows.
- **Tabs & splits** — tabs (new, close, cycle, `Alt+1..9`, drag-reorder, right-click
  menu), splits right/down with equal-size rebalancing and **draggable dividers**,
  pane focus navigation/maximize/swap with neighbours/grow/shrink/rotate split,
  reopen closed tab,
  duplicate tab, middle-click
  tab close, right-click tab menu (Rename / Duplicate / New Tab / Close), rename
  tab (palette, persisted in session/layouts), profile picker for new tabs.
- **Command palette** (`Ctrl+Shift+Space`) — fuzzy launcher for tabs, profiles,
  splits, close pane, themes, settings (including direct General/Profiles/
  Appearance/Layouts/Keys pages), clear selection, layouts (load/set default/rename/delete),
  reload config / open config, layouts or session folders / copy config, layouts or session paths / export / import config, layouts and profiles, copy visible screen or current line
  screen, reset terminal, font
  picker, window minimize/maximize/fullscreen actions.
- **Config & appearance** — `config.toml` with hot reload, four built-in themes,
  hex overrides, theme importers for **kitty `.conf`**, **alacritty `[colors]`**,
  **iTerm2 `.colorschemes`**, **Windows Terminal JSON**, and **base16**,
  configurable keymap with duplicate-chord warnings, profiles (shell or **SSH**
  target + optional remote command, args with shell-style quoting, cwd, env),
  "save current shell as profile" (saves SSH panes as SSH profiles).
- **Settings panel** — tabbed editor (General / Profiles / Appearance / Layouts /
  Keys): theme/font size/family/fallbacks, theme import and colour overrides with
  validation, palette preview swatches, monospace font family picker, profile
  CRUD (shell or SSH target, args, cwd, env, default, duplicate, delete) with
  ↑/↓ profile reordering and Export / Import profiles, saved layouts list
  with Load / Default / Rename / Delete / Save-as / Export / Import, keybinding
  rebind/unbind/reset with conflict warnings, scrollback, default
  profile/layout, clipboard-read / ligatures / window-opacity / window-blur
  controls, live form validation warnings (duplicate profile name, bad
  env/args/ANSI/hex, missing or unparsable theme import, empty font family),
  open config file/folder, export/import configuration to/from a path, reset
  configuration to defaults (confirmed), layout overwrite confirmation, config
  error display; writes through to `config.toml`.
- **Serial profiles** — `serial = "/dev/ttyUSB0"`, `baud = 115200` in a profile
  opens a raw serial console in a tab (default 115200; `baud` clamped on load).
- **SSH port-forward profiles** — `forwards = ["L 8080:localhost:80", "D 1080"]`
  plus `ssh = "user@host"`; palette **Start SSH tunnels: <profile>** runs
  `ssh -N ...` in the background, **Stop SSH tunnels** kills them; tunnel specs
  are validated in the profile editor.
- **Connection groups** — optional `group = "work"` on profiles shown as
  `[work] name` in the profile picker and settings list.
- **Auto-update** — palette **Check for updates (GitHub)** queries the latest
  release and matches the platform asset; **Install update: <tag>** downloads
  the release tarball via `curl`, verifies SHA-256 (release digest or `.sha256`
  sidecar), extracts it and atomically replaces the running binary. Supports
  Linux x86_64 and macOS x86_64/arm64.
- **Global hotkey & tray** — `[window] hotkey = "ctrl+Backquote"` registers an
  OS global hotkey (global-hotkey syntax; Linux X11, macOS) that toggles the
  window; Linux also registers a StatusNotifierItem tray icon whose activation
  toggles the window. Palette **Set global hotkey…** edits the chord.
- **Remote transfers (SFTP-style)** — with an SSH profile focused, palette
  **Remote transfer: download file… / upload file…** copies a single file over
  `ssh` (`cat` streaming) in the background, preserving profile args/port and
  expanding `~` locally and remotely.
- **Shell integration** — installable bash/zsh/fish scripts embedded in the
  binary (Settings → General or palette "Install shell integration scripts")
  emitting OSC 7 + OSC 133 A/B/C/D prompt marks + exit codes.
- **Shell & protocols** — OSC 0/2 titles, **OSC 7** cwd, **OSC 8** hyperlinks
  (underlined, Ctrl+click opens), **OSC 133** prompt marks (jump between prompts
  with `Alt+Shift+Up/Down`, non-zero exit badge on the tab), **OSC 9;4** progress
  badge.
- **Sessions & layouts** — automatic session restore (tabs, split layout, profiles,
  per-pane cwd), **named layouts** saved and loaded from the palette, a selectable
  default layout, multi-window (`Ctrl+Shift+N`; primary uses `session`, each
  secondary window saves to `windows/window-N`, all windows plus their
  size/position/ maximized geometry are restored on next launch where the
  compositor allows it, and closing a secondary window removes its saved layout).
- **Window chrome** — client-side titlebar with drag, double-click maximize/zoom,
  resize from all edges when floating, close button.

**SSH** profiles launch system `ssh` (so `~/.ssh/config`, agents, keys and
known_hosts work) and can run an optional `remote_command` (e.g. `tmux attach`); **not yet:** native `russh`, SFTP, port forwarding, serial
(M5), auto-update, signed/notarised macOS builds, deb/AppImage/dmg packages,
sixel/inline images, full `esctest` driver integration (the `vttest` smoke
runner is wired in CI, and the same runner accepts an `esctest` CLI when
installed), Windows testing.

## Configuration

Config lives at `$XDG_CONFIG_HOME/aspi-k/config.toml` (fallback
`~/.config/aspi-k/config.toml`). Missing fields use defaults; the file is
reloaded when it changes on disk:

```toml
scrollback = 10000
shell = "/bin/zsh"                  # default shell when no profile overrides it
clipboard_read = false              # allow programs to read the clipboard via OSC 52
default_profile = "dev"
default_layout = "work"             # open this named layout at launch
                                    # (omit to restore the last session)

[font]
family = "DejaVu Sans Mono"
size = 14.0
ligatures = true                    # OpenType calt ligatures when the font has them
fallbacks = ["Noto Color Emoji", "Symbols Nerd Font", "DejaVu Sans"]

[window]
opacity = 1.0                       # 0.2..=1.0; < 1 asks the compositor for transparency
blur = false                        # compositor blur behind a translucent window (if supported)

[theme]
name = "one-dark"                   # one-dark | dracula | solarized-dark | gruvbox-dark
# import = "~/schemes/tokyo.conf"   # optional kitty .conf, alacritty [colors],
                                    # iTerm2 .colorschemes, Windows Terminal JSON, or base16

[theme.overrides]
# foreground = "#e6edf5"
# background = "#0b0f14"
# ansi = ["#...", ...]              # 16 colours, ANSI 0-15

[profiles.dev]
shell = "/bin/zsh"
args = ["-l"]
cwd = "~/projects"
env = { EDITOR = "nvim" }

[profiles.prod]
ssh = "deploy@example.com:2222"     # [user@]host[:port] via system ssh
remote_command = "tmux attach"       # optional command run after connecting
args = ["-o", "ServerAliveInterval=30"]  # extra ssh options

[keys]
new_tab = "alt-n"                   # override any action's chord
copy = ""                           # empty string unbinds the action
```

### Key bindings

Defaults (all except `Alt+1..9` and overlay/search editing keys can be remapped in
`[keys]`):

| Action | Default | Action | Default |
|---|---|---|---|
| `new_tab` | `Ctrl+Shift+T` | `close_pane` | `Ctrl+Shift+W` |
| `new_window` | `Ctrl+Shift+N` | `split_right` | `Ctrl+Shift+D` |
| `split_down` | `Ctrl+Shift+E` | `focus_left/right/up/down` | `Ctrl+Shift+arrows` |
| `next_tab` / `prev_tab` | `Ctrl+Tab` / `Ctrl+Shift+Tab` | switch tab | `Alt+1..9` |
| `copy` / `paste` | `Ctrl+Shift+C` / `Ctrl+Shift+V` | `search` | `Ctrl+Shift+F` |
| `profile_picker` | `Ctrl+Shift+P` | `command_palette` | `Ctrl+Shift+Space` |
| `zoom_in` / `zoom_out` / `zoom_reset` | `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | `prompt_up` / `prompt_down` | `Alt+Shift+Up/Down` |
| `settings` | `Ctrl+,` | `reopen_tab` | `Ctrl+Shift+R` |
| `pane_maximize` | `Ctrl+Shift+M` | `clear_scrollback` | `Ctrl+Shift+K` |
| `select_all` | `Ctrl+Shift+A` | | |
| `duplicate_tab` | unbound | `rename_tab` | unbound |

Mouse: drag a tab to reorder · drag a split divider to resize · drag the right-edge
scrollbar · Ctrl+click a hyperlink · right-click a pane for Split/Close/New Tab ·
double-click the titlebar to maximize/zoom.

### Files

Everything is plain text under `$XDG_CONFIG_HOME/aspi-k/`:

- `config.toml` — settings, profiles, keymap
- `session` — primary window layout + geometry, rewritten automatically
- `windows/window-N` — saved layouts + geometry of secondary windows
- `layouts` — named layouts (`layout "name"` followed by `tab (...)` tree lines)

Diagnostics via environment: `ASPI_STATS=1` (frame timings), `ASPI_FONTS=1`
(visible font families), `ASPI_DUMP=1` (grid geometry), `ASPI_RESIZE_TEST=1`,
tray/hotkey registration errors only printed with `ASPI_STATS=1`.

Window styling: `[window] opacity = 0.9`, `blur = true`,
`hotkey = "ctrl+Backquote"` (global toggle; empty/unset disables).

Packaging icons: hicolor PNGs 16–1024px are installed by the deb and inside the
AppImage (root icon + `.DirIcon` + hicolor tree); the DMG builds a real
`aspi-k.app` bundle with a generated `.icns` plus a volume icon. Windows are
tagged with app id `aspi-k` (Wayland/X11 grouping, `StartupWMClass`), X11 windows
embed `packaging/aspi-k-256.png` as their window icon, and the Linux tray exposes
both `IconName=aspi-k` and embedded ARGB `IconPixmap`s (32/64/256px) so it works
even when running from an unpacked tarball.

Packaging: `packaging/build-deb.sh` installs the binary, desktop entry, icons,
docs, shell integration scripts and runs desktop/icon cache hooks via
`postinst`/`postrm`; `packaging/build-dmg.sh` builds a real `aspi-k.app` bundle
(Info.plist + generated icns when `sips`/`iconutil` are available) inside the DMG.

## Shell integration

Run palette **Install shell integration scripts** or Settings → General →
**Install shell integration** to write scripts under
`$XDG_CONFIG_HOME/aspi-k/shell/` (embedded copies also live in `shell/`):

```bash
# ~/.bashrc
source ~/.config/aspi-k/shell/aspi-k.bash

# ~/.zshrc
source ~/.config/aspi-k/shell/aspi-k.zsh

# ~/.config/fish/config.fish (after custom prompt definitions)
source ~/.config/aspi-k/shell/aspi-k.fish
```

They emit OSC 7 cwd reports and OSC 133 prompt/command marks so command capture,
prompt jumping, and exit badges work in each shell.

## Development

```bash
cargo run -p aspi-k
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --release -p aspi-k-vt --example bench   # emulator throughput
cargo run -p aspi-k-vt --example conformance -- --timeout-ms 3000 --allow-running --input '1\r' -- vttest
cd fuzz && cargo +nightly fuzz run vt_feed   # weekly/manual CI workflow in .github/workflows/fuzz.yml
```

## Screenshots

<!-- TODO: replace with real captures with v0.1.0 -->

_Coming with v0.1.0. Local terminal use is feature-complete — tabs, splits, profiles,
themes, settings, session restore, OSC 8/133 — it is just not packaged yet._

## Install

Release builds are produced by `cargo-dist` from a `v*` tag and published on
[GitHub Releases](https://github.com/aspi-k/aspi-k/releases); the `Release
packages` workflow adds `.deb`, `.AppImage` and `.dmg` assets. Linux needs
Vulkan/EGL plus Wayland or X11 libraries installed by your distribution.

CLI flags: `aspi-k --version`, `aspi-k --help`, `aspi-k --config <PATH>` (uses an
alternate `config.toml`; session, layouts and per-window files live beside it),
`aspi-k --toggle` (toggle/minimize the running window via the Unix instance socket,
useful for a compositor-bound shortcut).
Version and source link are also shown in the settings panel (General → About).

```bash
# Linux x86_64 / macOS arm64 or x86_64 (once v0.1.0 is tagged)
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/aspi-k/aspi-k/releases/latest/download/aspi-k-installer.sh | sh
```

Or build from source:

```bash
cargo build --release -p aspi-k
```

## Roadmap

| Milestone | Status |
|---|---|
| Launch infra — legal, CLA, CI | ✅ |
| **M0** — GPUI window + PTY echo | ✅ |
| **M1** — grid renderer + VT core, 60 fps gate | ✅ |
| **M2** — tabs, keybindings, selection, search | ✅ |
| **M3** — profiles, themes, config, IME, OSC 133 | ✅ |
| **M4** — splits, palette, settings, session restore | ✅ |
| **M4b** — packaging + **v0.1.0** | 🚧 release pipeline wired; tag pending |
| **M5** — SSH, SFTP, serial, quake mode | ⬜ |

Full detail, including what is explicitly *out* of scope: [`ARCHITECTURE.md`](ARCHITECTURE.md)
and [`ROADMAP.md`](ROADMAP.md).

## Architecture, in six lines

```
app (windows, tabs, splits, overlays)  →  view (GPUI Element)  →  vt (grid, no GPUI)  ←  pty
        config · themes (no GPUI)          session · layouts · keymap
```

The `vt` crate is a headless, GPUI-free emulator: bytes in, grid out. That makes it
fuzzable, snapshot-testable, and benchmarkable without a GPU — and it means the hard
part of this project is verifiable. See [`ARCHITECTURE.md`](ARCHITECTURE.md) for the
binding rules, invariants, and decision log.

## Contributing

Very welcome, and the project is at the stage where contributions have maximum
leverage.

1. Read [`ARCHITECTURE.md`](ARCHITECTURE.md) — especially the binding rules.
2. Open an issue before writing anything large.
3. Sign the [CLA](CLA.md) — one click, required before merge.

See [`CONTRIBUTING.md`](CONTRIBUTING.md) for setup, house rules, and the commit
convention. Security issues go to [`SECURITY.md`](SECURITY.md), never a public issue.

## License

**AGPL-3.0-or-later.** See [`LICENSE`](LICENSE).

### Why AGPL?

The goal is a real alternative to a closed-source-era Electron app, with the source
always available to the people who run it — including people who run a modified
version as a service. AGPL is the only mainstream license that guarantees that.

Practically, for you:

- **Using aspi-k yourself, at work, in a company:** no obligations. Go ahead.
- **Forking it, modifying it, shipping a fork:** fine, as long as the fork is
  AGPL-licensed and its source is published.
- **Embedding it in a closed product, or offering it as a closed SaaS:** not
  permitted without a commercial license.

Commercial licensing is available — that's what the [CLA](CLA.md) enables. Contact
**hello@aspi-k.com**.

Some crates are published under `MIT OR Apache-2.0` where they are genuinely
reusable; anything containing emulation or rendering logic is AGPL.

## Trademark

The **aspi-k** name and logo are trademarks of the project owner. The AGPL grants no
trademark rights: forks must be renamed and rebranded. See
[`TRADEMARK.md`](TRADEMARK.md).

## Not affiliated with

aspi-k is **not** affiliated with, endorsed by, or derived from
[Tabby](https://tabby.sh), [Alacritty](https://github.com/alacritty/alacritty),
[WezTerm](https://wezterm.org), [Ghostty](https://ghostty.org), or
[Zed Industries](https://zed.dev). Tabby's name and code belong to its authors. GPUI
is used under its Apache-2.0 license. Zed's own `terminal` crate is GPL-3.0 and no
code from it is used here.

---

<div align="center">
<sub>Built with Rust and too much coffee.</sub>
</div>
