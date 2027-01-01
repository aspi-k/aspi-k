# Feature and protocol reference

This is the technical reference for power users and terminal-application
developers. The plain-language overview and quickstart are in
[`README.md`](../README.md), configuration in
[`CONFIGURATION.md`](CONFIGURATION.md), comparison in
[`COMPARISON.md`](COMPARISON.md), and release history in
[`CHANGELOG.md`](../CHANGELOG.md).

The current implementation covers the following with the test suite:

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
  **Pane arrangement presets**: palette commands arrange existing panes into equal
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
  tab (palette, persisted in session/workspaces), profile picker for new tabs.
- **Command palette** (`Ctrl+Shift+Space`) — fuzzy launcher for tabs, profiles,
  splits, close pane, themes, settings (including direct General/Workspaces/
  Cloud Sync/Appearance/Profiles/Keys pages), clear selection, workspaces (switch/set default/rename/delete),
  reload config / open config, workspaces or session folders / copy config, workspaces or session paths / export / import config, workspaces and profiles, copy visible screen or current line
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
- **Settings panel** — tabbed editor (General / Workspaces / Cloud Sync / Appearance /
  Profiles / Keys): theme/font size/family/fallbacks, follow-system theme toggle, theme
  import and colour overrides with validation, palette preview swatches,
  monospace font family picker, minimum contrast, symbol maps, OpenType
  features, per-style bold/italic families, output triggers editor, profile CRUD
  (shell, SSH target, serial device/baud, raw TCP target, forwards, jump host,
  group, args, cwd, env, startup commands, default, duplicate, delete) with ↑/↓
  profile reordering and Export / Import profiles, saved workspaces list with Switch /
  Reload / Default / Rename / Delete / Save-as / Export / Import, keybinding
  rebind/unbind/reset with conflict warnings, scrollback, default
  profile/workspace, auto-update-check toggle + Check for updates / Install update
  buttons, Cloud Sync configuration/status/Push/Pull controls, clipboard-read /
  ligatures / copy-on-select / audible-bell /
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
  Local shells get a graceful `exit` on close; bash/zsh flush history on each
  prompt (`history -a` / `INC_APPEND_HISTORY`) and PowerShell uses PSReadLine
  `SaveIncrementally` where available so Cloud Sync pushes include the latest
  command. Both toggles are in Settings → General. Named
  workspaces auto-save each leaf's pane id, cwd, shell env and tab/split tree, so
  switching to a workspace (or restoring it as `default_workspace`) brings back
  its per-pane history, scrollback and conda/venv state; workspace-referenced
  state files are preserved across quit cleanup (export/import strips runtime
  state for portability).
- **Cloud Sync (private GitHub repo, review-based)** — Settings → Cloud Sync
  backs up `config.toml` (settings/profiles), named workspaces with pane IDs
  preserved and per-pane shell command history to a single `aspi-k-sync.toml`
  snapshot in a user-owned **private** GitHub repository (GitHub API via `curl`,
  no Git installation needed). One-click **Sign in with GitHub** (OAuth Device
  Flow with public client ID; tokens in OS keychain with rotating refresh,
  auto-provisioned private `aspi-k-settings` repo) and **Advanced…**
  custom repo/branch + fine-grained PAT setup (public repos rejected); **Sign
  out** removes keychain credential and local sync config/base. Startup checks,
  **Check cloud** and **Pull from cloud** build a review plan against a local
  base snapshot (`cloud_sync_base.toml`) and open a single popup showing cloud
  changes at **Settings / workspace / tab / pane** granularity: additions,
  modifications, deletions (off by default), conflicts (keep local by default)
  and command-history updates. Rows are ticked/unticked individually (or
  Accept all / Reject all) and **Apply selected** applies only the chosen
  items; new panes are inserted by splitting an existing pane, workspace/tab
  deletions remove local items/history, and per-pane history merges append-only
  command lists with base-anchored truncation handling. No local base means a
  full-restore item with summary. **Push to cloud** checks for concurrent cloud
  changes before overwriting and opens the same review on conflict (with an
  explicit **Overwrite cloud** force path); a 409 during upload reports a
  conflict rather than silently overwriting. Snapshot status shows
  device/time/revision and Push/Pull badges (`Local changes`, `New cloud
  backup`); rejected remote snapshots are remembered so startup does not
  re-prompt until cloud changes again. Before closing, structural local
  changes/deletions or pending cloud review trigger a **Review before closing**
  popup with Push and close / Close without pushing / Cancel / Restore deleted
  from base. Backend settings/base/credentials remain local-only; active
  session/window geometry, runtime conda/venv state, scrollback output and shell
  RC files are not synced. Still no automatic push/apply/merge; snapshots can
  contain sensitive profile env/startup commands and history, so private repos
  only.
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
- **Auto-update** — checks GitHub Releases automatically once every 24h on
  startup (`auto_update_check = true` default, silent on failure/up-to-date; a
  lightweight tab-strip chip appears when an update is available), plus a
  visible **Check for updates** / **Install update: vX** button in Settings →
  General → About and palette **Check for updates (GitHub)**; **Install update: <tag>** downloads
  the release tarball via `curl`, verifies SHA-256 (release digest or `.sha256`
  sidecar), extracts it and installs the binary. User-writable installs (shell
  installer/tarball/AppImage) are replaced in place; non-writable installs
  (`.deb` under `/usr/bin`, read-only mounts) update a user-local copy at
  `~/.local/aspi-k/bin/aspi-k` with a `VERSION` marker (plus a
  `~/.local/bin/aspi-k` symlink when available), and the next launch of
  `/usr/bin/aspi-k` re-execs the newer user-local copy automatically. System
  package metadata (desktop entry, AppStream, apt database) stays with the
  installed package until `apt` is updated; 0.2.0's updater predates this
  fallback, so users coming from 0.2.0 must install 0.2.1 or newer manually
  once, after which in-app updates use the fallback. Supports Linux x86_64 and macOS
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
  per-pane `HISTFILE`/fish history sessions/PSReadLine history paths when
  requested and report active `CONDA_DEFAULT_ENV`/`VIRTUAL_ENV` via OSC 1337
  `SetUserVar=aspi_shell_env` for restored-pane activation (`restore_shell_env`,
  default true). PowerShell has an additional `aspi-k.ps1` integration; on
  Windows it is auto-injected and cmd.exe remains a basic fallback.
- **Shell & protocols** — OSC 0/2 titles, **OSC 7** cwd, **OSC 8** hyperlinks
  (underlined, Ctrl+click opens), **OSC 133** prompt marks (jump between prompts
  with `Alt+Shift+Up/Down` or palette prompt actions, select/copy last command
  output, non-zero exit badge on the tab), **OSC 9;4** progress
  badge plus Linux taskbar/dock progress via Unity `LauncherEntry` D-Bus signals
  (best effort on docks that support it); **OSC 22** mouse pointer shape maps to
  GPUI cursors.
- **Sessions & workspaces** — automatic session restore (tabs, split layout,
  profiles, per-pane cwd, colored scrollback history and active conda/venv
  environment), plus **named persistent workspaces** whose latest live state
  auto-saves while active, on quit, and before switching workspaces (retaining
  per-pane ids, history/scrollback, cwd and shell env). Switching saves the
  outgoing workspace before restoring the incoming one; `default_workspace`
  opens that workspace's latest state at launch, and all workspace-referenced
  history/scrollback files survive quit cleanup. Profiles remain launch templates
  for new tabs/splits (shell/SSH/serial/TCP, initial cwd, env, startup commands),
  separate from workspace state. Multi-window (`Ctrl+Shift+N`; primary uses
  `session`, each secondary window saves to `windows/window-N`, all windows plus
  their size/position/maximized geometry are restored on next launch where the
  compositor allows it, and closing a secondary window removes its saved state).
- **Window chrome** — client-side titlebar with drag, double-click maximize/zoom,
  resize from all edges when floating, close button.

**SSH** profiles launch system `ssh` (so `~/.ssh/config`, agents, keys and
known_hosts work) and can run an optional `remote_command` (e.g. `tmux attach`);
port forwarding uses background `ssh -N` and remote file copy streams over `ssh`.
Serial profiles open `/dev/tty*`/COM-style devices directly.

## Not included and known limitations

### Out of scope

- Native `russh`/SFTP file browser/key vault — use system `ssh` + `buff` (already
  supports `~/.ssh/config`, agents, jump hosts, tunnels and transfers).
- Telnet protocol negotiation — raw TCP profiles are supported instead.
- Bidi/RTL text reordering — aspi-k is targeting English.
- ZMODEM transfer integration — use `buff transfer`/`scp`/`rsync` or run `sz`/`rz`
  manually inside a terminal.
- Native multiplexer/remote session domains — use `tmux`/`zellij`/`screen`.
- macOS native menu bar/tray/dock badge/Secure Keyboard Entry — documented in
  [`PLATFORM.md`](PLATFORM.md); GPUI 0.3 lacks these AppKit hooks.
- Full Windows platform polish (taskbar progress and real-hardware
  window/transparency/IME validation; initial Windows build/ConPTY/shell
  integration/CLI IPC/updater/packaging/hotkey/tray/notifications/Start Menu
  shipped in v0.3.0 — see [`PLATFORM.md`](PLATFORM.md)).
- Inline graphics (Sixel/Kitty/iTerm2), plugin runtimes, hosted aspi-k
  accounts/hosted cloud service, AI services. (Optional backup/sync to a
  user-owned private GitHub repository, including one-click GitHub login, is
  supported via Settings → Cloud Sync.)

### Known limitations

The CI `esctest2` suite is a gated 160-test subset
(not the full suite); OSC 66 multi-cell editing/cursor-block semantics are
approximate; GPUI on Linux strips physical keypad `kp_` prefixes; emoji/ZWJ
clustering requires mode 2027; signed/notarised macOS builds require Apple
credentials (current DMGs are unsigned).

## Architecture

```
app (windows, tabs, splits, overlays)  →  view (GPUI Element)  →  vt (grid, no GPUI)  ←  pty
        config · themes (no GPUI)          session · workspaces · keymap
```

The `vt` crate is a headless, GPUI-free emulator: bytes in, grid out. That makes it
fuzzable, snapshot-testable, and benchmarkable without a GPU — and it means the hard
part of this project is verifiable. See [`ARCHITECTURE.md`](../ARCHITECTURE.md) for the
binding rules, invariants, and decision log.

