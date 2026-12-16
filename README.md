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
> **Pre-alpha. There is no installable build yet.** Local terminal use is
> feature-complete — see [What works today](#what-works-today) — and packaging for
> **v0.1.0** is the next step. Watch the repo, read
> [`ARCHITECTURE.md`](ARCHITECTURE.md), or pick up a
> [`good first issue`](https://github.com/aspi-k/aspi-k/labels/good%20first%20issue).
>
> Until v0.1.0 ships, use [Alacritty](https://github.com/alacritty/alacritty),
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
  OSC tests in CI; a headless `vttest`/`esctest` runner is planned before 1.0 —
  not "good enough for npm".
- **Batteries included.** Profiles, splits, themes, SSH, SFTP, serial — the things
  you install Tabby for in the first place.
- **Yours.** No account, no telemetry, no cloud dependency, config in a text file.

## What works today

Pre-0.1.0, everything below is implemented and covered by the test suite:

- **Terminal core** — `alacritty_terminal`-backed grid and scrollback, selection,
  copy/paste, bracketed paste, mouse reporting (1000/1002/1003/1006), cursor shapes
  and blink, search, scrollback with a click/drag scrollbar, font fallback,
  font zoom, IME input.
- **Tabs & splits** — tabs (new, close, cycle, `Alt+1..9`, drag-reorder, right-click
  menu), splits right/down with equal-size rebalancing and **draggable dividers**,
  pane focus navigation, profile picker for new tabs.
- **Command palette** (`Ctrl+Shift+Space`) — fuzzy launcher for tabs, profiles,
  splits, close pane, themes, settings, layouts and window actions.
- **Config & appearance** — `config.toml` with hot reload, four built-in themes,
  hex overrides, kitty `.conf` / alacritty `[colors]` importers, configurable
  keymap, profiles (shell, args, cwd, env), "save current shell as profile".
- **Settings panel** — theme, font size, scrollback, default profile, default
  layout, save-profile, config path; writes through to `config.toml`.
- **Shell & protocols** — OSC 0/2 titles, **OSC 7** cwd, **OSC 8** hyperlinks
  (underlined, Ctrl+click opens), **OSC 133** prompt marks (jump between prompts
  with `Alt+Shift+Up/Down`, non-zero exit badge on the tab), **OSC 9;4** progress
  badge.
- **Sessions & layouts** — automatic session restore (tabs, split layout, profiles,
  per-pane cwd), **named layouts** saved and loaded from the palette, a selectable
  default layout, multi-window (`Ctrl+Shift+N`).
- **Window chrome** — client-side titlebar with drag, double-click maximize/zoom,
  resize from all edges when floating, close button.

**Not yet:** SSH/SFTP/port forwarding/serial (M5), packaging/auto-update (v0.1.0),
kitty keyboard protocol, sixel/inline images, OSC 52 clipboard, a `vttest` /
`esctest` conformance runner, Windows testing.

## Configuration

Config lives at `$XDG_CONFIG_HOME/aspi-k/config.toml` (fallback
`~/.config/aspi-k/config.toml`). Missing fields use defaults; the file is
reloaded when it changes on disk:

```toml
scrollback = 10000
shell = "/bin/zsh"                  # default shell when no profile overrides it
default_profile = "dev"
default_layout = "work"             # open this named layout at launch
                                    # (omit to restore the last session)

[font]
family = "DejaVu Sans Mono"
size = 14.0
fallbacks = ["Noto Color Emoji", "Symbols Nerd Font", "DejaVu Sans"]

[theme]
name = "one-dark"                   # one-dark | dracula | solarized-dark | gruvbox-dark
# import = "~/schemes/tokyo.conf"   # optional kitty .conf or alacritty [colors] file

[theme.overrides]
# foreground = "#e6edf5"
# background = "#0b0f14"
# ansi = ["#...", ...]              # 16 colours, ANSI 0-15

[profiles.dev]
shell = "/bin/zsh"
args = ["-l"]
cwd = "~/projects"
env = { EDITOR = "nvim" }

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
| `settings` | unbound | | |

Mouse: drag a tab to reorder · drag a split divider to resize · drag the right-edge
scrollbar · Ctrl+click a hyperlink · right-click a pane for Split/Close/New Tab ·
double-click the titlebar to maximize/zoom.

### Files

Everything is plain text under `$XDG_CONFIG_HOME/aspi-k/`:

- `config.toml` — settings, profiles, keymap
- `session` — last window layout, rewritten automatically
- `layouts` — named layouts (`layout "name"` followed by `tab (...)` tree lines)

Diagnostics via environment: `ASPI_STATS=1` (frame timings), `ASPI_FONTS=1`
(visible font families), `ASPI_DUMP=1` (grid geometry), `ASPI_RESIZE_TEST=1`.

## Development

```bash
cargo run -p aspi-k
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --release -p aspi-k-vt --example bench   # emulator throughput
```

## Screenshots

<!-- TODO: replace with real captures with v0.1.0 -->

_Coming with v0.1.0. Local terminal use is feature-complete — tabs, splits, profiles,
themes, settings, session restore, OSC 8/133 — it is just not packaged yet._

## Install

Not yet. When it exists:

```bash
# macOS
brew install --cask aspi-k

# Linux
curl -fsSL https://aspi-k.com/install.sh | sh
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
| **M4b** — packaging + **v0.1.0** | 🚧 next |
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
