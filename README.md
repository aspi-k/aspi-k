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
> **v0.2.1 is released** — see [What's new in v0.2.1](#whats-new-in-v021) and the
> [GitHub release](https://github.com/aspi-k/aspi-k/releases/tag/v0.2.1)
> (Linux/macOS tarballs, `.deb`, `.AppImage`, `.dmg`, shell installer).
> The project is still early-stage: expect rough edges and missing advanced
> emulator features. Read [`ARCHITECTURE.md`](ARCHITECTURE.md) or pick up a
> [`good first issue`](https://github.com/aspi-k/aspi-k/labels/good%20first%20issue).
>
> If aspi-k doesn't fit your workflow yet, use whichever of the many mature
> terminals in the [comparison below](#how-aspi-k-compares) fits best.

## Why

The terminal landscape is crowded with excellent projects, each optimizing for a
different point. aspi-k's niche is a **native GPU desktop terminal with batteries
included**: Rust for the process, PTY and emulation; [GPUI](https://zed.dev) (the
UI toolkit behind Zed) for GPU-painted text; and one binary that starts in
milliseconds without shipping a browser runtime.

**What aspi-k aims to be:**

- **Fast.** GPU-painted text, damage-driven repaints, coalesced PTY redraws and a
  low idle cost — no Chromium/Electron baseline.
- **Correct.** A real VT emulator built on `alacritty_terminal`, with snapshot and
  OSC tests in CI, a headless `vttest` smoke runner, an `esctest2` subset in CI, a
  `cargo fuzz` target and a growing conformance matrix.
- **Batteries included.** Tabs, splits and layout presets, profiles (shell/SSH/
  serial/raw TCP), SSH jump hosts/tunnels/connection tests, recursive file
  transfers, output triggers, themes and importers, font controls, layouts and
  session restore, **colored scrollback persistence, per-pane shell history,
  opt-in conda/venv restore**, settings UI, command palette, global hotkey/tray
  and **rootless self-update for `.deb` installs** — without a JavaScript/WASM
  plugin runtime.
- **Yours.** No account, no telemetry, no cloud dependency; plain `config.toml`
  plus a settings panel for discoverability.

## What's new in v0.2.1

Patch release focused on persistence, pane ergonomics, settings usability and
safer updates:

- **Scrollback & shell state survive restarts** — per-pane scrollback is saved
  with its SGR colours and restored above a clean new prompt; bash/zsh/fish
  up-arrow history is preserved on close and each pane now has its own history
  file/session (seeded once from your existing shell history).
- **Optional conda/venv restore** — shell integration reports the active
  environment; enabling `restore_shell_env` (or Settings → General → Restore
  shell environment) re-activates `conda activate <env>` / venv activation in
  restored panes, before startup commands.
- **Pane scrolling & divider fixes** — two-finger/wheel scrolling targets the
  pane under the pointer instead of the focused pane; nested split-divider
  dragging measures the full split allocation correctly; dev runner
  `scripts/dev.sh` keeps `~/.config/aspi-k-dev/` separate from the installed app.
- **Settings overhaul** — the settings panel is larger and responsive, with
  clipped Profile/Layout/Keys/Appearance rows fixed; the Font row now exposes
  clickable **Choose font…** / **Advanced…** controls and a wider working font
  picker.
- **Update fallback for system installs** — `.deb` installs update a user-local
  copy at `~/.local/aspi-k` (no sudo) and the system launcher re-execs it; 0.2.0
  updaters predate this, so install 0.2.1 manually once, then in-app updates work.
- **Testing** — 295 tests across the workspace, plus isolated Xvfb checks for
  settings layouts, font picking, scrollback colour restore, per-pane history,
  conda restore and non-writable update re-exec.

For the complete technical change list see the
[`v0.2.1` changelog](https://github.com/aspi-k/aspi-k/blob/main/CHANGELOG.md#021---2026-12-19).

## What's new in v0.2.0

This release focuses on everyday terminal comfort, reliability and the remote
workflows developers actually use — without turning the app into a browser.

- **Easier text selection & copy/paste** — double-click smartly selects URLs,
  paths, email addresses or words; triple-click selects a line; a keyboard copy
  mode (`Ctrl+Shift+B`) lets you navigate and copy without a mouse.
- **Better tabs, panes & workspaces** — one-click layout presets (columns, rows,
  2-column grid, main + stack), saved layouts/session restore, per-tab session
  logging and scrollback export.
- **Faster typing across panes** — optional broadcast input sends what you type
  to every pane in the current tab (great for updating several servers or
  running the same command in multiple shells), with a clear red indicator.
- **Starting work automatically** — profiles can run startup commands when the
  shell is ready (for example, attach a tmux session or `cd` into a project).
- **Remote connections made easier** — built-in SSH jump-host support, tunnel
  retry, connection testing, recursive uploads/downloads using system `ssh`,
  plus serial and raw TCP connection profiles.
- **Notifications that help** — configurable output triggers can show a desktop
  notification, ring the bell or request window attention when a build finishes,
  an error appears, or any pattern you choose shows up in terminal output.
- **Appearance that fits you** — automatic light/dark switching following the OS,
  five built-in themes, custom fonts for bold/italic text, Nerd Font symbol
  mapping, OpenType feature toggles, and a minimum-contrast option for better
  readability.
- **Modern terminal compatibility** — better emoji/ZWJ handling (mode 2027),
  large/small text blocks (OSC 66), richer iTerm2 compatibility (variables,
  badges and attention requests), improved kitty keyboard support, and fixes
  for combining marks and scroll-region behavior.
- **Lower idle cost & more reliable releases** — idle CPU was roughly halved,
  the test suite grew to 278 tests, Wayland global hotkey support uses the
  standard desktop portal, packages carry AppStream metadata/checksums, and
  update checks now compare version numbers correctly.
- **Clear scope** — v0.2.0 is English-only and deliberately does not include
  bidi/RTL, native SFTP/key vault, Telnet negotiation, ZMODEM, a native
  multiplexer, macOS native menu/tray/dock hooks, inline images or Windows.
  See [What's not included](#not-included-in-v020) below.

For the complete technical change list see the
[`v0.2.0` changelog](https://github.com/aspi-k/aspi-k/blob/main/CHANGELOG.md#020---2026-12-19).

## At a glance

| I want to… | aspi-k gives you |
|---|---|
| Run shells, SSH, serial or raw TCP sessions | Tabs/splits with shell, SSH (jump hosts, tunnels, connection test), serial and raw TCP profiles |
| Copy output without fighting the mouse | Drag selection, smart double-click/triple-click, keyboard copy mode, link/path hints, PRIMARY selection and middle-click paste |
| Organize lots of work | Tabs, splits, draggable dividers, layout presets, named layouts, session/window restore, tab colours/positions |
| Keep state across restarts | Session restore with **colored per-pane scrollback**, independent **per-pane up-arrow shell history**, saved cwd, and opt-in **conda/venv reactivation** in restored panes |
| Connect and move files remotely | System `ssh` (honours `~/.ssh/config`/agent), tunnels, recursive tar uploads/downloads, `buff` remote shell helpers |
| Get notified when something happens | Regex output triggers → desktop notification, bell or attention; OSC notifications/badges |
| Work with many servers at once | Broadcast input to all panes in the active tab; independent shell history per pane; startup commands per profile |
| Make it look and read right | Built-in themes + importers, follow OS light/dark, per-style fonts, Nerd Font symbol maps, OpenType features, minimum contrast |
| Use modern terminal apps | Kitty keyboard protocol, emoji/ZWJ clustering mode 2027, OSC 66 text sizing, iTerm2 OSC 1337, truecolor, hyperlinks, mouse protocols |
| Automate it | CLI launch flags, Unix-socket IPC commands, plain `config.toml` hot reload, startup commands, output triggers, `buff` CLI |
| Install and update easily | Linux `.deb`/`.AppImage`/tarball, macOS DMG/tarballs, shell installer, per-user desktop integration, verified self-update; `.deb` installs update via `~/.local/aspi-k` without sudo and the system launcher re-execs the new copy |

## How aspi-k compares

The comparison below is intentionally broad rather than aimed at any single
project. Terminal emulators evolve quickly and each has a different design goal;
treat this as a map of the landscape, not a scoreboard. Corrections and updates
are welcome.

### The landscape

- **GPU minimalists** — **Alacritty**, **foot**, **Rio**: extremely fast, small and
  config-driven; tabs and splits are usually left to a multiplexer or window
  manager, and remote/connection tooling is not built in.
- **Classic / X11 terminals** — **xterm**, **urxvt**, **st**: decades of maturity,
  tiny footprint and deep configurability; no GPU renderer or modern desktop
  conveniences out of the box.
- **Terminal power tools** — **kitty**, **WezTerm**, **Ghostty**: GPU rendering plus
  tabs/splits and deeper terminal features; kitty has Python "kittens", WezTerm
  offers Lua configuration, multiplexing and SSH/domain integration, and Ghostty
  focuses on native macOS/Linux polish and quick-terminal workflows.
- **Desktop-integrated terminals** — **Konsole**, **GNOME Terminal / Console**,
  **Windows Terminal**, **iTerm2**, **Terminal.app**: deep OS integration and mature
  settings/profiles, usually tied to one platform.
- **Extensible / browser-runtime terminals** — **Tabby**, **Hyper**: rich UIs,
  profiles, plugins and remote tools; the trade-off is an Electron/Chromium
  runtime's memory footprint, bundle size and startup cost.
- **AI/cloud-first terminals** — **Warp**: workflows built around cloud accounts,
  blocks and AI assistance; a different product category.
- **aspi-k** — sits between the GPU minimalists and the desktop suites: native GPU
  rendering and plain `config.toml`, plus desktop features (profiles, SSH/serial,
  tunnels, file transfers, settings panel, command palette, layouts, sessions,
  hotkey/tray, auto-update) in one binary and without a JS plugin runtime.

### Feature map

Legend: ✅ built in · ~ partial, via plugin/external tool/config · ❌ not built in.

Memory and size columns are deliberately **rough estimates** for one typical
window/shell — not benchmarks. They vary widely with platform, theme/fonts,
scrollback, number of tabs, GPU drivers and shared system libraries; use them
only to compare orders of magnitude.

The feature table is ordered roughly best-to-worst for aspi-k’s target use case
(native developer terminal: built-in feature breadth, performance/footprint,
platform breadth and ecosystem maturity). That ordering is opinionated — use the
per-project documentation for exact details and treat it as a starting point,
not an objective score.

| # | Terminal | Stack | Platforms | Rendering | Idle RAM (est.) | Install size (est.) | Tabs & splits | Profiles / remote | Config & settings | Extensibility |
|---|---|---|---|---|---|---|---|---|---|---|
| **1** | **aspi-k v0.2.1** | Rust + GPUI (wgpu) | Linux, macOS | GPU (Vulkan/Metal) | ~80–150 MB | ~25–40 MB | ✅ tabs + splits + layout presets | ✅ shell, SSH (jump/tunnels), serial, raw TCP; recursive ssh transfers | `config.toml` hot reload + full settings panel | ❌ no plugin runtime (CLI/IPC + startup commands + triggers + `buff` helper) |
| **2** | WezTerm | Rust + OpenGL | Linux, macOS, Windows | GPU (OpenGL) | ~80–200 MB | ~50–120 MB | ✅ tabs + splits | SSH/domains incl. mux; serial domain | Lua config + command palette | ✅ Lua |
| **3** | kitty | C + Python + OpenGL | Linux, macOS | GPU (OpenGL) | ~60–150 MB | ~30–70 MB | ✅ tabs + splits | profiles/sessions; SSH via `kitten ssh` | text config + themes kitten | ✅ Python kittens |
| **4** | Ghostty | Zig + Metal/OpenGL | Linux, macOS | GPU (Metal/OpenGL) | ~50–120 MB | ~30–70 MB | ✅ tabs + splits | shell + shell integration | text config + native UI pieces | ❌ no plugin runtime |
| **5** | iTerm2 | Swift/Obj-C + Metal | macOS | GPU (Metal) | ~100–250 MB | ~80–160 MB | ✅ tabs + splits | profiles; SSH integration | GUI settings | ✅ Python API |
| **6** | Windows Terminal | C++ / WinUI | Windows | GPU (DirectWrite/DX) | ~100–250 MB | ~50–120 MB | ✅ tabs + splits | profiles; SSH via command-line profiles | GUI settings + JSON | ~ fragments/extensions |
| **7** | Konsole | C++ / Qt | Linux | CPU/Qt painting | ~80–180 MB | ~20–60 MB (+ Qt/KDE libs) | ✅ tabs + splits | profiles; SSH via plugins | GUI settings + profiles | ~ plugins/scripts |
| **8** | GNOME Terminal | C / GTK (VTE) | Linux | CPU/GTK | ~80–180 MB | ~15–40 MB (+ GTK libs) | tabs only | shell profiles | GUI settings + dconf | ❌ |
| **9** | Tabby | TypeScript / Electron | Linux, macOS, Windows | Electron/Chromium | ~300–900 MB | ~150–350 MB | ✅ tabs + splits | SSH, SFTP, serial, telnet | GUI settings + YAML | ✅ JS plugins |
| **10** | Hyper | TypeScript / Electron | Linux, macOS, Windows | Electron/Chromium | ~250–600 MB | ~150–300 MB | ~ tabs/splits | via plugins | JS config | ✅ JS plugins |
| **11** | Alacritty | Rust + OpenGL | Linux, macOS, Windows, BSD | GPU (OpenGL) | ~30–70 MB | ~15–30 MB | ❌ external multiplexer | shell via config/CLI | text config only | ❌ |
| **12** | Rio | Rust + WebGPU | Linux, macOS, Windows | GPU (WebGPU) | ~50–120 MB | ~20–50 MB | ~ tabs/splits (version-dependent) | shell only | TOML config | ❌ |
| **13** | foot | C + Wayland | Linux (Wayland) | CPU (Wayland) | ~10–30 MB | ~1–3 MB | ❌ server/client only | shell only | INI config | ❌ |
| **14** | Terminal.app | Swift/Obj-C | macOS | CPU/AppKit | ~30–80 MB | ~5–15 MB | tabs only | shell profiles | GUI settings | ❌ |
| **15** | xterm | C / X11 | Linux, macOS (XQuartz), BSD | CPU (X11/Xft) | ~5–20 MB | ~2–5 MB | ❌ multiple windows | shell only | X resources / CLI | ❌ |

`aspi-k`'s own numbers are order-of-magnitude targets from development builds;
package sizes differ from unpacked sizes (the `.deb` is much smaller compressed
than the installed binary + assets).

### Capability comparison by category

The table above covers the big-picture positioning; this one highlights the
v0.2.1 capabilities where aspi-k differentiates. It groups peers by category
rather than scoring every terminal individually — use the individual project
docs for exact current details.

| Capability | **aspi-k v0.2.1** | GPU minimalists (Alacritty, foot, Rio) | Power tools (kitty, WezTerm, Ghostty) | Desktop terminals (Konsole, GNOME Terminal, iTerm2, Terminal.app) | Electron terminals (Tabby, Hyper) |
|---|---|---|---|---|---|
| Tabs, splits, layout presets, saved layouts | ✅ built in | ❌ usually via tmux/WM | ✅ tabs/splits; presets vary | ✅/~ tabs/splits; presets vary | ✅ tabs/splits |
| Shell, SSH, serial and raw TCP profiles | ✅ all built in | ❌ shell/CLI only | ~ shell/SSH/domains; serial in WezTerm | ~ shell/SSH; serial varies | ✅ shell/SSH/serial/telnet (Tabby) |
| SSH jump hosts, tunnel retry, connection test, recursive file transfers | ✅ built in via system ssh | ❌ | ~ SSH/domains; not all built in | ~ via SSH config/CLI/plugins | ✅ built in (Tabby) |
| Smart double-click/triple-click selection, keyboard copy mode, link hints | ✅ | ❌/~ basic selection | ~ selection; copy modes vary | ~ selection | ~ basic selection |
| Output triggers (notification/bell/attention), desktop notifications, badges | ✅ regex triggers + OSC notifications/badges | ❌/~ terminal OSC only | ~ notifications; triggers vary | ~ notifications; iTerm2 has triggers | ~ notifications/plugins |
| Theme/font controls: follow OS light/dark, per-style families, Nerd Font symbol maps, OpenType features, minimum contrast | ✅ all built in | ~ basic theme/font config | ✅ extensive theme/font config | ✅/~ GUI/custom config | ✅/~ GUI/config |
| Kitty keyboard, emoji/ZWJ mode 2027, OSC 66 text sizing, iTerm2 OSC 1337 | ✅ (mode 2027 opt-in; OSC 66 multi-cell editing approximate) | ❌ often minimal | ✅ kitty; ~ WezTerm/Ghostty | ❌/~ varies | ❌/~ varies |
| **Colored scrollback persistence across restarts** | ✅ built in (`persist_scrollback`; safe SGR colors, 2 MiB/pane cap) | ❌ usually lost on close | ~ varies by app/session tools; not pane-local colored restore by default | ~ some restore sessions/output; varies | ~ plugins/session tools |
| **Independent per-pane shell history** | ✅ each pane has its own bash/zsh file or fish session, restored with the pane | ❌ shared shell history | ~ via shell config/tmux sessions | ❌/~ shared shell history | ~ per-profile/plugin |
| **Restore active conda/venv environment** | ✅ opt-in: restored pane re-runs `conda activate` / venv activation after prompt | ❌ manual shell config | ~ manual shell/tmux startup commands | ~ manual shell config | ~ manual/plugin |
| **Rootless self-update for system/.deb installs** | ✅ updates to `~/.local/aspi-k`; system launcher re-execs newer copy without sudo | ❌ package manager only | ~ varies by install/script | ❌ package manager/Sparkle | ✅ built-in updater |
| Scripting/automation without a plugin runtime | ✅ `config.toml`, CLI/IPC, startup commands, broadcast, triggers, `buff` | ~ config/CLI | ✅ config/Lua/kittens (plugin/runtime features) | ~ config/CLI/AppleScript/Python (iTerm2) | ✅ JS plugins |
| No embedded browser runtime / small native binary | ✅ | ✅ | ✅ | ✅/~ | ❌ Electron/Chromium |

Legend: ✅ built in · ~ partial/via external tool/config/plugin · ❌ not built in.
This matrix is a rough guide as of v0.2.1 and reflects each project's default
distribution; plugins and external tools can close many gaps for other terminals.

### v0.2.1 standouts

These v0.2.1 features are built in — and are rare or absent as defaults in the
other terminals above:

- **Colored scrollback that survives a full app restart** — output is saved per
  pane as safe SGR text (owner-only, capped) and restored above a clean prompt
  without re-running commands. Shell history alone doesn’t preserve rendered
  terminal output; this does.
- **Independent per-pane shell history** — four panes in one tab keep four
  separate bash/zsh history files (or fish history sessions), keyed by stable
  pane IDs and restored with the session instead of mixing into one shared
  `~/.bash_history`.
- **Opt-in conda/venv restore** — shell integration reports the active
  environment; restored panes safely re-activate `conda activate <env>` or a
  venv after the prompt appears, before profile startup commands.
- **Rootless in-app updates for `.deb`/system installs** — a package-managed
  binary under `/usr/bin` can update to `~/.local/aspi-k` without sudo/apt, and
  the existing desktop entry/launcher automatically re-execs the newer copy
  (while a newer `apt` package takes over again). Most terminals either require
  sudo/package-manager updates or only support self-update for user-local
  installs.

### Choosing between them

- Want the smallest, fastest single-terminal renderer? **Alacritty**, **foot** or
  **Rio** are great fits; pair them with tmux/zellij for tabs and splits.
- Want deep terminal protocols, multiplexing or scripting? **kitty**, **WezTerm**
  or **Ghostty** are the closest peers.
- Want native OS integration and platform defaults? **Konsole**, **GNOME
  Terminal**, **Windows Terminal**, **iTerm2** or **Terminal.app**.
- Want an extensible IDE-like terminal with JS plugins? **Tabby** or **Hyper**.
- Want one native GPU binary that already includes profiles, SSH/serial, settings
  UI, layouts, session restore, command palette, hotkey/tray and auto-update?
  That is the niche **aspi-k** targets.

No terminal wins everywhere; aspi-k deliberately does **not** implement a
plugin/JS runtime, cloud sync, AI assistant, or sixel/kitty inline graphics
(explicitly excluded as a non-goal), and the macOS builds are not notarised yet.
See [Roadmap](#roadmap) for the current priorities.

## Detailed feature & protocol reference

This section is the technical reference for power users and terminal
application developers. The plain-language overview is above; full release
details are in [`CHANGELOG.md`](CHANGELOG.md).

The current tree implements the following and covers it with the test suite
(v0.2.1):

- **Terminal core** — `alacritty_terminal`-backed grid and scrollback, selection
  (including select-all across scrollback, double-click smart selection of
  URLs/paths/emails/words and triple-click line selection), copy/paste,
  bracketed paste, mouse reporting (1000/1002/1003/1005/1006/1015/1016), cursor shapes
  and blink, **desktop notifications** (OSC 99 chunks/base64, OSC 777, OSC 9),
  search, scrollback with a click/drag scrollbar, font fallback,
  font zoom, IME input, **kitty keyboard protocol** (flags, queries, event types,
  alternate keys, associated text, keypad/media functional keys, compose/
  dead-key text handling), combining marks/variation selectors preserved in
  snapshots, shaping and exports, **OSC 52 clipboard** (writes always; reads
  opt-in via `clipboard_read`), **OSC 1337 iTerm2 integration** (SetUserVar,
  SetBadgeFormat with `\(session.userVar.NAME)` expansion, CurrentDir and
  RequestAttention), **OSC 133 command blocks** (command text,
  prompt/output anchors, exit code; palette can copy last command/output or
  scroll to output), SGR underline variants (single/double/curly/dotted/dashed)
  and strikethrough rendering, **ligature toggle** (`[font] ligatures`), **visual bell**
  indicator on tabs, clear scrollback with OSC 8/133 anchor rebasing; **AccessKit accessibility** exposing each terminal as
  `Role::Terminal` with its visible screen text, plus roles/labels/state for tabs,
  tab strip, window controls, settings tabs, switches, forms, profile/keybinding
  buttons, command palette, profile picker and pane menu.
  **Tiling layout presets**: palette commands arrange existing panes into equal
  Columns, Rows, a 2-column grid, or Main + stack (spawns a second pane when
  needed). **Scriptable startup + broadcast**: top-level/per-profile `startup_commands`
  sent once the shell integrates a prompt (OSC 133) or after an 800 ms fallback;
  session-only **broadcast input** mode routes keyboard/paste/IME to every pane
  in the active tab, toggled via palette/`toggle_broadcast` key/clickable
  `BROADCAST` tab-strip indicator. **Output triggers**: regex `[[triggers]]` matched against ANSI-stripped
  terminal output (bounded per-pane line stream, 2 s per-trigger cooldown) with
  `notify`/`bell`/`attention` actions and `$0`..`$9` capture interpolation;
  editable from Settings → General or palette, with regex/form validation.
  **Mode 2027 grapheme clustering**: when enabled via `CSI ?2027h`, prints are
  segmented into Unicode grapheme clusters (emoji skin tones, ZWJ families,
  regional-indicator flags, keycaps, combining marks/variation selectors) stored
  as one cell + zero-width cluster and shaped together; UTF-8 splits across
  chunks are handled, and mode resets on RIS/DECSTR. **OSC 66 text sizing**: parses `s`/`w`/`n`/`d`/`v`/`h` metadata, reserves
  scaled cells (blocks up to `s*w` by `s`), advances the cursor, and paints
  aligned scaled overlays (base cells hidden; multi-cell editing semantics are
  approximate). **Protocol replies**: OSC 4/10/11/12/104/110/111/112 colour queries answer
  using the active palette/overrides; XTWINOPS `CSI 14/16/18/20/21 t`
  size/cell/title queries answer from layout metrics and title state; XTGETTCAP
  (`DCS + q`) reports terminfo caps (`TN`, `Co`, `RGB`, SGR caps) and DECRQSS
  (`DCS $ q`) reports SGR/cursor style or failure; **synchronized output**
  (DECSET 2026) coalesces repaints while an application is drawing a frame
  (120 ms safety flush).
  **OpenType feature overrides** (`[font] features`: `+tag`, `-tag`, `tag=N`; e.g.
  stylistic sets/contextual alternates), optional per-style font families
  (`bold_family`, `italic_family`, `bold_italic_family`), and WCAG
  **minimum contrast** (`[font] minimum_contrast`, 1.0 off..=21.0), and
  kitty-style **symbol maps** (`[font.symbol_map]` Unicode ranges → families),
  editable in the font form with validation.
  **Damage-driven snapshot/view updates**:
  only rows the emulator marked damaged are re-snapshotted and re-shaped; a shared
  row cache reuses prepared runs for unchanged rows.
- **Raw TCP profiles** — `[profiles.NAME] tcp = "host:port"` connects directly
  over TCP with the same pane, logging, triggers, broadcast and session restore
  behavior as shell/SSH/serial profiles; Profile form validates target/exclusivity.
- **Tabs & splits** — tabs (new, close, cycle, `Alt+1..9`, drag-reorder, right-click
  menu), splits right/down with equal-size rebalancing and **draggable dividers**
  (span-aware drag math for nested layouts), pointer-targeted wheel/touchpad
  scrolling so an unfocused pane scrolls under the cursor,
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
- **Config & appearance** — `config.toml` with hot reload, five built-in themes
  (incl. `one-light`), optional follow-system light/dark switching, hex
  overrides, theme importers for **kitty `.conf`**, **alacritty `[colors]`**,
  **iTerm2 `.colorschemes`**, **Windows Terminal JSON**, and **base16**,
  configurable keymap with duplicate-chord warnings, profiles (shell, **SSH**
  target + optional remote command, or **serial** device/baud, plus args with
  shell-style quoting, cwd, env, forwarding specs and groups),
  "save current shell as profile" (captures shell, SSH target or serial device).
- **Settings panel** — tabbed editor (General / Profiles / Appearance / Layouts /
  Keys): theme/font size/family/fallbacks, follow-system theme toggle, theme
  import and colour overrides with validation, palette preview swatches,
  monospace font family picker, minimum contrast, symbol maps, OpenType
  features, per-style bold/italic families, output triggers editor, profile CRUD
  (shell, SSH target, serial device/baud, raw TCP target, forwards, jump host,
  group, args, cwd, env, startup commands, default, duplicate, delete) with ↑/↓
  profile reordering and Export / Import profiles, saved layouts list with Load /
  Default / Rename / Delete / Save-as / Export / Import, keybinding
  rebind/unbind/reset with conflict warnings, scrollback, default
  profile/layout, clipboard-read / ligatures / copy-on-select / audible-bell /
  persist-scrollback / restore-shell-env / separate-pane-history /
  window-opacity / window-blur controls, live form validation warnings, open
  config file/folder, export/import config, reset to defaults, copy-on-select /
  audible-bell / persistence / shell-env / pane-history toggles and tab bar
  position/compact/colour controls; writes through to `config.toml`.
- **Serial profiles** — `serial = "/dev/ttyUSB0"`, `baud = 115200` in a profile
  opens a raw serial console in a tab (default 115200; `baud` clamped on load).
- **Scrollback persistence & per-pane shell history** — with
  `persist_scrollback = true` (default), each pane’s full scrollback (scrollback
  + screen, resolved colors/bold/italic/underlines stored as safe SGR, 2 MiB cap)
  is written owner-only under `<config>/scrollback/<pane-id>` on graceful exit
  and restored above a clean screen on session restore (never re-executed);
  `clear_scrollback` clears the saved file too. With `separate_pane_history =
  true` (default), bash/zsh panes get independent `<config>/history/<pane-id>.*_history`
  files (seeded once from `~/.bash_history`/`~/.zsh_history`, owner-only) and
  fish gets per-pane history sessions; restored panes reuse their stable IDs.
  Local shells get a graceful `exit` on close and bash flushes history each
  prompt via `history -a`. Both toggles are in Settings → General.
- **Session logging & scrollback export** — palette **Start/Stop session logging**
  writes raw pane output to `<config-dir>/logs/aspi-k-<timestamp>-<pid>.log` (tab
  shows a `REC` badge); **Export scrollback to file…** writes the full
  scrollback + visible screen text to a chosen path.
- **Clipboard & selection** — mouse selection updates the PRIMARY selection on
  Linux and can optionally copy to the regular clipboard (`copy_on_select`);
  middle-click pastes PRIMARY (falling back to clipboard). Multi-line pastes show
  a confirmation dialog before sending.
- **Safety & alerts** — closing a tab/pane/window with a running job asks for
  confirmation; bells set the visual tab indicator and request OS window
  attention when unfocused, with optional audible bell (`audible_bell`).
- **Keyboard copy mode** — `Ctrl+Shift+B` or palette **Keyboard copy mode**:
  vi-style `h/j/k/l`, arrows, `0`/`$`, `g`/`G`, `w`/`b`, `v` re-anchor,
  `y`/Enter copy, `q` keep selection, `Esc` clear.
- **Link/path hints** — `Ctrl+Shift+H` or palette **Open link/path hints** overlays
  letter labels on visible OSC 8 links, URLs (`http(s)://`, `file://`, `www.`)
  and existing local paths; type the label to open it, Backspace edits, Esc
  cancels.
- **`buff` helper CLI** — aspi-k doubles as a water-buffalo-style helper
  (`buff` symlink, or `aspi-k buff`):
  - `buff ssh [--no-remote-setup] [ssh-options] [user@]host [command]` first
    installs shell-integration scripts + rc source hooks on the remote host
    (best-effort key-auth-only `BatchMode=yes`, cached per destination), then
    runs system `ssh`. SSH profiles spawned by aspi-k go through this helper.
  - `buff setup-remote [ssh-options] [user@]host` forces remote setup.
  - `buff transfer [scp-options] <source>... <destination>` wraps `scp -r` for
    recursive directories and multi-file transfers.
- **CLI automation IPC** — `--new-tab [PROFILE]`, `--new-window`,
  `--send-text <TEXT>`, `--toggle`, `--list-tabs`, `--focus-tab <N>`,
  `--close-tab [N]` and `--close-window` talk to the running instance over the
  Unix socket; useful for compositor shortcuts, scripts and launchers.
- **SSH port-forward profiles** — `forwards = ["L 8080:localhost:80", "D 1080"]`
  plus `ssh = "user@host"`, optional `jump = "bastion"`; palette **Start SSH
  tunnels: <profile>** runs `ssh -N ...` in the background, **Stop SSH tunnels**
  kills them, exited tunnels retry up to 3 times with a 5 s delay; **Test SSH
  connection: <profile>** runs a `BatchMode=yes` `ssh ... true` probe and reports
  the result in the notice banner.
- **Connection groups** — optional `group = "work"` on profiles shown as
  `[work] name` in the profile picker and settings list.
- **Auto-update** — palette **Check for updates (GitHub)** queries the latest
  release and matches the platform asset; **Install update: <tag>** downloads
  the release tarball via `curl`, verifies SHA-256 (release digest or `.sha256`
  sidecar), extracts it and installs the binary. User-writable installs (shell
  installer/tarball/AppImage) are replaced in place; non-writable installs
  (`.deb` under `/usr/bin`, read-only mounts) update a user-local copy at
  `~/.local/aspi-k/bin/aspi-k` with a `VERSION` marker (plus a
  `~/.local/bin/aspi-k` symlink when available), and the next launch of
  `/usr/bin/aspi-k` re-execs the newer user-local copy automatically. System
  package metadata (desktop entry, AppStream, apt database) stays with the
  installed package until `apt` is updated; 0.2.0's updater predates this
  fallback, so users coming from 0.2.0 must install 0.2.1 manually once, after
  which in-app updates use the fallback. Supports Linux x86_64 and macOS
  x86_64/arm64.
- **Global hotkey & tray** — `[window] hotkey = "ctrl+Backquote"` registers an
  OS global hotkey (global-hotkey syntax; Linux X11, macOS) that toggles the
  window; Linux also registers a StatusNotifierItem tray icon whose activation
  toggles the window. Palette **Set global hotkey…** edits the chord.
- **Remote transfers (SFTP-style)** — with an SSH profile focused, palette
  **Remote transfer: download file… / upload file…** runs in the background over
  `ssh`: single files stream via `cat`; directories and multiple local paths
  (quote paths with spaces) stream as tar archives — uploads extract into the
  remote directory, remote directories download/extract into the local directory.
  Preserves profile args/port/jump and expands `~` locally and remotely.
- **Shell integration** — installable bash/zsh/fish scripts embedded in the
  binary (Settings → General or palette "Install shell integration scripts")
  emitting OSC 7 + OSC 133 A/B/C/D prompt marks + exit codes. They also apply
  per-pane `HISTFILE`/fish history sessions when requested and report active
  `CONDA_DEFAULT_ENV`/`VIRTUAL_ENV` via OSC 1337 `SetUserVar=aspi_shell_env` for
  opt-in restored-pane activation (`restore_shell_env`).
- **Shell & protocols** — OSC 0/2 titles, **OSC 7** cwd, **OSC 8** hyperlinks
  (underlined, Ctrl+click opens), **OSC 133** prompt marks (jump between prompts
  with `Alt+Shift+Up/Down` or palette prompt actions, select/copy last command
  output, non-zero exit badge on the tab), **OSC 9;4** progress
  badge plus Linux taskbar/dock progress via Unity `LauncherEntry` D-Bus signals
  (best effort on docks that support it); **OSC 22** mouse pointer shape maps to
  GPUI cursors.
- **Sessions & layouts** — automatic session restore (tabs, split layout, profiles,
  per-pane cwd, optionally colored scrollback history and active conda/venv
  environment), **named layouts** saved and loaded from the palette, a selectable
  default layout, multi-window (`Ctrl+Shift+N`; primary uses `session`, each
  secondary window saves to `windows/window-N`, all windows plus their
  size/position/ maximized geometry are restored on next launch where the
  compositor allows it, and closing a secondary window removes its saved layout).
- **Window chrome** — client-side titlebar with drag, double-click maximize/zoom,
  resize from all edges when floating, close button.

**SSH** profiles launch system `ssh` (so `~/.ssh/config`, agents, keys and
known_hosts work) and can run an optional `remote_command` (e.g. `tmux attach`);
port forwarding uses background `ssh -N` and remote file copy streams over `ssh`.
Serial profiles open `/dev/tty*`/COM-style devices directly.

### Not included in v0.2.0

- Native `russh`/SFTP file browser/key vault — use system `ssh` + `buff` (already
  supports `~/.ssh/config`, agents, jump hosts, tunnels and transfers).
- Telnet protocol negotiation — raw TCP profiles are supported instead.
- Bidi/RTL text reordering — aspi-k is targeting English.
- ZMODEM transfer integration — use `buff transfer`/`scp`/`rsync` or run `sz`/`rz`
  manually inside a terminal.
- Native multiplexer/remote session domains — use `tmux`/`zellij`/`screen`.
- macOS native menu bar/tray/dock badge/Secure Keyboard Entry — documented in
  [`docs/PLATFORM.md`](docs/PLATFORM.md); GPUI 0.3 lacks these AppKit hooks.
- Windows support/installers.
- Inline graphics (Sixel/Kitty/iTerm2), plugin runtimes, cloud sync, AI/accounts.

Known technical limitations: the CI `esctest2` suite is a gated 160-test subset
(not the full suite); OSC 66 multi-cell editing/cursor-block semantics are
approximate; GPUI on Linux strips physical keypad `kp_` prefixes; emoji/ZWJ
clustering requires mode 2027; signed/notarised macOS builds require Apple
credentials (current DMGs are unsigned).

## Configuration

Config lives at `$XDG_CONFIG_HOME/aspi-k/config.toml` (fallback
`~/.config/aspi-k/config.toml`); `ASPI_CONFIG=<path>` or `--config <path>` can
override it. Missing fields use defaults; the file is reloaded when it changes
on disk:

```toml
scrollback = 10000
shell = "/bin/zsh"                  # default shell when no profile overrides it
clipboard_read = false              # allow programs to read the clipboard via OSC 52
copy_on_select = false              # also copy mouse selections to the regular clipboard
audible_bell = false                # system bell in addition to the visual tab indicator
persist_scrollback = true           # save/restore terminal output history with colours
restore_shell_env = false           # restore active conda/venv env in restored panes (opt-in)
separate_pane_history = true        # each pane gets its own shell up-arrow history file
default_profile = "dev"
default_layout = "work"             # open this named layout at launch
                                    # (omit to restore the last session)

[font]
family = "DejaVu Sans Mono"
size = 14.0
ligatures = true                    # OpenType calt ligatures when the font has them
fallbacks = ["Noto Color Emoji", "Symbols Nerd Font", "DejaVu Sans"]
# features = ["+ss01", "-calt", "smpl=2"]  # optional OpenType feature overrides
# bold_family = "DejaVu Sans Mono"         # optional per-style family overrides
# italic_family = "DejaVu Sans Mono"
# bold_italic_family = "DejaVu Sans Mono"
minimum_contrast = 1.0              # 1.0 = off; enforce WCAG contrast (1.0..=21.0) for cell fg/bg

[font.symbol_map]
# "U+E0A0-U+E0A3" = "Symbols Nerd Font"   # kitty-style symbol ranges; comma-separate ranges

[window]
opacity = 1.0                       # 0.2..=1.0; < 1 asks the compositor for transparency
blur = false                        # compositor blur behind a translucent window (if supported)

[tabs]
position = "top"                    # top | bottom | hidden
compact = false                     # tighter tab bar padding/width
# active_color = "#313d4f"          # optional #rrggbb overrides
# inactive_color = "#1a2432"

[theme]
name = "one-dark"                   # one-dark | one-light | dracula | solarized-dark | gruvbox-dark
follow_system = false               # true: pick `light`/`dark` from OS appearance
light = "one-light"                 # theme used when follow_system = true and OS is light
dark = "one-dark"                   # theme used when follow_system = true and OS is dark
# import = "~/schemes/tokyo.conf"   # optional kitty .conf, alacritty [colors],
                                    # iTerm2 .colorschemes, Windows Terminal JSON, or base16

[theme.overrides]
# foreground = "#e6edf5"
# background = "#0b0f14"
# ansi = ["#...", ...]              # 16 colours, ANSI 0-15

[[triggers]]
pattern = "(?i)build (failed|succeeded)"
action = "notify"                  # notify | bell | attention
title = "Build"
body = "$0"                        # $0..$9 capture interpolation
enabled = true

# startup_commands = ["echo ready"]    # sent after prompt appears (local/ssh profiles)

[profiles.dev]
shell = "/bin/zsh"
args = ["-l"]
cwd = "~/projects"
env = { EDITOR = "nvim" }
startup_commands = ["tmux new -A -s dev"]

[profiles.board]
serial = "/dev/ttyUSB0"             # raw serial console profile
baud = 115200
group = "lab"                       # optional picker/settings group label

[profiles.raw]
tcp = "localhost:6379"              # raw TCP endpoint (host:port, 3s connect timeout)

[profiles.prod]
ssh = "deploy@example.com:2222"     # [user@]host[:port] via system ssh
jump = "bastion"                     # optional -J jump host
remote_command = "tmux attach"       # optional command run after connecting
args = ["-o", "ServerAliveInterval=30"]  # extra ssh options
forwards = ["L 8080:localhost:80", "D 1080"]  # ssh -N tunnel profiles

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
| `link_hints` | `Ctrl+Shift+H` | `copy_mode` | `Ctrl+Shift+B` |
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
- `scrollback/` — per-pane saved output history with SGR colours (owner-only
  permissions, capped, controlled by `persist_scrollback`)
- `history/` — per-pane bash/zsh history files (seeded once from the user's
  existing history, controlled by `separate_pane_history`; fish uses per-pane
  fish history sessions)
- `windows/window-N` — saved layouts + geometry of secondary windows
- `layouts` — named layouts (`layout "name"` followed by `tab (...)` tree lines)

Diagnostics via environment: `ASPI_STATS=1` (frame timings), `ASPI_FONTS=1`
(visible font families), `ASPI_DUMP=1` (grid geometry), `ASPI_RESIZE_TEST=1`,
tray/hotkey registration errors only printed with `ASPI_STATS=1`. Performance
methodology and the quality/install smoke checklist live in
[`docs/PERFORMANCE.md`](docs/PERFORMANCE.md), [`docs/QUALITY.md`](docs/QUALITY.md)
and [`docs/PLATFORM.md`](docs/PLATFORM.md);
run `packaging/smoke.sh target/release/aspi-k` to smoke-test CLI/desktop/.deb;
`packaging/smoke-gui.sh` (display required) exercises IPC and session restore,
and `packaging/smoke-apps.sh` runs installed real apps through the headless PTY
conformance harness.

Window styling: `[window] opacity = 0.9`, `blur = true`,
`hotkey = "ctrl+Backquote"` (global toggle; empty/unset disables).

Packaging icons: hicolor PNGs 16–1024px are installed by the deb and inside the
AppImage (root icon + `.DirIcon` + hicolor tree); the DMG builds a real
`aspi-k.app` bundle with a generated `.icns` plus a volume icon. Windows are
tagged with app id `aspi-k` (Wayland/X11 grouping, `StartupWMClass`), X11 windows
embed `packaging/aspi-k-256.png` as their window icon, and the Linux tray exposes
both `IconName=aspi-k` and embedded ARGB `IconPixmap`s (32/64/256px) so it works
even when running from an unpacked tarball.

Packaging: `packaging/build-deb.sh` installs the binary + `buff` alias, desktop
entry, AppStream metadata (`com.aspik.terminal.metainfo.xml`), icons, docs,
shell integration scripts and runs desktop/icon cache hooks via
`postinst`/`postrm`; `packaging/build-appimage.sh` includes the same alias;
`packaging/build-dmg.sh` builds a real `aspi-k.app` bundle (Info.plist + generated
icns when `sips`/`iconutil` are available, plus a `buff` symlink) inside the DMG.

## Shell integration

Local **bash, zsh and fish** shells are auto-injected by default: aspi-k writes
the scripts plus launch wrappers under `$XDG_CONFIG_HOME/aspi-k/shell/` (bash
via `--rcfile`, zsh via a `ZDOTDIR` wrapper that sources your real dotfiles with
your real `ZDOTDIR` visible, fish via `-C source …`). Integration scripts are
idempotent when sourced more than once. Custom `-c`/`--rcfile`/login bash
invocations are left alone. Remote hosts get the same scripts through
`buff ssh`/`buff setup-remote`; hooks resolve `${XDG_CONFIG_HOME:-~/.config}`
on the remote host too.

Run palette **Install shell integration scripts** or Settings → General →
**Install shell integration** to write the scripts manually (embedded copies
also live in `shell/`), or source them yourself:

```bash
# ~/.bashrc
source ~/.config/aspi-k/shell/aspi-k.bash

# ~/.zshrc
source ~/.config/aspi-k/shell/aspi-k.zsh

# ~/.config/fish/config.fish (after custom prompt definitions)
source ~/.config/aspi-k/shell/aspi-k.fish
```

They emit OSC 7 cwd reports and OSC 133 prompt/command marks so command capture,
prompt jumping, and exit badges work in each shell. With
`separate_pane_history = true` (default), each pane receives its own shell
history file/session, so four panes in one tab have independent up-arrow
histories that are restored with the session. They also report the active
conda/venv environment (`CONDA_DEFAULT_ENV`/`VIRTUAL_ENV`); with
`restore_shell_env = true` (opt-in, also in Settings) restored panes re-run
`conda activate <env>` or `source <venv>/bin/activate` once the shell prompt is
ready, before any profile `startup_commands`. Remote helpers:
`buff setup-remote [opts] host` installs, `buff status-remote [opts] host`
reports scripts/hooks, and `buff uninstall-remote [opts] host` removes the scripts
and rc hook lines (and local setup markers).

## Development

The installed app and a development build share `~/.config/aspi-k/` by default.
Keep them separate with the dev runner, which points `ASPI_CONFIG` at
`~/.config/aspi-k-dev/config.toml` (session, layouts, IPC socket and shell
integration scripts live beside it):

```bash
scripts/dev.sh                  # cargo run -p aspi-k with isolated dev state
ASPI_DEV_COPY_CONFIG=1 scripts/dev.sh   # once: copy config.toml into dev dir
# or manually:
ASPI_CONFIG="$HOME/.config/aspi-k-dev/config.toml" cargo run -p aspi-k
```

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --release -p aspi-k-vt --example bench   # emulator throughput
cargo run -p aspi-k-vt --example conformance -- --timeout-ms 3000 --allow-running --input '1\r' -- vttest
cd fuzz && cargo +nightly fuzz run vt_feed   # weekly/manual CI workflow in .github/workflows/fuzz.yml
```

## Screenshots

_No screenshots are checked in yet — contributions welcome. Run aspi-k locally to
try tabs, splits, profiles, themes, settings and sessions._

## Install

Release builds are produced by `cargo-dist` from a `v*` tag and published on
[GitHub Releases](https://github.com/aspi-k/aspi-k/releases); the `Release
packages` workflow adds `.deb`, `.AppImage` and `.dmg` assets (see
[v0.2.1](https://github.com/aspi-k/aspi-k/releases/tag/v0.2.1)). Linux needs
Vulkan/EGL plus Wayland or X11 libraries installed by your distribution.

CLI flags: `aspi-k --version`, `aspi-k --help`, `aspi-k --config <PATH>` (uses an
alternate `config.toml`; session, layouts and per-window files live beside it),
`aspi-k --toggle` (toggle/minimize the running window via the Unix instance socket,
useful for a compositor-bound shortcut), `--new-tab [PROFILE]`, `--new-window`,
`--send-text <TEXT>`, `--list-tabs`, `--focus-tab <N>`, `--close-tab [N]`,
`--close-window` (instance IPC), `--install-desktop` (per-user Linux `.desktop`
+ hicolor icons, useful with the shell installer), `--check-updates` (prints
+up-to-date or the latest release tag), **launch flags** `-e/--command <CMD> [ARGS...]`,
`-d/--working-directory <DIR>`, `--profile <NAME>`, `--title <TITLE>`, plus
`aspi-k buff --help` / `buff ...` for the SSH setup and recursive transfer helper.
Version and source link are also shown in the settings panel (General → About).

```bash
# Linux x86_64 / macOS arm64 or x86_64 (v0.2.1)
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/aspi-k/aspi-k/releases/latest/download/aspi-k-installer.sh | sh
```

Prefer a package? Download the `.deb`, `.AppImage` or `.dmg` from
[Releases](https://github.com/aspi-k/aspi-k/releases).

Or build from source:

```bash
cargo build --release -p aspi-k
```

## Platform notes

- **Linux (Wayland/X11)** — GPU paint via Vulkan/EGL and the compositor's
  Wayland/X11 backend. Tray uses StatusNotifierItem (needs a watcher such as
  KDE's tray, GNOME's AppIndicator extension, etc.); the global hotkey uses the
  XDG GlobalShortcuts portal on Wayland (with a desktop permission dialog and a
  compositor-shortcut fallback) and `global-hotkey` on X11. Taskbar progress
  uses Unity `LauncherEntry` D-Bus signals where supported. `.deb`/`.AppImage`
  install desktop entries/icons; shell-installer users can run
  `aspi-k --install-desktop`.
- **macOS** — DMG ships a signed-ready `aspi-k.app` bundle with `.icns`
  (signing/notarisation hooks are wired but require Apple credentials/secrets).
  Global hotkey works; Secure Keyboard Entry, native menu/tray and
  dock-progress are evaluated but deferred (GPUI API gaps); see
  [`docs/PLATFORM.md`](docs/PLATFORM.md). Auto-update targets macOS
  x86_64/arm64 releases.
- **Windows** — untested and not a release target; use WSL or another terminal.
- **Update validation** — `aspi-k --check-updates` checks GitHub Releases for
  the platform asset and prints up-to-date or update-available; GUI palette
  **Check for updates** / **Install update** performs the full verified flow.
  `.deb` installs use the `~/.local/aspi-k` user-local fallback for in-app
  updates; the system package itself is upgraded with `sudo apt install
  ./aspi-k_<version>_amd64.deb`.

## Roadmap

| Milestone | Status |
|---|---|
| Launch infra — legal, CLA, CI | ✅ |
| **M0** — GPUI window + PTY echo | ✅ |
| **M1** — grid renderer + VT core, 60 fps gate | ✅ |
| **M2** — tabs, keybindings, selection, search | ✅ |
| **M3** — profiles, themes, config, IME, OSC 133 | ✅ |
| **M4** — splits, palette, settings, session restore | ✅ |
| **M4b** — packaging + **v0.1.0** | ✅ released (tarballs, deb, AppImage, dmg) |
| **M5** — SSH, serial, hotkey/tray | ✅ system-ssh profiles/tunnels + `buff` remote setup/transfers, serial via `serial2`, toggle/hotkey/tray |
| **v0.2.0** | 🚀 released: post-v0.1.0 features through rows O–AZ, Phase 1 validation recorded, final scope frozen (bidi/RTL, native SFTP, Telnet negotiation, macOS AppKit UI, ZMODEM, native mux, cosmetics removed) |
| **v0.2.1** | 🩹 patch release: scrollback colour persistence, per-pane shell history, opt-in conda/venv restore, pointer-targeted scrolling, divider/settings fixes, and user-local update fallback for `.deb` installs |
| **Explicit non-goals** | ❌ Sixel/Kitty inline graphics/animations, plugin/JS/Python runtime, cloud sync, AI, Windows parity |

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

The goal is a native, open-source terminal whose source stays available to the
people who run it — including when a modified version is offered as a service.
AGPL is the mainstream license that guarantees that.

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

aspi-k is **not** affiliated with, endorsed by, or derived from any other terminal
project — including Alacritty, kitty, WezTerm, Ghostty, Rio, foot, Konsole, GNOME
Terminal/Console, Windows Terminal, iTerm2, Terminal.app, Tabby, Hyper, Warp or
[Zed Industries](https://zed.dev). All third-party names and trademarks belong to
their respective owners. GPUI is used under its Apache-2.0 license; Zed's own
`terminal` crate is GPL-3.0 and no code from it is used here.

---

<div align="center">
<sub>Built with Rust and too much coffee.</sub>
</div>
