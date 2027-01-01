# How aspi-k compares

The comparison below is intentionally broad rather than aimed at any single
project. Terminal emulators evolve quickly and each has a different design goal;
treat this as a map of the landscape, not a scoreboard. Corrections and updates
are welcome.

## The landscape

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
  tunnels, file transfers, settings panel, command palette, auto-saved workspaces, sessions,
  hotkey/tray, auto-update, optional private-GitHub Cloud Sync) in one binary and
  without a JS plugin runtime.

## Feature map

Legend: ✅ built in · ~ partial, via plugin/external tool/config · ❌ not built in.

Footprint and size columns are deliberately **rough estimates** for one typical
window/shell — not benchmarks. They vary widely with platform, theme/fonts,
scrollback, number of tabs, GPU drivers, compositor, cursor blink and background
load; use them only to compare orders of magnitude. `aspi-k`'s row uses the
latest recorded release measurements (v0.2.1 baseline) on the development host
(one idle shell pane, GNOME Wayland, 4 s warm-up + 10 s window; see
[`PERFORMANCE.md`](PERFORMANCE.md)):
**~110 MB RSS / ~0.3% CPU** (percent of one core), and **~36 MB installed**
(≈10–16 MB compressed download). Peer RAM/CPU figures are broad estimates;
only a same-host measurement is comparable.

The feature table is ordered roughly best-to-worst for aspi-k’s target use case
(native developer terminal: built-in feature breadth, performance/footprint,
platform breadth and ecosystem maturity). That ordering is opinionated — use the
per-project documentation for exact details and treat it as a starting point,
not an objective score.

| # | Terminal | Stack | Platforms | Rendering | Idle footprint (RAM · CPU, est.) | Install size (est.) | Tabs & splits | Profiles / remote | Config & settings | Extensibility |
|---|---|---|---|---|---|---|---|---|---|---|
| **1** | **aspi-k** | Rust + GPUI (wgpu) | Linux, macOS, Windows (initial) | GPU (Vulkan/Metal) | ~110 MB · ~0.3% (measured; older range ~80–150 MB / <1%) | ~36 MB installed (≈10–16 MB download) | ✅ tabs + splits + layout presets | ✅ shell, SSH (jump/tunnels), serial, raw TCP; recursive ssh transfers | `config.toml` hot reload + full settings panel | ❌ no plugin runtime (CLI/IPC + startup commands + triggers + `buff` helper) |
| **2** | WezTerm | Rust + OpenGL | Linux, macOS, Windows | GPU (OpenGL) | ~80–200 MB · <1% (est.) | ~50–120 MB | ✅ tabs + splits | SSH/domains incl. mux; serial domain | Lua config + command palette | ✅ Lua |
| **3** | kitty | C + Python + OpenGL | Linux, macOS | GPU (OpenGL) | ~60–150 MB · <1% (est.) | ~30–70 MB | ✅ tabs + splits | profiles/sessions; SSH via `kitten ssh` | text config + themes kitten | ✅ Python kittens |
| **4** | Ghostty | Zig + Metal/OpenGL | Linux, macOS | GPU (Metal/OpenGL) | ~50–120 MB · <1% (est.) | ~30–70 MB | ✅ tabs + splits | shell + shell integration | text config + native UI pieces | ❌ no plugin runtime |
| **5** | iTerm2 | Swift/Obj-C + Metal | macOS | GPU (Metal) | ~100–250 MB · <1% (est.) | ~80–160 MB | ✅ tabs + splits | profiles; SSH integration | GUI settings | ✅ Python API |
| **6** | Windows Terminal | C++ / WinUI | Windows | GPU (DirectWrite/DX) | ~100–250 MB · <1% (est.) | ~50–120 MB | ✅ tabs + splits | profiles; SSH via command-line profiles | GUI settings + JSON | ~ fragments/extensions |
| **7** | Konsole | C++ / Qt | Linux | CPU/Qt painting | ~80–180 MB · <1% (est.) | ~20–60 MB (+ Qt/KDE libs) | ✅ tabs + splits | profiles; SSH via plugins | GUI settings + profiles | ~ plugins/scripts |
| **8** | GNOME Terminal | C / GTK (VTE) | Linux | CPU/GTK | ~80–180 MB · <1% (est.) | ~15–40 MB (+ GTK libs) | tabs only | shell profiles | GUI settings + dconf | ❌ |
| **9** | Tabby | TypeScript / Electron | Linux, macOS, Windows | Electron/Chromium | ~300–900 MB · ~1–5% (est.) | ~150–350 MB | ✅ tabs + splits | SSH, SFTP, serial, telnet | GUI settings + YAML | ✅ JS plugins |
| **10** | Hyper | TypeScript / Electron | Linux, macOS, Windows | Electron/Chromium | ~250–600 MB · ~1–5% (est.) | ~150–300 MB | ~ tabs/splits | via plugins | JS config | ✅ JS plugins |
| **11** | Alacritty | Rust + OpenGL | Linux, macOS, Windows, BSD | GPU (OpenGL) | ~30–70 MB · <1% (est.) | ~15–30 MB | ❌ external multiplexer | shell via config/CLI | text config only | ❌ |
| **12** | Rio | Rust + WebGPU | Linux, macOS, Windows | GPU (WebGPU) | ~50–120 MB · <1% (est.) | ~20–50 MB | ~ tabs/splits (version-dependent) | shell only | TOML config | ❌ |
| **13** | foot | C + Wayland | Linux (Wayland) | CPU (Wayland) | ~10–30 MB · <1% (est.) | ~1–3 MB | ❌ server/client only | shell only | INI config | ❌ |
| **14** | Terminal.app | Swift/Obj-C | macOS | CPU/AppKit | ~30–80 MB · <1% (est.) | ~5–15 MB | tabs only | shell profiles | GUI settings | ❌ |
| **15** | xterm | C / X11 | Linux, macOS (XQuartz), BSD | CPU (X11/Xft) | ~5–20 MB · <1% (est.) | ~2–5 MB | ❌ multiple windows | shell only | X resources / CLI | ❌ |

CPU percentages are of one core while idle and are dominated by cursor blink,
compositor refresh and background load; peer values are estimates, not measured
heads-up benchmarks. Installed size is unpacked footprint; downloads are smaller
(for example aspi-k's `.deb` is ~12 MB and AppImage ~16 MB compressed).

## Capability comparison by category

The table above covers the big-picture positioning; this one highlights the
capabilities where aspi-k differentiates. It groups peers by category
rather than scoring every terminal individually — use the individual project
docs for exact current details.

| Capability | **aspi-k** | GPU minimalists (Alacritty, foot, Rio) | Power tools (kitty, WezTerm, Ghostty) | Desktop terminals (Konsole, GNOME Terminal, iTerm2, Terminal.app) | Electron terminals (Tabby, Hyper) |
|---|---|---|---|---|---|
| Tabs, splits, layout presets, saved layouts | ✅ built in | ❌ usually via tmux/WM | ✅ tabs/splits; presets vary | ✅/~ tabs/splits; presets vary | ✅ tabs/splits |
| Shell, SSH, serial and raw TCP profiles | ✅ all built in | ❌ shell/CLI only | ~ shell/SSH/domains; serial in WezTerm | ~ shell/SSH; serial varies | ✅ shell/SSH/serial/telnet (Tabby) |
| SSH jump hosts, tunnel retry, connection test, recursive file transfers | ✅ built in via system ssh | ❌ | ~ SSH/domains; not all built in | ~ via SSH config/CLI/plugins | ✅ built in (Tabby) |
| Smart double-click/triple-click selection, keyboard copy mode, link hints | ✅ | ❌/~ basic selection | ~ selection; copy modes vary | ~ selection | ~ basic selection |
| Output triggers (notification/bell/attention), desktop notifications, badges | ✅ regex triggers + OSC notifications/badges | ❌/~ terminal OSC only | ~ notifications; triggers vary | ~ notifications; iTerm2 has triggers | ~ notifications/plugins |
| Theme/font controls: follow OS light/dark, per-style families, Nerd Font symbol maps, OpenType features, minimum contrast | ✅ all built in | ~ basic theme/font config | ✅ extensive theme/font config | ✅/~ GUI/custom config | ✅/~ GUI/config |
| Kitty keyboard, emoji/ZWJ mode 2027, OSC 66 text sizing, iTerm2 OSC 1337 | ✅ (mode 2027 opt-in; OSC 66 multi-cell editing approximate) | ❌ often minimal | ✅ kitty; ~ WezTerm/Ghostty | ❌/~ varies | ❌/~ varies |
| **Colored scrollback persistence across restarts** | ✅ built in (`persist_scrollback`; safe SGR colors, 2 MiB/pane cap) | ❌ usually lost on close | ~ varies by app/session tools; not pane-local colored restore by default | ~ some restore sessions/output; varies | ~ plugins/session tools |
| **Private GitHub Cloud Sync** (one-click GitHub login; review-based selective workspace/tab/pane apply; config, per-pane history; pre-push conflict review) | ✅ built in (user-owned private repo, OS keychain, no aspi-k account) | ❌ manual dotfiles/git | ~ manual/git; no built-in pane-history backup | ❌/~ manual export/import | ~ plugins/dotfiles |
| **Independent per-pane shell history** | ✅ each pane has its own bash/zsh file or fish session, restored with the pane | ❌ shared shell history | ~ via shell config/tmux sessions | ❌/~ shared shell history | ~ per-profile/plugin |
| **Restore active conda/venv environment** | ✅ default-on: restored panes and named workspaces re-run `conda activate` / venv activation after prompt | ❌ manual shell config | ~ manual shell/tmux startup commands | ~ manual shell config | ~ manual/plugin |
| **Rootless self-update for system/.deb installs** | ✅ automatic 24h check + Settings controls; updates to `~/.local/aspi-k`; system launcher re-execs newer copy without sudo | ❌ package manager only | ~ varies by install/script | ❌ package manager/Sparkle | ✅ built-in updater |
| Scripting/automation without a plugin runtime | ✅ `config.toml`, CLI/IPC, startup commands, broadcast, triggers, `buff` | ~ config/CLI | ✅ config/Lua/kittens (plugin/runtime features) | ~ config/CLI/AppleScript/Python (iTerm2) | ✅ JS plugins |
| No embedded browser runtime / small native binary | ✅ | ✅ | ✅ | ✅/~ | ❌ Electron/Chromium |

Legend: ✅ built in · ~ partial/via external tool/config/plugin · ❌ not built in.
This matrix reflects the latest release of each project and its default
distribution; plugins and external tools can close many gaps for other terminals.

## Standout capabilities

These built-in features are rare or absent as defaults in the other terminals
above:

- **Colored scrollback that survives a full app restart** — output is saved per
  pane as safe SGR text (owner-only, capped) and restored above a clean prompt
  without re-running commands. Shell history alone doesn’t preserve rendered
  terminal output; this does.
- **Independent per-pane shell history** — four panes in one tab keep four
  separate bash/zsh history files (or fish history sessions), keyed by stable
  pane IDs and restored with the session instead of mixing into one shared
  `~/.bash_history`.
- **Default-on conda/venv restore & stateful layouts** — shell integration
  reports the active environment; restored panes and named workspaces safely
  re-activate `conda activate <env>` or a venv after the prompt appears, before
  profile startup commands, and workspaces retain per-pane history/scrollback and
  shell state.
- **Optional private-GitHub Cloud Sync with one-click GitHub login** — GitHub
  OAuth Device Flow (no client secret/backend) stores tokens in the OS keychain
  and auto-creates a private `aspi-k-settings` repo; startup, Pull and
  Push-conflict review popups show selective Settings/workspace/tab/pane
  additions, edits and off-by-default deletions, preserve local conda/venv
  state and merge per-pane history three-way; a pre-close review covers
  unpushed local changes/deletions. No aspi-k account or hosted service
  involved.
- **Automatic checks + rootless in-app updates for `.deb`/system installs** —
  aspi-k checks GitHub Releases every 24h on startup (or on demand from
  Settings), and a package-managed binary under `/usr/bin` can update to
  `~/.local/aspi-k` without sudo/apt; the existing desktop entry/launcher
  automatically re-execs the newer copy (while a newer `apt` package takes over
  again). Most terminals either require
  sudo/package-manager updates or only support self-update for user-local
  installs.

## Choosing between them

- Want the smallest, fastest single-terminal renderer? **Alacritty**, **foot** or
  **Rio** are great fits; pair them with tmux/zellij for tabs and splits.
- Want deep terminal protocols, multiplexing or scripting? **kitty**, **WezTerm**
  or **Ghostty** are the closest peers.
- Want native OS integration and platform defaults? **Konsole**, **GNOME
  Terminal**, **Windows Terminal**, **iTerm2** or **Terminal.app**.
- Want an extensible IDE-like terminal with JS plugins? **Tabby** or **Hyper**.
- Want one native GPU binary that already includes profiles, SSH/serial, settings
  UI, workspaces, session restore, command palette, hotkey/tray, auto-update and
  optional private-GitHub Cloud Sync? That is the niche **aspi-k** targets.

No terminal wins everywhere; aspi-k deliberately does **not** implement a
plugin/JS runtime, hosted aspi-k accounts, an AI assistant, or sixel/kitty
inline graphics (explicitly excluded as a non-goal); optional Cloud Sync uses
the user's own private GitHub repository, and the macOS builds are not notarised
yet.
See [ROADMAP.md](../ROADMAP.md) for the current priorities.

