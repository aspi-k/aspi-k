# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Entries are generated from [Conventional Commits](https://www.conventionalcommits.org/)
via `git-cliff` and hand-curated before release.

## [Unreleased]

## [0.5.0] - 2027-01-01

- **Review-based Cloud Sync**: replaced overwrite-only Pull/first-open restore
  with a single review popup built against a new local-only base snapshot
  (`cloud_sync_base.toml`, owner-only, never synced, cleared on sign-out/repo
  change). Startup checks (async after launch), Settings → Cloud Sync checks
  and **Pull from cloud** now fetch the cloud copy and present changes at
  **Settings / workspace / tab / pane** granularity. Rows show Added / Modified
  / Deleted badges and Conflicts, can be ticked/unticked individually or with
  **Accept all** / **Reject all**, and **Apply selected** applies only chosen
  items: new workspaces/tabs are added, new panes are inserted by splitting an
  existing pane (mirroring the cloud split direction/anchor when present), pane
  metadata updates preserve local conda/venv `shell_env`, and accepted
  workspace/tab/pane deletions remove local items and their per-pane history.
  Deletions default off and conflicts default keep-local; rejected remote
  snapshots are remembered so startup does not re-prompt until the cloud
  changes. Devices without a local base get a summarized **Full cloud backup**
  restore item. No local base migration synthesizes one when the local snapshot
  matches the last synced id.
- **Three-way per-pane history merge**: command history is merged against the
  base snapshot rather than overwritten. Append-only updates keep local and
  cloud commands, duplicate junction commands are avoided, and base anchoring
  handles histories trimmed at the 5000-command cap. Updates for currently open
  panes are materialized directly into their shell history files (including
  fish) so live shells keep appending; restored/seeded panes still consume
  `.synced_history` seeds on next spawn. Cloud-restored seeds now materialize
  even when `separate_pane_history = false`.
- **Safe Push and conflict handling**: **Push to cloud** checks the remote
  snapshot before overwriting; if cloud changed since this device's last
  reviewed/synced snapshot, the review popup opens with an explicit
  **Overwrite cloud** force option instead of silently overwriting. A 409 during
  the upload returns a conflict error (only explicit force pushes retry),
  `save_base` writes atomically and errors are reported, and successful
  Push/Pull/review-apply update local base/state metadata.
- **Pre-close review**: closing the primary window with unpushed structural
  local changes (settings, workspace/tab/pane additions/deletions) or a pending
  cloud review opens **Review before closing** with **Push and close**,
  **Close without pushing**, **Cancel**, and **Restore deleted** (restores
  locally deleted workspaces/tabs/panes from the base snapshot while preserving
  local additions). Pure shell-history-only changes do not trigger the close
  prompt. Active workspace auto-save is detached only when that workspace's
  reviewed result changed.
- **Sign-in/check fixes**: failed sign-in cloud checks are no longer recorded as
  a successful empty-cloud check, and status/check handling understands the
  remembered reviewed remote snapshot.
- **Dependencies**: updated `zbus` 5.19.2 → 5.19.3 and 6.10.0 → 6.12.0
  (with `zbus_macros` 5.19.3/6.12.0, `zbus_utils` 6.3.0) and `zgvariant`
  2.0.0 → 2.1.0, fixing RUSTSEC-2026-0752 and RUSTSEC-2026-0751 (after the
  earlier zbus 5.19.2/6.10.0 and zvariant 5.15.2 updates for RUSTSEC-2026-0740
  and RUSTSEC-2026-0741).

## [0.4.0] - 2026-12-29

- **Cloud Sync one-click GitHub login**: added **Sign in with GitHub** via
  GitHub OAuth Device Flow (public OAuth App client ID embedded, no client
  secret/backend) with automatic private `aspi-k-settings` repository creation
  (or reuse) and default-branch detection. OAuth access tokens are stored in the
  OS keychain with rotating refresh tokens and auto-refresh; expiring token
  responses are handled. After login, an empty cloud repo gets an automatic
  initial Push, a fresh install with an existing cloud snapshot gets an
  automatic Pull, and an existing local config shows the cloud-backup indicator
  instead of overwriting silently. Added **Sign out** (removes keychain
  credential and local Cloud Sync config; remote repo/local data untouched) and
  kept custom repo/PAT setup behind **Advanced…**.
- **Cloud Sync (manual GitHub backup/restore)**: added Settings → Cloud Sync
  with a private-GitHub-repository backend (fine-grained PAT stored in the OS
  keychain, public repositories rejected, snapshot stored as
  `aspi-k-sync.toml`). **Push to cloud** overwrites the cloud snapshot with
  config/profiles, named workspaces with pane IDs preserved and per-pane shell
  command history; **Pull from cloud** overwrites local settings, workspaces and
  per-pane history, seeding each restored workspace pane so Up-arrow history
  works per pane/tab (cross-shell conversion for bash/zsh/PowerShell/fish).
  Added **Check cloud** status plus Push/Pull badges showing unpushed local
  changes or a newer cloud backup (with device/timestamp), explicit
  overwrite-confirmation prompts, and clear warnings that newer cloud backups
  can still be overwritten by Push. Manual/overwrite-only by design: no
  automatic sync or merge; live window geometry, active session state, runtime
  conda/venv state, scrollback output and sync credentials remain local-only.
  Shell integration scripts now flush zsh history immediately and PSReadLine
  history incrementally so pushes capture the latest command.
- **Dependencies**: added `keyring` 4 (OS keychain; pulls `secret-service` for
  Linux Secret Service) and updated transitive `zbus` 5.19.0 → 5.19.1, fixing
  RUSTSEC-2026-0724 and removing the temporary `deny.toml`/`.cargo/audit.toml`
  advisory ignore.

## [0.3.0] - 2026-12-27

- **Windows support (initial)**: native `x86_64-pc-windows-msvc` support with
  ConPTY and PowerShell-first shell discovery (`pwsh.exe` → `powershell.exe` →
  `cmd.exe`), PowerShell shell integration (`shell/aspi-k.ps1`) emitting OSC
  7/133/1337 plus per-pane PSReadLine history, Windows conda/venv activation and
  OSC 7 drive-path normalization, `%APPDATA%` config and `%LOCALAPPDATA%`
  user-local update paths, Windows default fonts, Explorer/cmd external opening,
  and a `windows-latest` CI test job.
- **Windows IPC, updater and packaging**: per-config loopback IPC endpoint with
  a per-launch auth token so CLI instance commands (`--toggle`, `--new-tab`,
  `--send-text`, `--list-tabs`, `--focus-tab`, `--close-tab`, `--close-window`)
  work on Windows; `x86_64-pc-windows-msvc` zip update asset with SHA-256
  verification, tar/PowerShell extraction, staged helper executable replacement
  after process exit and startup re-exec for `%LOCALAPPDATA%` fallback installs;
  cargo-dist Windows target plus PowerShell installer.
- **Windows platform integrations**: global hotkey via `global-hotkey`,
  best-effort tray `NotifyIcon`/WinRT toast notifications/audible bell helpers,
  and Windows Start Menu shortcut creation via `--install-desktop`.
  Known Windows limitations: `cmd.exe` remains a basic shell fallback without
  persisted per-pane history or cwd/env OSC reporting; taskbar progress and full
  real-hardware window/transparency/IME validation remain pending.

## [0.2.3] - 2026-12-27

- **Auto-saved named workspaces (replaces layouts)**: renamed layouts to
  workspaces and made each named workspace a persistent live session. While a
  workspace is active, its tab/split tree, per-pane cwd/profile/pane id/shell
  env and history/scrollback associations auto-save on the session cadence, on
  quit, and before switching workspaces; switching flushes the outgoing
  workspace before restoring the target's latest state. `default_workspace`
  now opens that workspace's latest auto-saved state at launch instead of a
  stale snapshot, and quit cleanup preserves history/scrollback referenced by
  all workspaces. Legacy `layouts` files and `default_layout` configs migrate
  automatically (`config_version = 3`); profiles remain launch templates for new
  tabs/splits. Settings pages reordered to General / Workspaces / Appearance /
  Profiles / Keys, and workspace/export/import/prompt strings renamed with
  clearer default workspace/profile helper text.
- **Dependency updates**: `serial2` 0.2.41 (Apple standard-baud fallback) and
  `ashpd` 0.14.3 with the required `zbus` 6 migration (async D-Bus API port for
  taskbar progress, StatusNotifierItem tray and Wayland portal hotkey).

## [0.2.2] - 2026-12-25

- **Maximized-window pane cursor fix**: removed per-pane window-edge resize
  cursor logic that compared pointer coordinates against restore bounds on
  maximized/fullscreen windows, which made panes show horizontal/vertical
  resize arrows across their interior; window resize cursors remain on the
  gated overlay edge zones and split-divider cursors stay on dividers.
- **Automatic update check + visible update controls**: primary window checks
  GitHub Releases once every 24h on startup (`auto_update_check = true`
  default, opt-out in config/Settings or `ASPI_NO_UPDATE_CHECK=1`), throttled by
  a persisted `<config>/update-check` timestamp; automatic checks are silent on
  up-to-date/failure and show a lightweight tab-strip chip with Install/dismiss
  when a newer release exists. Added a **Check for updates** / **Install
  update: vX** button in Settings → General → About and an automatic-check
  toggle; palette checks open Settings so results are visible.
- **Stateful named layouts**: layouts now retain each leaf's `pane_id` and
  `shell_env`, so loading a layout (including `default_layout` at launch)
  restores per-pane up-arrow history, persisted scrollback and conda/venv
  activation; quit cleanup preserves history/scrollback referenced by saved
  layouts, applying a layout flushes/shuts down outgoing shells before reuse,
  and layout export/import strips runtime state for portability. Layouts saved
  by older versions have no runtime ids/env yet; re-save them once to capture
  state.
- **Shell env restore on by default**: `restore_shell_env` now defaults to
  `true`; existing configs written with the old `false` default are migrated
  once via a `config_version = 2` schema marker, while explicit opt-outs after
  migration are respected.
- **aspi-k.com website**: added an Astro + Starlight static site under `website/`
  with a `wrangler.jsonc` assets-only Worker config for Cloudflare Workers Builds
  (as well as Pages instructions)
  with a landing page, synced feature/comparison/configuration/performance/
  quality/platform/architecture/roadmap/changelog docs, real v0.2.1 screenshot
  and OpenGraph card, favicon/logo assets, robots.txt/sitemap, security.txt,
  Cloudflare `_headers`, a `website build` CI job, and Cloudflare Pages/Email
  Routing instructions in `website/README.md`; README/docs index now point to
  `https://aspi-k.com`.
- **Documentation restructure**: slimmed README to a focused landing page
  (pitch, strengths/standouts, compact at-a-glance, install, footprint,
  comparison summary, docs index); moved the full feature/protocol reference to
  `docs/FEATURES.md`, the ranked comparison/capability matrix to
  `docs/COMPARISON.md`, configuration/keybindings/files/shell integration/CLI to
  `docs/CONFIGURATION.md`, and platform/packaging/update details to
  `docs/PLATFORM.md`. Refreshed v0.2.1 measurements (idle ~110 MB RSS / ~0.3% CPU
  on GNOME Wayland; 55.7 MiB/s headless feed) and added a merged RAM · CPU
  footprint column to the comparison table.

## [0.2.1] - 2026-12-19

- **User-local update fallback for system installs**: when the running binary's
  directory is not writable (e.g. `.deb` at `/usr/bin/aspi-k`), **Install update**
  now downloads/verifies the release and installs it to `~/.local/aspi-k/bin/aspi-k`
  with a `VERSION` marker, plus a `~/.local/bin/aspi-k` symlink when possible.
  Non-writable system launchers (desktop entry `/usr/bin/aspi-k`, `/usr/bin/buff`
  preserving argv0) re-exec the newer user-local binary on launch, while an
  `apt`-upgraded system binary of equal/newer version takes over again. Writable
  installs (shell installer/tarball/AppImage) keep replacing in place. Unit tests
  and non-writable-directory re-exec simulation verified.
- **Settings layout across all pages**: settings panel is now responsive and
  fills most of the window (up to 780px wide / 660px tall, with a taller scroll
  area). Profile rows and Layout rows use flexible/truncated text with
  non-shrinking action buttons; Appearance font row is moved above ligatures/tab
  settings with visible “Choose font…” / “Advanced…” buttons (font picker
  verified clickable and shown wider); Keys rows give full action names and
  space for chords while buttons stay visible.
- **Pointer-targeted scrolling**: mouse-wheel/touchpad scrolling now scrolls the
  pane under the pointer instead of whichever pane has keyboard focus; wheel
  events still go to mouse-reporting applications in that pane. Regression test
  added.
- **Colored scrollback persistence**: saved scrollback now stores safe SGR
  colour/style runs (resolved RGB for non-default foreground/background, bold/
  italic/underline/strikethrough) alongside plain text; restoring preserves
  green/blue prompt/program colours while default text still follows the active
  theme. Restore sanitizer allows only complete SGR sequences.
- **Per-pane shell history**: each pane gets an independent shell history
  (`separate_pane_history = true` by default, Settings toggle): bash/zsh use
  owner-only files under `<config>/history/<pane-id>.*_history` (seeded once from
  the existing user history), fish uses a per-pane history session. Restored
  panes keep the same pane id, so their up-arrow history survives restarts;
  orphan history files are cleaned on quit. Shell integrations override
  HISTFILE/fish_history when requested.
- **Settings panel layout**: widened the panel, constrained height/scroll area,
  and made toggle rows flexible with shortened subtitles so On/Off switches
  (including Restore shell environment) are never clipped.
- **Opt-in shell environment restore**: shell integration now reports the active
  conda/venv environment (`CONDA_DEFAULT_ENV`/`VIRTUAL_ENV`) via OSC 1337 user
  vars; session leaves store the validated state and, with
  `restore_shell_env = true` (Settings toggle), restored local shells run
  `conda activate <env>` or `source <venv>/bin/activate` before startup commands.
  Values are allow-list validated and shell-quoted so terminal output cannot
  inject commands. Bash/zsh/fish integrations updated; tests added.
- **Scrollback persistence**: terminal scrollback is saved per pane on graceful
  exit (owner-only files under `<config>/scrollback/`, 2 MiB cap) and restored
  above a clean visible screen on session restore. Controlled by
  `persist_scrollback` (default true) with a Settings toggle; `clear_scrollback`
  also clears the persisted file.
- **Shell history on close**: local shells are now shut down gracefully (`exit`
  at the prompt instead of dropping the PTY), and the bash integration flushes
  history via `history -a` on every prompt so up-arrow history survives.
- **Development state isolation**: added `scripts/dev.sh` (and documented
  `ASPI_CONFIG`) so `cargo run -p aspi-k` uses `~/.config/aspi-k-dev/` and no
  longer shares config, session, layouts or IPC socket with the installed app.
- **Split divider drag fix**: divider span now uses the full allocation of all
  leaves under the split instead of the first pane, fixing jumpy/wrong-resizing
  drags in nested four-pane layouts; dividers have stable element ids.
- **README user guide**: added a plain-language “What's new in v0.2.0” and
  “At a glance” section, refreshed and ranked the terminal comparison table
  (aspi-k #1, then closest peers), added a category-level capability comparison
  matrix, and made the removed scope and known limitations explicit.
- **Packaging checksums**: release packaging workflow now uploads per-asset
  `.sha256` sidecars for `.deb`, `.AppImage` and `.dmg` assets (in addition to
  existing tarball checksums).

## [0.2.0] - 2026-12-19

- **Quality baseline (P0)**: expanded `aspi-k-vt` benchmark (scrollback search,
  export, select-all and large paste), added hostile-output/scrollback stress
  tests, bounded notification fragments/title/body, OSC 8 URI, OSC 7 cwd and
  OSC 133 command state, trimmed idle poll work (reply locks only on data,
  300 ms active backoff) and documented performance/quality smoke checklists in
  `docs/PERFORMANCE.md` and `docs/QUALITY.md`; added `packaging/smoke.sh` for
  CLI/desktop/.deb smoke checks.
- **Event-driven idle wake**: PTY/serial readers and IPC now wake the poll task
  (`spawn_reader_with_wake`), idle housekeeping timer relaxed from 40 ms to
  100 ms; local steady-state idle measured ~1.3% → ~0.7% CPU and 28 → 13
  context switches/s with immediate output wake.
- **Smoke coverage**: added `packaging/smoke-gui.sh` (real app over IPC with
  isolated config/session: tab lifecycle, send-text, toggle, session
  save/restore) and `packaging/smoke-apps.sh` (headless PTY smoke for installed
  htop/less/vim/nvim/tmux/fzf); fixed `-e` command launches keeping the command
  name instead of reverting the tab title to the default shell.
- **Update version comparison**: update checks now compare semantic version
  numbers (newer/equal/older, prerelease vs release) instead of plain string
  inequality, so a newer local build is not told an older release is an update.
- **Phase 1 validation**: executed and recorded the local validation matrix
  (277 tests, packaging/desktop/.deb smoke, live update check, Wayland + X11 GUI
  IPC/session smoke, transparency/blur startup, htop/less/vi/nano PTY
  conformance, startup/TCP runtime smoke, idle CPU/RSS and headless benchmark
  measurements); added `vi`/`nano` to `smoke-apps.sh` and documented
  environment-skipped checks in `docs/QUALITY.md`.
- **Raw TCP profiles**: added `Profile.tcp = "host:port"` (trimmed/normalized,
  `is_tcp()`), direct `TcpStream` pane with 3 s connect timeout/reader wakeups,
  TCP write/drain handling, Profile form TCP target field (+ exclusivity/format
  validation), preview/save-profile support and connect/reader tests.
- **Tiling layout presets**: added palette commands to re-arrange all panes in
  the active tab into equal Columns, Rows, a 2-column grid, or Main + stack
  (spawns a second pane when applying Main + stack to a single pane), with
  split-tree unit tests.
- **Startup commands + broadcast input**: added top-level and per-profile
  `startup_commands` (sent on first OSC 133 prompt or 800 ms fallback; Profile
  form `\n`-separated editor/validation), and session-only broadcast input mode
  routing keyboard/paste/IME/IPC send-text to all panes in the active tab with
  palette action, `toggle_broadcast` key action, and clickable tab-strip
  `BROADCAST` indicator; tests and local startup smoke.
- **Mode 2027 grapheme clustering**: added DECSET 2027 state (reset on
  RIS/DECSTR, queryable via `Terminal::grapheme_clustering`); when active,
  printable text goes through a streaming UTF-8 decoder + Unicode grapheme
  segmentation, writing clusters as one base cell + zero-width tail with wide
  promotion for emoji/modifier/flag/VS16 clusters, cross-chunk ZWJ/regional
  indicator hold, and preserved combining marks; tests cover skin tone, ZWJ
  family, flag, variation-selector width, split UTF-8/combining and ASCII.
- **OSC 66 text sizing**: parses `s`/`w`/`n`/`d`/`v`/`h` metadata (bounded
  validation); reserves scaled cells, hides base text, advances cursor by the
  scaled block width, stores anchored blocks with palette-resolved style, and
  paints scaled/aligned overlays in the view; reset/clear-scrollback handling
  and tests. Multi-cell editing semantics remain approximate for now.
- **Output triggers**: added `[[triggers]]` config (regex `pattern`,
  `action = notify|bell|attention`, `title`/`body` with `$0`..`$9` capture
  interpolation, `enabled`), bounded ANSI-stripped per-pane line scanner with
  2 s per-trigger cooldown, notifications/bell/attention dispatch, trigger
  editor form + validation + Settings General/palette entry, config/app tests.
- **OSC 1337 iTerm2 integration**: parses `SetUserVar` (base64 values, bounded
  map), `SetBadgeFormat` (base64, user-var interpolation, tab-strip badge chip
  with sanitisation), `CurrentDir`, and `RequestAttention` (requests window
  attention without audible bell); reset clears state; VT and display tests.
- **Smart selection**: double-click now selects URLs/paths/emails/IPs/words
  smartly (delimiter/trailing-punctuation aware), triple-click selects the line
  to its last non-blank cell; added `Terminal::select_range` for inclusive
  multi-row ranges and unit tests for smart spans/range selection.
- **Symbol maps**: added `[font.symbol_map]` (Unicode ranges like
  `U+E0A0-U+E0A3` or comma-separated ranges -> font family); view splits styled
  runs per symbol family and shapes mapped glyphs with that family, cache keys
  include the map; Font form field/validation and config parser/normalize tests.
- **Minimum contrast accessibility**: added `[font] minimum_contrast`
  (1.0 = off, clamped 1.0..=21.0); VT resolves cells and blends foreground
  toward white/black via binary search until WCAG contrast against the cell
  background is met (best endpoint if impossible), leaving strong cells
  untouched; config normalization, VT tests, Font form field/validation and
  Appearance summary.
- **Per-style font families**: added optional `[font] bold_family`,
  `italic_family`, `bold_italic_family`; view selects them per cell style (with
  bold-italic fallback chain, shaping cache keyed by family) and Font form
  exposes the fields; config normalize tests.
- **Follow-system light/dark themes**: added built-in `one-light` theme and
  `[theme] follow_system`, `light`, `dark` config fields; window appearance
  observer updates all panes live when the OS switches appearance; palette
  command + Appearance toggle/status and Theme form fields (manual theme
  selection turns follow-system off); config normalize/resolution tests.
- **DECALN semantics**: `ESC # 8` now also homes the cursor, clears origin
  mode and resets scroll margins (in both the tap and emulator scroll region);
  added unit test and expanded gated esctest2 CI subset to 160 passing tests.
- **Shell integration audit**: bash/zsh/fish integration scripts are now
  idempotent when sourced twice; zsh `ZDOTDIR` wrappers expose the real
  `ZDOTDIR` while sourcing user config files and restore the wrapper afterward;
  remote `buff` bootstrap/status/uninstall resolve
  `${XDG_CONFIG_HOME:-$HOME/.config}` consistently (including fish config) and
  fish prompt wrapping handles a missing original prompt. Added bash runtime
  idempotence test and wrapper content tests.
- **Combining marks preserved**: `StyledCell` now carries attached zero-width
  characters (`Option<Arc<str>>`); combining marks and variation selectors are
  kept through `lines()`, `row_text()`, scrollback export, OSC 133 command
  text, selection text and view shaping/accessibility instead of being dropped.
  Added VT/view tests; emoji modifier/ZWJ clustering remains documented P2.
- **VT scroll-region movement**: CUU/CUD/CNL/CPL now clamp to DECSTBM
  top/bottom margins when starting inside the region (and to screen edges
  outside it), matching xterm regardless of origin mode; DECSTBM tracking
  resets on RIS/DECSTR/resize. Expanded gated esctest2 CI subset from 124 to 158
  passing tests (4 known bugs, 0 failed).
- **Kitty keyboard edge cases**: added keypad and media functional-key
  codepoints (KP_0–9, operators, navigation, media/volume keys), legacy keypad
  aliases, dead-key suppression while composing, single-codepoint compose
  encoding (including report-all-keys mode), and multi-codepoint compose
  pass-through without dropping combining marks; added tests. Documented GPUI's
  Linux keypad-prefix limitation in the manual keyboard matrix.
- **Wayland global hotkey portal**: on Wayland, the configured toggle hotkey is
  registered through `org.freedesktop.portal.GlobalShortcuts` (`ashpd`, same
  D-Bus connection as host-app registration `com.aspik.terminal`), with chord →
  XDG trigger translation, background portal session/event listener and
  compositor-shortcut fallback guidance; X11/macOS keep `global-hotkey`.
  Added `docs/PLATFORM.md` documenting Wayland portal behavior and macOS
  Secure Keyboard Entry/native menu/tray/dock evaluation outcomes.
- **VT conformance**: implemented DECSTR soft reset (replayed as standard reset
  sequences because vte does not dispatch it) and DECRQCRA rectangle checksum
  replies; expanded gated `esctest2` CI subset to 124 passing tests and made CI
  fail on esctest failure summaries instead of trusting exit code 0.
- **Packaging metadata**: added AppStream metainfo
  (`com.aspik.terminal.metainfo.xml`), installed it in `.deb`/AppImage layouts,
  validated desktop/AppStream metadata in a new CI `packaging metadata` job and
  `packaging/smoke.sh`.

- **OSC 22 pointer shape**: parses `OSC 22;<shape>` (default clears), maps common
  CSS/xterm cursor names to GPUI cursor styles (text/pointer/crosshair/grab/
  resize/not-allowed/etc.), resize edges still take precedence; reset clears.

- **Conformance/font test expansion**: esctest2 CI subset now covers cursor
  moves, erase/insert/delete, scroll regions, origin/autowrap/IRM; added
  wide/flag/ZWJ/combining Unicode robustness test and kitty functional-key
  (caps lock/menu/F1/F35) assertions. Documented ZWJ clustering limitation.

- **Update-check CLI + platform notes**: `aspi-k --check-updates` validates the
  live release/asset path non-interactively; README documents Linux/Wayland,
  macOS, Windows and update-channel behavior.

- **Session logging**: palette Start/Stop session logging writes raw pane output
  to `<config-dir>/logs/aspi-k-<timestamp>-<pid>.log`; tab strip shows `REC`.
- **Scrollback export**: `Terminal::scrollback_text()` + palette Export scrollback
  to file… (path prompt, parent dirs created).

- **Remote shell-integration polish**: `buff status-remote` (inspect remote
  scripts + rc hooks) and `buff uninstall-remote` (remove scripts/hooks + local
  setup markers); `ASPI_CONFIG` env override now honoured by config lookup and
  propagated to spawned shells/helpers.
- **P0 robustness tests**: oversized OSC payload bounded recovery and 5000-line
  scrollback cap/snapshot sanity tests.

- **Font OpenType feature overrides**: `[font] features = ["+ss01", "-calt", "smpl=2"]`
  parsed/validated/normalized; font form Features field; GPUI shaping cache key
  includes active feature tags; ligatures toggle still forces `calt=0`.

- **Per-user desktop integration**: `aspi-k --install-desktop` / palette **Install
  desktop entry and icons** writes `~/.local/share/applications/aspi-k.desktop`
  (Exec points at the current binary) + hicolor icons 16–1024px and refreshes
  desktop/icon caches when tools exist.

- **Keyboard copy mode** (`Ctrl+Shift+B`, palette): vi-style navigation
  (`h/j/k/l`, arrows, `0`/`$`, `g`/`G`, `w`/`b`), `v` re-anchor, `y`/Enter
  copy, `q` keep selection, `Esc` clear, overlay status hint.
- **OSC 133 command UX**: palette **Select last command output** (uses anchored
  command output range), palette prompt previous/next actions; `Terminal::select_command_output` with test.

- **Taskbar/dock progress**: active pane OSC 9;4 progress is forwarded to Linux
  docks via Unity `LauncherEntry` `Update` D-Bus signals (dash-to-dock/Plank/etc.);
  clears when progress ends/app quits. Other platforms are no-ops (no GPUI API).

- **Tab bar options**: `[tabs]` config (`position = top|bottom|hidden`,
  `compact`, `active_color`, `inactive_color`), Appearance settings controls
  (position cycle, compact toggle, colors form), and palette actions/commands.

- **Capability/query audit**: new DCS tap answers XTGETTCAP (`DCS + q`) with
  hex-encoded `TN`/`Co`/`RGB`/basic SGR caps or failure responses, and DECRQSS
  (`DCS $ q`) for SGR (`m`) and cursor style (` q`); XTWINOPS `CSI 16 t` cell
  size and `CSI 20/21 t` icon/title reports.

- **Recursive/multi-path transfer UI**: transfer form Local path(s) accepts
  directories and multiple quoted local paths (tar streamed over ssh into remote
  directory); downloads auto-detect remote directory vs file and extract
  recursively; preserves `-J` jump/args/port.

- **SSH jump hosts**: profile `jump = "[user@]host[:port]"` adds `-J` for SSH
  panes, tunnel profiles, tests and transfers; profile editor field + preview.
- **SSH tunnel reliability**: duplicate starts prevented; exited tunnels retry
  up to 3 times with 5 s backoff; notices report exits/restarts.
- **SSH diagnostics**: palette **Test SSH connection: <profile>** probes with
  `BatchMode=yes` + 5 s timeout and reports OK or the last stderr line.

- **Close confirmation**: closing tabs/panes/windows with running jobs now asks
  for confirmation (OSC 133 command state + Linux child-process fallback).
- **Bell/attention**: chime via system sound tools when `audible_bell` is on
  (Settings toggle); bells request OS window attention while unfocused.
- **IPC extension**: request/reply Unix-socket protocol; new `--list-tabs`,
  `--focus-tab <N>`, `--close-tab [N]`, `--close-window`; existing commands now
  wait for completion replies and report errors.

- **Local shell integration auto-injection**: bash (`--rcfile` wrapper sourcing
  `~/.bashrc` then integration), zsh (`ZDOTDIR` wrapper dotfiles preserving real
  dotfiles), and fish (`-C source`); scripts/wrappers written under
  `<config-dir>/shell/`. Login/custom-`-c` bash invocations are skipped.
- **Clipboard & selection polish**: mouse selection writes PRIMARY; middle-click
  pastes PRIMARY (fallback clipboard); new `copy_on_select` config + Settings →
  General toggle; multi-line clipboard pastes require confirmation.

- **Protocol query replies**: OSC 4/10/11/12 colour queries (and resets
  104/110/111/112) are answered using the active palette + terminal overrides;
  XTWINOPS CSI 14/18 size queries reply from real cell metrics; synchronized
  output DECSET 2026 coalesces repaints with a 120 ms safety flush.
- **CLI launch flags**: `-e/--command <CMD> [ARGS...]` (consumes remaining args),
  `-d/--working-directory <DIR>`, `--profile <NAME>`, `--title <TITLE>`; launch
  options open a one-shot tab instead of restoring the session and conflict
  cleanly with instance IPC flags.

- **Protocol completeness**: mouse encodings 1005 (UTF-8), 1015 (urxvt) and
  1016 (SGR-Pixels) are tracked/encoded; extra kitty functional keys
  (caps/scroll/num lock, print screen, pause, menu); desktop notifications via
  OSC 99 (chunked/base64), OSC 777 and OSC 9 wired to `notify-send`/`osascript`.
- **Link/path hints mode** (`Ctrl+Shift+H`, palette): overlays labels on visible
  OSC 8 links, URLs and existing local paths; label typing opens the target.
- **`buff` helper CLI**: `buff ssh` (remote aspi-k shell-integration bootstrap
  over `/bin/sh -s` with `BatchMode=yes` and per-destination marker cache, then
  execs system `ssh`), `buff setup-remote`, and `buff transfer` recursive
  `scp -r` wrapper. SSH profiles now spawn `buff ssh`; deb/AppImage/DMG install a
  `buff` alias/symlink.
- **Instance IPC**: `--new-tab [PROFILE]`, `--new-window`, and `--send-text
  <TEXT>` alongside `--toggle` over the Unix socket; fixed a double-entity-borrow
  panic when toggling a window from the poll task.

- **Icon placement**: X11 windows now set the embedded buffalo icon via
  `WindowOptions.icon`; all windows set `app_id = "aspi-k"` and the app identity;
  `.desktop` gains `TryExec`/`StartupWMClass`; Linux tray exposes ARGB
  `IconPixmap`s (32/64/256px) in addition to `IconName`; deb/AppImage install the
  full hicolor 16–1024px set; DMG uses the 1024px source for `.icns` generation
  and adds a `.VolumeIcon.icns` volume icon.

- **esctest2 CI integration**: conformance job clones ThomasDickey/esctest2 and
  runs cursor/erase/insert/delete/save-restore tests headlessly through the
  existing PTY conformance bridge (Python 3 fork of gnachman esctest).

- **Full auto-update**: release check parses GitHub release assets with
  serde_json and picks `aspi-k-<target>.tar.xz`; **Install update: <tag>** downloads
  via curl, verifies SHA-256 (`sha2`; release asset digest or `.sha256` sidecar),
  extracts with tar, and atomically replaces the running binary (Linux x86_64,
  macOS x86_64/arm64). Background job status shown in settings notice banner.
- **Global hotkey**: new `[window] hotkey` config (global-hotkey syntax) registered
  at startup with `global-hotkey`; events toggle the window through the existing
  toggle flag; palette **Set global hotkey…** form; normalized/validated config.
- **Linux system tray**: minimal StatusNotifierItem via `zbus` blocking thread
  (Id/Title/Status/Category/IconName, Activate -> toggle window); quietly
  skipped when no watcher/session bus.
- **SFTP-style remote transfers**: palette download/upload commands for focused
  SSH profiles stream single files over system `ssh` (`cat`), preserve profile
  args/port, quote remote paths safely, expand `~`, run in a background thread,
  and report results in the notice banner.

- **Serial profiles**: `Profile.serial` / `Profile.baud` open a raw serial port
  directly (`serial2`, already in the dependency graph) as a tab pane; palette/
  settings forms expose Serial device/Baud fields; reader thread feeds the VT;
  pane writes go to the serial port; save-profile captures device + baud.
- **SSH port forwarding**: `Profile.forwards` (`L`/`R`/`D` specs) + palette
  **Start SSH tunnels: <profile>** / **Stop SSH tunnels**; background `ssh -N`
  processes with profile args/-p, torn down when the window closes; forms and
  tests validate specs and arg construction.
- **SSH connection groups**: `Profile.group` shown in profile picker and
  settings rows; profile picker previews serial/ssh/tunnel summaries.
- **Update-check scaffold**: palette **Check for updates (GitHub)** runs `curl`
  in a background thread, parses `tag_name` with serde_json, reports up-to-date
  or available tag in a settings notice banner.
- **Single-instance toggle**: Unix socket at `<config-dir>/aspi-k.sock`;
  `aspi-k --toggle` activates the primary window (or minimizes it when active);
  `--help` documents it.
- **Packaging polish**: DMG builds a proper `aspi-k.app` bundle (Info.plist,
  icon generation via `sips`/`iconutil`, Applications symlink); deb installs
  shell-integration scripts, gains `Installed-Size`, `Recommends: xdg-utils`,
  and `postinst`/`postrm` desktop-database/icon-cache hooks.
- **Conformance tests**: DECSC/DECRC, EL/CUP, alternate-screen restore tests
  added to the matrix (6 integration tests).

### Added
- **Settings panel**: tabbed General / Profiles / Appearance / Keys views.
  - Profile CRUD editor: create, edit, rename, delete, set default; shell, args,
    cwd and env fields.
  - Font family and fallback-list editor.
  - Theme import path and color-override editor (foreground, background, cursor,
    selection, 16 ANSI colors) with validation before saving.
  - Keybinding editor: rebind by capturing a chord, unbind, or reset to defaults.
  - "Open config" button and visible config load/save/validation errors.
  - `settings` now defaults to `Ctrl+,`.
- **Terminal protocol**: OSC 52 clipboard support (writes always; reads opt-in via
  `clipboard_read`, 1 MiB limit); kitty keyboard protocol (flags, query replies,
  event types on press/repeat/release, alternate keys, associated text); rich
  OSC 133 command blocks (command text, prompt/output anchors, exit code).
- **Conformance/fuzzing**: headless pty conformance runner example (`aspi-k-vt
  --example conformance`) wired for `vttest` in CI (esctest CLI accepted when
  installed); `fuzz/` cargo-fuzz target for the VT/OSC parser.
- **Settings**: General page toggle for OSC 52 clipboard reads.
- **Accessibility**: `TerminalView` now has a stable element id and exposes an
  AccessKit `Role::Terminal` node whose value is the visible screen text
  (AccessKit is already provided by GPUI); tabs/tab strip, window controls,
  settings dialog/tabs/switches/forms, profile/keybinding buttons, profile
  picker, command palette and pane menu now expose roles, labels and
  selected/toggled state.
- **UX & efficiency**: adaptive poll loop (8 ms while active, 40 ms idle; 2 s
  session-save cadence; no cursor-blink wakeups when hidden); release `dist`
  profile strips symbols; OpenType ligature toggle (`[font] ligatures`, settings
  Appearance toggle); reopen closed tab (`Ctrl+Shift+R`), duplicate tab, pane
  maximize (`Ctrl+Shift+M`); visual bell tab indicator; OSC 133 command output
  extraction (`Terminal::command_output()`) with palette entries to copy the last
  command, copy its output, or scroll to its output; middle-click tab close;
  shell-style quoted profile args in the editor; only the primary window restores
  and writes the saved session (secondary windows no longer clobber it or quit the
  whole app when their last tab closes).
- **Branding**: new water buffalo application icon (`packaging/aspi-k.png`, with
  256/1024 variants and the 2048 source), wired into the desktop entry and
  deb/AppImage/DMG packaging.
- **CLI & About**: `--help`/`--version` flags handled before GPUI starts; version
  line in the settings header and an About row with AGPL/source link.
- **Theme importers**: iTerm2 `.colorschemes` plist, Windows Terminal JSON
  (`schemes` array or single scheme), and base16 scheme files, alongside kitty
  and alacritty; unit-tested and routed through `[theme] import`.
- **Release packaging**: local scripts for `.deb` (`dpkg-deb`), `.AppImage`
  (`appimagetool`), and `.dmg` (`hdiutil`), plus a `Release packages` workflow
  that publishes them on GitHub Releases and notarises DMGs when Apple secrets
  are configured; notarisation documented.
- **SSH profiles (first slice)**: `Profile.ssh = "[user@]host[:port]"` launches
  system `ssh` on the pty; optional `Profile.remote_command` runs a command after
  connecting; extra profile `args` are ssh options; profile CRUD form, picker,
  settings/save-profile and session restore support SSH targets.
- **Keys editor**: duplicate chord warnings in the Keys page.
- **Settings live validation**: open profile/font/theme forms show amber inline
  warnings before saving — duplicate profile names, unterminated/escaped args,
  malformed env/ANSI lists, invalid hex colors, empty font family, and missing
  or unparsable theme import files.
- **CLI `--config <PATH>`**: config path override (with `~` expansion); session,
  layouts and `windows/` files are stored next to the chosen config file.
- **Shell integration scripts**: `shell/aspi-k.{bash,zsh,fish}` embedded in the
  binary; palette/Settings action writes them to `<config-dir>/shell/` and opens
  the folder. Scripts emit OSC 7 + OSC 133 A/B/C/D marks + exit codes.
- **Regex search**: `Terminal::search_with_regex_options(..., regex_mode)` using
  Rust regex syntax (case-insensitive/whole-word combine); Find box `Ctrl+R`
  toggles regex with `[.*]` indicator; invalid regexes yield no matches; tests
  added.
- **Profile reordering**: `Config.profile_order: Vec<String>` controls picker/
  palette/settings order (normalized on load; unknown/duplicate names dropped,
  missing profiles appended sorted); Settings → Profiles rows gain ↑/↓ buttons;
  delete/duplicate/save/import maintain order. Tests added.
- **Session paths + copy line + search history**: palette actions “Open session
  folder” / “Copy session path” and “Copy current line” (`copy_current_line`
  unbound action); Find box ↑/↓ recalls up to 20 recent queries (deduped), typing
  resets history cursor.
- **Conformance matrix**: new `crates/vt/tests/conformance_matrix.rs` integration
  tests for DEC private mode matrix (mouse/SGR/alt-screen/DECTCEM/DECSCUSR/
  bracketed paste/focus/DECCKM) and wide-glyph exact-fit, margin wrap, overwrite
  and combining-mark edges.
- **Search options**: `Terminal::search_with_options(query, case_sensitive,
  whole_word)` with word-boundary checks (`alphanumeric`/`_`); Find overlay shows
  `[Aa]` / `[W]` indicators and `Ctrl+W` toggles whole-word. Tests added.
- **Search case toggle**: `Terminal::search_with_case(query, case_sensitive)`; Find
  overlay shows `[Aa]` when active and `Ctrl+I` toggles case sensitivity while
  typing (re-runs search); default remains case-insensitive.
- **Config/layouts path actions**: palette entries “Copy config path”, “Open
  layouts folder” and “Copy layouts path”. Added VT tests for SGR dim/hidden and
  SGR attribute resets (22/23/24/29).
- **Focus reporting (DECSET 1004)**: `Terminal::focus_reporting()` reports mode
  1004; window focus in/out subscriptions send `ESC[I` / `ESC[O` to the active
  pane when enabled; tested mode toggle.
- **DECCKM application cursor keys**: `Terminal::application_cursor_keys()`
  reports `CSI ?1h/l`; legacy key encoding sends SS3 (`ESC O A/B/C/D/H/F`) for
  arrows/home/end while active (CSI otherwise); kitty protocol path unchanged.
  Added VT DECCKM test + app encoding test.
- **Confirmations + config folder**: generic `AlertDialog` confirmation flow
  (Enter/Esc or Cancel/Confirm buttons) used for “Reset configuration to
  defaults…” (palette + Settings → General) and overwriting an existing layout
  when saving; palette “Open config folder” action opens the config directory.
- **Profile export/import**: `config::export_profiles` writes a compact
  config-compatible `[profiles.<name>]` TOML file and `import_profiles` reads it
  back with strict schema checks; palette + Settings → Profiles buttons; imported
  profiles replace same-named ones, new ones are added and persisted.
- **Config normalization**: `Config::normalize()` runs on load, clamping font
  size (6–72), scrollback (≤100k), window opacity (0.2–1.0, NaN→1.0), repairing
  blank font family, trimming/filtering fallbacks, and clearing blank shell/
  default profile/layout fields.
- **SGR rendering fix**: `vt` now maps all `alacritty_terminal` underline flags
  (single/double/curly/dotted/dashed) to `Style.underline`, and the view passes
  underline + strikethrough styles into GPUI `TextRun`s (previously neither was
  painted); added combining-mark and SGR colon underline/truecolor tests.
- **Layout export/import**: Layouts settings page + palette gain export/import
  prompts; import validates file existence/non-empty layouts and merges by name
  (imported replaces same-named in place, new appends); `session::merge_layouts`
  helper tested.
- **Palette polish + conformance**: palette can clear the selection
  (`clear_selection` action, unbound) and open specific Settings pages directly
  (General/Profiles/Appearance/Layouts/Keys). Added VT tests for wide characters
  wrapping from the right margin and SGR colon-form truecolor (`38:2::R:G:B`).
- **Config export/import**: palette actions and Settings → General buttons
  "Export config…" / "Import config…" open a path prompt (`~` expansions);
  export writes current config via `config::save`, import validates file
  existence, TOML parsing and theme resolution before applying + persisting to
  the live config path; errors show inline in the prompt.
- **Palette swatch editing**: clicking any palette preview swatch (bg/fg/cursor/
  selection/ANSI) opens the theme editor with the matching field focused; label
  text now reads “Edit … #hex”. Added DECSC/DECRC and HTS tab-stop VT tests.
- **Reset/copy screen + conformance tests**: `Terminal::reset()` performs a full
  RIS reset (grid, scrollback, modes, OSC palette/tap state, title, bells,
  clipboard queues); palette action + bindable `reset_terminal`. Palette action
  `copy_screen` copies the visible screen text. Added tests for DECOM origin
  mode, IRM insert mode, and alt-screen cursor/text restore.
- **Select all + conformance tests**: `Terminal::select_all()` selects the whole
  buffer (scrollback + visible screen); palette action + `select_all` bound to
  `Ctrl+Shift+A`. Added VT tests for DECAWM overwrite behaviour, DECSTBM scroll
  regions and wrapped-line reflow on resize.
- **Clear scrollback**: `Terminal::clear_scrollback()` purges history while
  keeping the visible screen and rebasing/dropping OSC 8 links, OSC 133 prompts
  and command blocks; palette action + `clear_scrollback` bound to `Ctrl+Shift+K`
  by default.
- **Split manipulation**: `SplitTree::rotate_parent` toggles the focused pane's
  parent split between horizontal/vertical; `SplitTree::resize_pane` grows/shrinks
  the focused pane's share (clamped 8–92%); palette entries plus bindable
  `grow_pane`, `shrink_pane`, `rotate_split` actions (unbound by default).
- **Pane swap + profile duplicate**: swap focused pane with its visual neighbour
  via palette entries or bindable `swap_pane_next` / `swap_pane_prev` actions
  (leaf positions swap while pane ids/contents stay intact; `SplitTree::swap_leaves`
  tested); Settings → Profiles rows have a Duplicate button creating
  `name-copy`, `name-copy-2`, … profiles.
- **Layouts settings page**: new Settings → Layouts tab lists saved layouts with
  Load / Set Default / Rename / Delete, Save current layout as…, and a reset to
  “last session” launch behavior.
- **Appearance preview + fuzz CI**: Appearance settings renders the active
  palette as accessible color swatches (bg/fg/cursor/selection + 16 ANSI);
  `.github/workflows/fuzz.yml` runs the `vt_feed` fuzz target weekly/manually.
- **Window actions**: command palette entries for minimize window, maximize/
  restore (zoom) window, and toggle fullscreen; bindable `minimize_window`,
  `maximize_window` and `toggle_fullscreen` actions (unbound by default).
- **Palette/config actions**: command palette can load, set default, **rename**
  and delete saved layouts (rename/delete update `default_layout` when needed;
  renaming onto an existing name replaces it in place), reload configuration
  immediately (shared `apply_config` path with hot reload), and open the config
  file.
- **Window geometry persistence**: session files now store an optional leading
  `window x y w h maximized` line; primary and secondary windows open at their
  saved size/position/maximized state where supported (Wayland may ignore
  position), with backward-compatible parsing of old session files.
- **Font picker**: Appearance → Font → Choose… opens a keyboard/mouse
  `ListBox` of installed monospace-ish families (plus the current family) from
  GPUI's font list; also available from the command palette (`Choose font…`).
- **Tab context menu**: right-click a tab for Rename Tab… / Duplicate Tab / New
  Tab / Close Tab (mouse + keyboard navigation, accessible menu/menu-item roles).
- **Window transparency/blur**: new `[window] opacity` (0.2–1.0) and `blur`
  settings with Appearance controls; translucent backdrop delegates to GPUI
  `WindowBackgroundAppearance::{Transparent,Blurred}` and the terminal view
  skips its opaque background quad so the compositor shows through (where
  supported by the compositor).
- **Multi-window session restore**: each secondary window saves its layout to
  `$XDG_CONFIG_HOME/aspi-k/windows/window-N`; all saved secondary windows reopen
  on launch; closing the primary window quits gracefully and `on_app_quit` saves
  every window; closing a secondary window removes its saved file.
- **Tab titles**: rename current tab from the command palette (`rename_tab`
  action, unbound by default); empty title resets to automatic; custom titles
  persist in the session/layouts format via a backward-compatible `(titled ...)`
  node; duplicate tab copies the title.
- **Dirty-row tracking**: `aspi-k-vt` exposes emulator damage (`take_damage`,
  `DirtyRow`, `Damage`) and incremental `update_snapshot`; the app re-snapshots
  only damaged rows; `aspi-k-view` keeps a shared per-row prepared-run cache and
  reports rows rebuilt/frame in `ASPI_STATS`; bench example measures incremental
  snapshot; CI perf smoke job reports throughput.

## [0.1.0] - 2026-12-16

### Added
- **Packaging**: `cargo-dist` config (`dist-workspace.toml`) and generated GitHub
  release workflow for Linux x86_64 and macOS arm64/x86_64 tarballs plus a shell
  installer; version bumped to 0.1.0.
- **Terminal core**: `alacritty_terminal`-backed grid and scrollback, selection,
  copy/paste, bracketed paste, mouse reporting, cursor shapes/blink, search,
  scrollbar (click/drag), font fallback (`[font] fallbacks`), font zoom, IME input.
- **Tabs**: new/close/cycle/`Alt+1..9`, OSC 0/2 titles, drag-reorder, right-click
  pane menu, profile picker for new tabs.
- **Splits**: split right/down, close pane, focus navigation, equal-size
  rebalancing on split and close, draggable 4px dividers (ratios 8–92%).
- **Command palette** (`Ctrl+Shift+Space`): fuzzy launcher over tabs, profiles,
  splits, close pane, themes, settings, layouts, new window.
- **Configurable keymap**: `[keys]` action→chord overrides with unbinding.
- **Settings panel**: theme, font size, scrollback, default profile, default
  layout, save-profile; writes through to `config.toml`.
- **Profiles**: shell/args/cwd/env in config, default profile, "save current shell
  as profile" from the settings panel or command palette.
- **Themes**: four built-ins, hex overrides, kitty `.conf` and alacritty `[colors]`
  importers (`[theme] import`).
- **OSC support**: OSC 7 cwd tracking; OSC 8 hyperlinks (underline, Ctrl+click to
  open); OSC 133 prompt marks (jump with `Alt+Shift+Up/Down`, non-zero exit badge
  on the tab); OSC 9;4 progress badge.
- **Sessions & layouts**: automatic session restore (tabs, splits, profiles, cwd);
  named layouts (`~/.config/aspi-k/layouts`) with save/load and selectable
  `default_layout`.
- **Windows**: multi-window (`Ctrl+Shift+N`), titlebar double-click
  maximize/zoom, client-side resize zones.
- **Benchmark example**: `cargo run --release -p aspi-k-vt --example bench`.
- Legal and launch docs: `ARCHITECTURE.md`, `ROADMAP.md`, `CONTRIBUTING.md`,
  `GOVERNANCE.md`, `CLA.md`, `SECURITY.md`, `TRADEMARK.md`, `CODE_OF_CONDUCT.md`.

### Changed
- Settings and layouts persist to `config.toml` / `layouts`; config hot reload is
  the single apply path.
- `README.md` roadmap and claims aligned with the implemented state.

### Deprecated

### Removed

### Fixed
- Typing: characters are sent once and on keypress — printable text comes from key
  events, the IME handler only carries commits and drops duplicate ASCII.
- Rendering: split panes collapse in small windows; run positioning after trimmed
  blanks shifted following runs one cell left (cursor looked one cell off).
- Window: max/fullscreen resize zones covered titlebar buttons and right-edge
  clicks; settings panel contrast/outside-click dismissal; titlebar double-click.
- CI: main runs are no longer cancelled by the concurrency group.

### Security

[Unreleased]: https://github.com/aspi-k/aspi-k/compare/v0.5.0...HEAD
[0.5.0]: https://github.com/aspi-k/aspi-k/releases/tag/v0.5.0
[0.4.0]: https://github.com/aspi-k/aspi-k/releases/tag/v0.4.0
[0.3.0]: https://github.com/aspi-k/aspi-k/releases/tag/v0.3.0
[0.2.3]: https://github.com/aspi-k/aspi-k/releases/tag/v0.2.3
[0.2.2]: https://github.com/aspi-k/aspi-k/releases/tag/v0.2.2
[0.2.1]: https://github.com/aspi-k/aspi-k/releases/tag/v0.2.1
[0.2.0]: https://github.com/aspi-k/aspi-k/releases/tag/v0.2.0
[0.1.0]: https://github.com/aspi-k/aspi-k/releases/tag/v0.1.0
