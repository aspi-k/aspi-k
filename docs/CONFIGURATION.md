# Configuration

Config lives at `$XDG_CONFIG_HOME/aspi-k/config.toml` (fallback
`~/.config/aspi-k/config.toml`) on Unix, and `%APPDATA%\aspi-k\config.toml` on
Windows; `ASPI_CONFIG=<path>` or `--config <path>` can override it. Missing fields use defaults; the file is reloaded when it changes
on disk:

```toml
scrollback = 10000
shell = "/bin/zsh"                  # default shell when no profile overrides it
clipboard_read = false              # allow programs to read the clipboard via OSC 52
copy_on_select = false              # also copy mouse selections to the regular clipboard
audible_bell = false                # system bell in addition to the visual tab indicator
persist_scrollback = true           # save/restore terminal output history with colours
restore_shell_env = true            # restore active conda/venv env in restored panes
separate_pane_history = true        # each pane gets its own shell up-arrow history file
auto_update_check = true            # check GitHub Releases once every 24h on startup
default_profile = "dev"
default_workspace = "work"          # open this named workspace at launch using its
                                    # latest auto-saved state (omit for last session)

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

## Key bindings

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

## Files and diagnostics

Everything is plain text under `$XDG_CONFIG_HOME/aspi-k/` (`%APPDATA%\aspi-k\`
on Windows):

- `config.toml` — settings, profiles, keymap
- `session` — primary window state + geometry + active workspace marker, rewritten automatically
- `scrollback/` — per-pane saved output history with SGR colours (owner-only
  permissions, capped, controlled by `persist_scrollback`)
- `history/` — per-pane bash/zsh/PowerShell history files (seeded once from the
  user's existing history, controlled by `separate_pane_history`; fish uses
  per-pane fish history sessions). Cloud review/Pull writes portable
  `<pane-id>.synced_history` seeds for restored panes that are materialized into
  the shell-specific history file when that pane next spawns, then consumed;
  accepted history updates for already-open panes are merged directly into their
  shell history files.
- `windows/window-N` — saved state + geometry of secondary windows
- `workspaces` — named persistent workspaces (`workspace "name"` followed by
  `tab (...)` tree lines). Each workspace auto-saves its latest live state
  (tabs/splits, per-pane profile/cwd/pane id/shell env, and history/scrollback
  links) while active, on quit, and before switching; `default_workspace` opens
  that workspace's latest state at launch, and switching flushes the outgoing
  workspace before restoring the incoming one. Pane ids keep per-pane history,
  scrollback and conda/venv restoration associated across restarts and switches;
  quit cleanup preserves state files referenced by all workspaces, while
  export/import strips runtime state for portability. Legacy `layouts` files and
  `default_layout` configs are migrated automatically (old layouts get stable
  pane ids on first load; activate any env once to capture it)
- `cloud_sync.toml` — local-only Cloud Sync repo/branch, last-seen remote and
  reviewed snapshot metadata (never synced; GitHub PAT lives in the OS keychain)
- `cloud_sync_base.toml` — local-only base snapshot (last reviewed/synced cloud
  copy) used for three-way workspace/tab/pane diffs and deletion detection;
  owner-only permissions, never synced, cleared on sign-out/repo change
- `update-check` — Unix timestamp of the last update check (24h throttle)

In-app updates from non-writable system installs use a separate user-local copy
under `~/.local/aspi-k/` (`bin/aspi-k`, `VERSION`), not the config directory.

Diagnostics/options via environment: `ASPI_STATS=1` (frame timings),
`ASPI_FONTS=1` (visible font families), `ASPI_DUMP=1` (grid geometry),
`ASPI_RESIZE_TEST=1`, `ASPI_NO_UPDATE_CHECK=1` (skip automatic update checks),
tray/hotkey registration errors only printed with `ASPI_STATS=1`. Performance
methodology and the quality/install smoke checklist live in
[`PERFORMANCE.md`](PERFORMANCE.md), [`QUALITY.md`](QUALITY.md)
and [`PLATFORM.md`](PLATFORM.md);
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

Local **bash, zsh, fish and PowerShell** shells are auto-injected by default:
aspi-k writes the scripts plus launch wrappers under
`$XDG_CONFIG_HOME/aspi-k/shell/` (`%APPDATA%\aspi-k\shell\` on Windows)
— bash via `--rcfile`, zsh via a `ZDOTDIR` wrapper that sources your real
dotfiles with your real `ZDOTDIR` visible, fish via `-C source …`, and
PowerShell via `-NoLogo -NoExit -Command ". …"`. Integration scripts are
idempotent when sourced more than once. Custom
`-c`/`--rcfile`/login bash and PowerShell `-Command`/`-File` invocations are
left alone. On Windows, default shell discovery prefers PowerShell 7
(`pwsh.exe`), then Windows PowerShell (`powershell.exe`), then `cmd.exe`; the
PowerShell script sets per-pane PSReadLine history and reports OSC 7/133/1337
state (cmd.exe is a basic fallback without OSC integration). Remote hosts get
the POSIX scripts through `buff ssh`/`buff setup-remote`; hooks resolve
`${XDG_CONFIG_HOME:-~/.config}` on the remote host too.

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
history file/session (bash/zsh/fish/PowerShell; cmd.exe has no persisted
per-pane history), so four panes in one tab have independent up-arrow histories
that are restored with the session. They also report the active
conda/venv environment (`CONDA_DEFAULT_ENV`/`VIRTUAL_ENV`); with
`restore_shell_env = true` (default, also in Settings) restored panes re-run
`conda activate <env>` or `source <venv>/bin/activate` once the shell prompt is
ready, before any profile `startup_commands`. Configs written by older versions
that explicitly stored the old `false` default are migrated to `true` once;
settings the toggle back to Off afterwards keeps it off. Remote helpers:
`buff setup-remote [opts] host` installs, `buff status-remote [opts] host`
reports scripts/hooks, and `buff uninstall-remote [opts] host` removes the scripts
and rc hook lines (and local setup markers).

## Cloud Sync

Settings → **Cloud Sync** uses a user-owned **private GitHub repository**
(GitHub API via `curl`, so Git does not need to be installed).

### One-click setup

Click **Sign in with GitHub** once per device:

1. aspi-k starts GitHub OAuth Device Flow and shows an 8-character code plus
   **Open GitHub** / **Copy code** buttons.
2. Authorize the aspi-k OAuth App at `https://github.com/login/device`.
3. aspi-k stores the access token, rotating refresh token and expiry in the
   **OS keychain** (tokens refresh automatically; no PAT or repo setup needed).
4. aspi-k finds or creates a **private** repository named `aspi-k-settings`
   under the signed-in account, detects its default branch, saves repo/branch
   in local `cloud_sync.toml`, and checks the cloud snapshot.
5. If the cloud is empty, aspi-k pushes the initial backup. On a fresh install
   with an existing cloud snapshot it fetches the backup and opens the review
   popup as a full restore (accept to restore, untick and apply to skip).

**Sign out** removes the GitHub credential from the OS keychain and clears
Cloud Sync configuration, last-sync metadata and the local base snapshot on this
device (local settings and the remote repo are not deleted). **Advanced…**
remains available for a custom repo/branch or a fine-grained PAT with
**Contents: Read and write**; public repositories are rejected.

The repo stores a single snapshot file `aspi-k-sync.toml` containing:

- `config.toml` settings and profiles
- named workspaces with pane IDs preserved (detected conda/venv state stripped)
- per-pane shell command history keyed by pane ID (bash/zsh/PowerShell/fish)

### Review-based sync

Every configured device keeps a local base snapshot (`cloud_sync_base.toml`)
of the last cloud copy it reviewed or synced. On startup (after a short delay)
and whenever Settings → Cloud Sync is opened or **Check cloud** is clicked,
aspi-k checks for a newer cloud snapshot. If changes exist, a review popup opens
showing them in a tree:

- **Settings & profiles** — accept cloud config or keep local
- **Workspace** additions/deletions/changes
- **Tab** additions/deletions/title changes inside a workspace
- **Pane** additions/deletions/metadata changes and command-history updates
- **Conflicts** (both sides changed the same item) are highlighted and default
  to keeping local; **deletions default to off** so they can be reviewed before
  anything is removed
- **Full restore** is offered when this device has no local base snapshot;
  accepting replaces local config/workspaces/history with the cloud copy

Click a row to toggle it, use **Accept all** / **Reject all**, then **Apply
selected**. Nothing is applied until that action. Accepted new panes are
inserted by splitting an existing pane in the tab; accepted panes/tabs/workspaces
are saved to the workspace store and appear when the workspace is reopened or
switched to (active workspace auto-save is detached when that workspace changes
so it cannot overwrite the reviewed result). Per-pane command histories are
merged three-way (append-only semantics with base anchoring at the 5000-command
cap) and materialized into the shell-specific history files; startup commands in
accepted profiles can run automatically in new shells, so only use a private
repository you own.

`Push to cloud` checks the remote snapshot first: if the cloud changed since
this device last reviewed/synced it, the same review popup opens
(`Overwrite cloud` is available there for an explicit force push). A concurrent
change during the upload returns a conflict instead of silently overwriting.
`Pull from cloud` always fetches a fresh review plan instead of overwriting
local state directly. The Push/Pull buttons show `Local changes` and
`New cloud backup` badges; `Check cloud` refreshes snapshot device/time/revision.
Rejected cloud changes are remembered for that remote snapshot so startup does
not re-prompt until the cloud changes again.

Before closing the primary window, if there are unpushed structural local
changes (workspace/tab/pane additions or deletions, settings) or a pending
cloud review, a **Review before closing** popup lists them and offers **Push and
close**, **Close without pushing**, **Cancel**, and **Restore deleted** when
local deletions exist (restores from the local base snapshot, preserving local
additions). Pure shell-history changes alone do not trigger the close popup.

There is still no automatic apply, automatic push or automatic merge; sync is
always initiated by the user (check-on-startup only shows the review popup).
Active session and window geometry, runtime conda/venv state, terminal
scrollback output, shell RC files/integration installation, external theme
files/fonts, and sync credentials/state are not synced. Snapshots can include
sensitive profile `env`/`startup_commands` values and command history.

## CLI flags and IPC

CLI flags: `aspi-k --version`, `aspi-k --help`, `aspi-k --config <PATH>` (uses an
alternate `config.toml`; session, workspaces and per-window files live beside it),
`aspi-k --toggle` (toggle/minimize the running window via the instance IPC
endpoint — Unix socket or Windows loopback endpoint; useful for a
compositor-bound shortcut), `--new-tab [PROFILE]`, `--new-window`,
`--send-text <TEXT>`, `--list-tabs`, `--focus-tab <N>`, `--close-tab [N]`,
`--close-window` (instance IPC), `--install-desktop` (per-user Linux `.desktop`
+ hicolor icons, or a Windows Start Menu shortcut), `--check-updates` (prints
+up-to-date or the latest release tag), **launch flags** `-e/--command <CMD> [ARGS...]`,
`-d/--working-directory <DIR>`, `--profile <NAME>`, `--title <TITLE>`, plus
`aspi-k buff --help` / `buff ...` for the SSH setup and recursive transfer helper.
Version and source link are also shown in the settings panel (General → About).

`aspi-k --check-updates` checks GitHub Releases for the platform asset and
prints up-to-date or update-available. The primary window also checks
automatically once every 24h on startup (`auto_update_check = true` default; set
`auto_update_check = false` or `ASPI_NO_UPDATE_CHECK=1` to opt out). GUI palette
**Check for updates** (opens Settings so progress/results are visible) /
**Install update**, and Settings → General → About, perform the verified update
flow. `.deb` installs update a user-local copy under `~/.local/aspi-k`
(`%LOCALAPPDATA%\aspi-k` on Windows) and the system launcher re-execs it; see
[`PLATFORM.md`](PLATFORM.md#updates) for details.
