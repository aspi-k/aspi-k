# Quality and robustness checklist

This checklist is the P0 quality baseline. Automated pieces run in CI; the manual
matrix below lives outside CI until a GUI/display runner is available.

## Automated gates

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --release -p aspi-k-vt --example bench
cargo build --release -p aspi-k
packaging/smoke.sh target/release/aspi-k
packaging/smoke-apps.sh
# requires X11/Wayland display:
packaging/smoke-gui.sh target/release/aspi-k
```

CI additionally runs `vttest` and a 160-test `esctest2` subset headlessly
through `aspi-k-vt`'s conformance example. The esctest step checks its logfile
for `TESTS FAILED` and fails the job instead of only checking process exit.
The subset excludes tests requiring left/right margins (DECLRMM/DECSLRM), DECSCA
protection, DECSCL, reverse-wraparound edge cases and other features aspi-k does
not implement; the excluded list is explicit in `.github/workflows/ci.yml`.
It includes top/bottom DECSTBM scroll-region clamping for CUU/CUD/CNL/CPL. `packaging/smoke-gui.sh` launches the real
app with isolated config/session dirs and exercises IPC (`--list-tabs`,
`--new-tab`, `--focus-tab`, `--send-text`, `--close-tab`, `--toggle`,
`--close-window`), invalid-tab errors, and session save/restore across restarts.

Automated robustness coverage includes:

- oversized OSC/OSC 52/DCS/APC payload recovery and bounded state
- partial OSC 99 fragments, notification truncation, oversized OSC 8 URI/cwd/
  OSC 133 command limits
- capped scrollback (10k lines) with snapshot, search, export and select-all
- large bracketed paste preparation
- malformed session/workspace lines, session/window geometry round trips
- unicode ZWJ/flag/combining edge cases, combining marks/variation selectors
  preserved through snapshots/exports/shaping/accessibility, smart double/triple
  click selection spans, output trigger ANSI stripping/captures/cooldown/form
  validation, raw TCP connect/reader/form tests, layout preset arrangements,
  startup command form/config + broadcast routing helpers, mode 2027 grapheme clusters (emoji/ZWJ/flags/VS16/split UTF-8),
  OSC 66 metadata/cursor/block tests, OSC 1337 user
  vars/badge/attention, shell integration
  idempotence/zsh real-ZDOTDIR
  wrappers/remote XDG hook paths, kitty key encoding
  (keypad/media functional keys, dead-key suppression, single/multi-codepoint
  compose), OSC 22 pointer shape, synchronized output, protocol queries,
  auto-update throttle/stamp handling, config v2/v3 migration, stateful workspace
  runtime-state round-trips/referenced-pane cleanup/export stripping, Cloud Sync
  snapshot TOML/content-hash round-trips, GitHub repo-reference parsing,
  OAuth Device Flow device-code/token parsing, rotating refresh-token response
  parsing, OAuth error mapping, auto-repo private/default-branch parsing,
  shell-history parsing/formatting (bash/zsh/PowerShell/fish), per-pane history
  preservation/replacement and synced-seed materialization, local-base review
  plans (full restore, selective config/workspace/tab/pane apply, conflicts,
  off-by-default deletions, shell_env preservation, restore-deleted) and
  three-way/base-anchored history merges including the 5000-command cap

## Real-application smoke matrix

Run `packaging/smoke-apps.sh` for the headless PTY subset (installed `htop`,
`less`, `vi`, `vim`, `nvim`, `nano`, `tmux`, `fzf`; missing tools are skipped). Then run the
app on a real display and verify interactively in each program:

- `vim` / `nvim`: colors, cursor shapes, alt-screen, resize, mouse, copy/paste
- `tmux`: panes, status line, resize, scrollback, truecolor
- `htop`: live updates, function keys, resize
- `less`: scroll/paging, search, resize
- `fzf`: interactive filtering, SIGWINCH, control keys
- shell integration: OSC 133 prompt marks, command selection, cwd restore,
  exit codes
- keyboard edge cases: dead keys/compose input, keypad with numlock on/off,
  media keys where the desktop delivers them (note: GPUI Linux strips the
  physical `kp_` prefix, so keypad events can arrive as regular key names)
- clipboard: OSC 52 store/load, bracketed paste, multi-line paste confirm,
  primary selection/middle-click where applicable
- Windows (`windows-latest` CI): PowerShell 7 / Windows PowerShell / cmd.exe panes,
  ConPTY output/resize/Ctrl+C, per-pane PSReadLine history, cwd/env/conda restore,
  config under `%APPDATA%`, open path/URI handling, IPC CLI commands, updater
  extraction/replace flow, PowerShell installer packaging, Start Menu shortcut,
  hotkey/tray/notification/bell helpers; taskbar progress and real-hardware
  window/transparency/IME checks remain pending.
- settings panel: check every page (General/Workspaces/Cloud Sync/Appearance/Profiles/Keys)
  at default and small window sizes — action buttons and switch values must stay
  inside the panel, full labels visible, font picker opens and option clicks apply
- tabs/splits: focus switching, wheel/touchpad scroll over an unfocused pane
  scrolls that pane only, close confirmation with running jobs, layout
  save/apply, session restore across multiple windows; drag each divider of a
  4-pane nested layout while output is streaming and verify the panes resize
  in place (no duplicated/frozen pane or ghost frame) and the PTY grid updates
- cloud sync: sign in with GitHub Device Flow once, verify private
  `aspi-k-settings` repo auto-creation/branch detection and initial Push on
  empty cloud; on a fresh config directory verify the full-restore review
  popup, selective workspace/tab/pane tick/untick and per-pane Up-arrow history
  in saved workspaces; verify startup/manual review popups, conflicts and
  off-by-default deletions, live-pane history merge, Push conflict review /
  Overwrite cloud force path, pre-close push/close/restore-deleted popup,
  advanced custom repo/PAT setup, Check cloud status/badges, Sign out, and
  token refresh after expiry/restart where testable
- persistence: run commands in shells, close the window, reopen and verify both
  colored scrollback history and bash up-arrow history survive; verify separate
  panes keep separate up-arrow histories; verify restored panes reactivate their
  conda/venv env (`restore_shell_env` is on by default) and saved/default
  workspaces restore pane history, scrollback and env; verify a maximized or
  fullscreen window shows the text/OSC 22 pointer inside panes (not resize
  arrows)

## Window/compositor matrix (manual)

- Wayland and X11 sessions where available
- single and multiple monitors, mixed DPI
- window resize edge/corner drag, maximize, fullscreen, minimize/restore
- transparency/blur enabled and disabled
- global hotkey/tray behavior on the target desktop environment
  - Appearance: toggle OS dark/light mode with `[theme] follow_system = true`;
  palette should follow without restarting; manual theme selection disables it.
- Wayland: first bind should show the GlobalShortcuts portal dialog; denying
    it should log a clear fallback message; `aspi-k --toggle` works via
    compositor shortcut; test both X11 and native Wayland sessions
  - macOS: global hotkey works; Secure Keyboard Entry/native menu/tray remain
    evaluated/deferred per `docs/PLATFORM.md`

## Install/update smoke

Automated subset:

```bash
cargo build --release -p aspi-k
packaging/smoke.sh target/release/aspi-k
ASPI_SMOKE_NETWORK=1 packaging/smoke.sh target/release/aspi-k
```

`packaging/smoke.sh` validates the desktop entry and AppStream metadata when
`desktop-file-validate`/`appstreamcli` are installed, verifies `--version`,
isolated per-user `--install-desktop` (desktop file + hicolor icons), the `.deb`
layout (binary, `buff` symlink, desktop file, AppStream metainfo, icons, shell
scripts), and optionally the live `--check-updates` call. CI also runs the
`packaging metadata` job for these validators and `bash -n packaging/*.sh`.

Manual package/release checks:

```bash
# Debian package inspection
packaging/build-deb.sh target/release/aspi-k 0.5.0 /tmp/aspi-k-pkg
dpkg-deb -I /tmp/aspi-k-pkg/aspi-k_0.5.0_amd64.deb
dpkg-deb -c /tmp/aspi-k-pkg/aspi-k_0.5.0_amd64.deb

# Live update check against GitHub Releases
target/release/aspi-k --check-updates
# User-local fallback: simulate a non-writable system binary plus newer
# ~/.local/aspi-k/VERSION + bin/aspi-k; launching the system binary must exec
# the user-local copy (preserving `buff` invocation), while an equal/older
# marker must run the system binary.
```

- AppImage: exercise `packaging/build-appimage.sh` when `appimagetool` is
  available and check the AppDir binary, `buff` symlink, desktop file, icons.
- macOS DMG: built and downloaded in CI; verify mount, `.app` bundle, volume icon
  and Applications symlink.
- Record any skipped checks (network, compositor, missing tooling) in the PR or
  release notes rather than claiming coverage.


## Phase 1 validation record — 2026-12-19

**Host:** Linux x86_64, GNOME Wayland session (`DISPLAY=:0`,
`WAYLAND_DISPLAY=wayland-0`), Rust/Cargo 1.100.1, release binary rebuilt from
current `main`. No sudo/passwordless package installation available.

**Automated/CI-equivalent checks (local):**
- `cargo test --workspace --locked` — **277 passed, 0 failed** (app 84, config
  37, pty 11, themes 12, view 14, vt 113, vt integration 6).
- `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` —
  clean.
- `appstreamcli validate --no-net packaging/com.aspik.terminal.metainfo.xml`,
  `desktop-file-validate packaging/aspi-k.desktop`, `bash -n packaging/*.sh` —
  pass (also CI `packaging metadata`).
- `packaging/smoke.sh target/release/aspi-k` — pass (version, desktop install,
  `.deb` layout, validators).
- `target/release/aspi-k --check-updates` — `aspi-k 0.1.0 is up to date`.
- Extracted `.deb` into a temporary root and ran `usr/bin/aspi-k --version` and
  `--install-desktop` into throwaway XDG dirs — pass.
- `packaging/smoke-gui.sh target/release/aspi-k` — pass on **Wayland** and on
  **X11** (`env -u WAYLAND_DISPLAY XDG_SESSION_TYPE=x11`): launch, IPC
  list/new/focus/send-text/close-tab, invalid focus error, session save/restore,
  toggle, close-window.
- Transparency/blur startup smoke (`opacity=0.9`, `blur=true`): app launched,
  IPC responded, clean close; no stderr errors (visual blur not inspected).
- IPC `--new-window` accepted and app stayed healthy (secondary-window visual
  restore not independently asserted).
- `packaging/smoke-apps.sh` — PASS for `htop`, `less`, `vi`, `nano`; `vim`,
  `nvim`, `tmux`, `fzf` skipped (not installed on host).
- Startup command runtime smoke (top-level `startup_commands` touch marker) —
  pass.
- Raw TCP profile smoke with local Python TCP server (`--profile raw`,
  `--list-tabs` showed `tcp 127.0.0.1:<port>`) — pass.

**Measurements (local release build, development host, single run):**
- Headless benchmark: feed 51.6 MiB/s; full snapshot 0.06 ms/frame; dirty
  snapshot 0.06 ms/frame; scrollback 10,000 lines; search 9,939 matches in
  10.81 ms; export 592.4 KiB in 12.29 ms; select-all 13.87 ms; paste 976.6 KiB
  in 1.34 ms.
- Interactive idle (one shell pane, 4 s warm-up + 10 s window):
  **4 CPU ticks/10 s (~0.4% CPU), 133 voluntary context switches/10 s,
  112,156 KB RSS**.

**Not validated on this host (environment/tooling limits):**
- Multi-monitor and mixed-DPI layouts (single virtual display).
- Interactive visual checks for colors/mouse/copy/paste in `vim`/`nvim`,
  `tmux`, `htop`, `less`, `fzf` (no GUI automation/input tooling such as
  `xdotool`/`wtype`; headless PTY conformance passed for installed apps).
- Input-to-echo latency after idle and GUI frame time under large output (no
  input-injection tooling); idle CPU/RSS and headless throughput were measured.
- Wayland GlobalShortcuts portal consent dialog interaction (D-Bus
  `GlobalShortcuts` v1 and host-app registry interfaces verified present;
  consent requires user session interaction).
- Actual `dpkg -i` install (no sudo); validated extracted package + desktop
  installer instead. AppImage/DMG build/mount (no `appimagetool`/macOS host).
- macOS signing/notarisation (blocked on external Apple credentials/secrets).


## v0.2.0 release verification — 2026-12-19

- Tag `v0.2.0` pushed; Release workflow succeeded and published
  https://github.com/aspi-k/aspi-k/releases/tag/v0.2.0 (not draft/prerelease).
- Release assets verified:
  - `aspi-k-x86_64-unknown-linux-gnu.tar.xz` + `.sha256`
  - `aspi-k-x86_64-apple-darwin.tar.xz`, `aspi-k-aarch64-apple-darwin.tar.xz` + `.sha256`
  - `aspi-k-installer.sh` (syntax checked, embeds `APP_VERSION="0.2.0"`)
  - `aspi-k_0.2.0_amd64.deb` + `.sha256`
  - `aspi-k-0.2.0-x86_64.AppImage` + `.sha256`
  - `aspi-k-0.2.0-x86_64.dmg`, `aspi-k-0.2.0-arm64.dmg` + `.sha256`
  - `sha256.sum` and source tarball checksums
- `sha256sum -c` passed for every tarball, `.deb`, `.AppImage` and `.dmg`
  sidecar; `sha256.sum` also passed.
- Extracted `.deb` binary reports `aspi-k 0.2.0`; AppImage
  (`--appimage-extract-and-run --version`) reports `aspi-k 0.2.0`.
- Release packaging workflow re-run after adding package `.sha256` sidecars;
  both Linux (`deb + AppImage`) and macOS (`dmg`) jobs succeeded.
- Live `target/release/aspi-k --check-updates` reports `aspi-k 0.2.0 is up to
  date` after the release publication.
- macOS DMGs are unsigned/notarised only if Apple credentials/secrets are present;
  no Apple credentials were available for this run.

## v0.2.1 release verification — 2026-12-19

- Tag `v0.2.1` pushed; Release workflow succeeded and published
  https://github.com/aspi-k/aspi-k/releases/tag/v0.2.1 (not draft/prerelease).
- `Release packages` workflow dispatched for `v0.2.1`; both Linux (`deb +
  AppImage`) and macOS (`dmg`) jobs succeeded.
- Release assets verified:
  - `aspi-k-x86_64-unknown-linux-gnu.tar.xz` + `.sha256`
  - `aspi-k-x86_64-apple-darwin.tar.xz`, `aspi-k-aarch64-apple-darwin.tar.xz` + `.sha256`
  - `aspi-k-installer.sh` (embeds `APP_VERSION="0.2.1"`)
  - `aspi-k_0.2.1_amd64.deb` + `.sha256` (package version `0.2.1`)
  - `aspi-k-0.2.1-x86_64.AppImage` + `.sha256`
  - `aspi-k-0.2.1-x86_64.dmg`, `aspi-k-0.2.1-arm64.dmg` + `.sha256`
  - `sha256.sum` and source tarball checksums
- `sha256sum -c` passed for every tarball, `.deb`, `.AppImage`, `.dmg` sidecar
  and `sha256.sum`.
- Extracted Linux tarball, `.deb` binary and AppImage all report
  `aspi-k 0.2.1`.
- Live `target/release/aspi-k --check-updates` reports `aspi-k 0.2.1 is up to
  date` after publication.
- macOS DMGs remain unsigned unless Apple signing/notarisation credentials are
  configured; none were available for this run.

## v0.2.2 release verification — 2026-12-25

- Tag `v0.2.2` pushed; Release workflow succeeded and published
  https://github.com/aspi-k/aspi-k/releases/tag/v0.2.2 (not draft/prerelease).
- `Release packages` workflow dispatched for `v0.2.2`; both Linux (`deb +
  AppImage`) and macOS (`dmg`) jobs succeeded.
- Release assets published:
  - `aspi-k-x86_64-unknown-linux-gnu.tar.xz` + `.sha256`
  - `aspi-k-x86_64-apple-darwin.tar.xz`, `aspi-k-aarch64-apple-darwin.tar.xz` + `.sha256`
  - `aspi-k-installer.sh`
  - `aspi-k_0.2.2_amd64.deb` + `.sha256`
  - `aspi-k-0.2.2-x86_64.AppImage` + `.sha256`
  - `aspi-k-0.2.2-x86_64.dmg`, `aspi-k-0.2.2-arm64.dmg` + `.sha256`
  - `sha256.sum`, `dist-manifest.json`, source tarball + `.sha256`
- Local `cargo test --workspace --locked` (298 tests), clippy and fmt checks
  passed; follow-up dependency PRs (#142 serial2 0.2.41, #145 ashpd 0.14.3 +
  zbus 6) merged after the tag and passed `main` CI.
- macOS DMGs remain unsigned unless Apple signing/notarisation credentials are
  configured; none were available for this run.

## v0.3.0 release verification — 2026-12-27

- Tag `v0.3.0` pushed; Release workflow succeeded and published
  https://github.com/aspi-k/aspi-k/releases/tag/v0.3.0 (not draft/prerelease).
- First release to build and publish the `x86_64-pc-windows-msvc` target;
  `build-local-artifacts (x86_64-pc-windows-msvc)` succeeded in the release
  workflow.
- `Release packages` workflow dispatched for `v0.3.0`; Linux (`deb + AppImage`)
  and macOS (`dmg`) jobs succeeded.
- Release assets published:
  - `aspi-k-x86_64-unknown-linux-gnu.tar.xz` + `.sha256`
  - `aspi-k-x86_64-apple-darwin.tar.xz`, `aspi-k-aarch64-apple-darwin.tar.xz` + `.sha256`
  - `aspi-k-x86_64-pc-windows-msvc.zip` + `.sha256`
  - `aspi-k-installer.sh`, `aspi-k-installer.ps1`
  - `aspi-k_0.3.0_amd64.deb` + `.sha256`
  - `aspi-k-0.3.0-x86_64.AppImage` + `.sha256`
  - `aspi-k-0.3.0-x86_64.dmg`, `aspi-k-0.3.0-arm64.dmg` + `.sha256`
  - `sha256.sum`, `dist-manifest.json`, source tarball + `.sha256`
- PR #153 CI passed on Ubuntu, macOS and `windows-latest`; local
  `cargo test --workspace --locked` (304 tests), clippy, fmt and both Linux and
  `x86_64-pc-windows-msvc` target clippy passed.
- Direct `zbus` dependency updated to 6.9.0 for `RUSTSEC-2026-0724`; the
  remaining affected `zbus` 5.19.0 is transitively pinned by
  `gpui_platform_linux` dependencies and documented in `deny.toml` /
  `.cargo/audit.toml` until upstream allows zbus 6.
- Installed local Linux release binary reports `aspi-k 0.3.0`; live
  `aspi-k --check-updates` reports `aspi-k 0.3.0 is up to date`.
- Windows GUI/shell behavior still needs real-hardware manual validation; cmd.exe
  remains a basic fallback and taskbar progress remains pending.
- macOS DMGs remain unsigned unless Apple signing/notarisation credentials are
  configured; none were available for this run.

## v0.4.0 release verification — 2026-12-29

- Tag `v0.4.0` pushed; Release workflow succeeded and published
  https://github.com/aspi-k/aspi-k/releases/tag/v0.4.0 (not draft/prerelease).
- PR #157 CI passed on Ubuntu, macOS and `windows-latest`; local
  `cargo test --workspace --locked` (316 tests: app 116, config 41, pty 11,
  themes 12, view 14, vt 116, vt integration 6), `cargo fmt --all --check`,
  `cargo clippy --workspace --all-targets --locked -- -D warnings` and
  `packaging/smoke.sh target/release/aspi-k` passed.
- Release workflow built and published Linux x86_64, macOS arm64/x86_64 and
  Windows x86_64 assets, shell/PowerShell installers, source tarball, checksums
  and `dist-manifest.json`. The first two `Release packages` runs had the macOS
  DMG job cancelled while queued (no runner assigned); rerunning the workflow
  assigned a runner and published both DMGs.
- Release assets published:
  - `aspi-k-x86_64-unknown-linux-gnu.tar.xz` + `.sha256`
  - `aspi-k-x86_64-apple-darwin.tar.xz`, `aspi-k-aarch64-apple-darwin.tar.xz` + `.sha256`
  - `aspi-k-x86_64-pc-windows-msvc.zip` + `.sha256`
  - `aspi-k-installer.sh`, `aspi-k-installer.ps1`
  - `aspi-k_0.4.0_amd64.deb` + `.sha256`
  - `aspi-k-0.4.0-x86_64.AppImage` + `.sha256`
  - `aspi-k-0.4.0-x86_64.dmg`, `aspi-k-0.4.0-arm64.dmg` + `.sha256`
  - `sha256.sum`, `dist-manifest.json`, source tarball + `.sha256`
- Installed local Linux release binary reports `aspi-k 0.4.0`; live
  `aspi-k --check-updates` reports `aspi-k 0.4.0 is up to date`.
- Local Cloud Sync tests cover snapshot TOML/content-hash round-trips,
  GitHub repo-reference parsing, OAuth Device Flow token/error parsing,
  rotating refresh-token responses, auto-repo private/default-branch parsing,
  shell-history conversion and synced-seed materialization. Real-device OAuth
  consent/private-repo creation remains part of the manual smoke matrix above.
- Windows GUI/shell behavior still needs real-hardware manual validation; cmd.exe
  remains a basic fallback and taskbar progress remains pending.
- macOS DMGs remain unsigned unless Apple signing/notarisation credentials are
  configured; none were available for this run.

## v0.5.0 release verification — 2027-01-01

- Tag `v0.5.0` pushed; Release workflow succeeded and published
  https://github.com/aspi-k/aspi-k/releases/tag/v0.5.0 (not draft/prerelease).
  The first release run had `aarch64-apple-darwin` cancelled while waiting for a
  macOS runner; rerunning the failed job assigned a runner and completed.
- PR #160 CI passed on Ubuntu, macOS and `windows-latest` (the first macOS test
  job was cancelled while queued and passed on rerun); local
  `cargo test --workspace --locked` (326 tests: app 126, config 41, pty 11,
  themes 12, view 14, vt 116, vt integration 6),
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --all -- --check`, `cargo deny --all-features check`,
  `cargo audit`, `npm run build --prefix website`,
  `appstreamcli validate --no-net packaging/com.aspik.terminal.metainfo.xml` and
  `desktop-file-validate packaging/aspi-k.desktop` passed. `cargo deny`/`audit`
  required updating `zbus` to 5.19.3/6.12.0 and `zgvariant` to 2.1.0 for
  RUSTSEC-2026-0751/0752.
- `Release packages` workflow dispatched for `v0.5.0`; both `deb + AppImage`
  and `dmg` jobs succeeded.
- Release assets published:
  - `aspi-k-x86_64-unknown-linux-gnu.tar.xz` + `.sha256`
  - `aspi-k-x86_64-apple-darwin.tar.xz`, `aspi-k-aarch64-apple-darwin.tar.xz` + `.sha256`
  - `aspi-k-x86_64-pc-windows-msvc.zip` + `.sha256`
  - `aspi-k-installer.sh`, `aspi-k-installer.ps1`
  - `aspi-k_0.5.0_amd64.deb` + `.sha256`
  - `aspi-k-0.5.0-x86_64.AppImage` + `.sha256`
  - `aspi-k-0.5.0-x86_64.dmg`, `aspi-k-0.5.0-arm64.dmg` + `.sha256`
  - `sha256.sum`, source tarball + `.sha256`
- Review-based Cloud Sync tests cover base-missing full restore, selective
  workspace/tab/pane add/delete/config/title apply, conflict defaults,
  off-by-default deletions, shell_env preservation, seeded/live history
  materialization, three-way/base-anchored merge including the 5000-command cap,
  and restore-deleted-from-base. Real-device GitHub OAuth/private-repo and
  multi-device GUI smoke remains part of the manual matrix.
- Windows GUI/shell behavior still needs real-hardware manual validation; cmd.exe
  remains a basic fallback and taskbar progress remains pending.
- macOS DMGs remain unsigned unless Apple signing/notarisation credentials are
  configured; none were available for this run.
