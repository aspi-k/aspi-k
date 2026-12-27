# Platform behavior and evaluations

This document records platform-specific behavior, implemented integrations and
the evaluation outcomes for features that cannot be built cleanly on GPUI 0.3
today.

## Linux

### Global hotkey (toggle window)

- **X11**: registered through the `global-hotkey` crate, using the chord syntax
  configured in `[window] hotkey` (e.g. `ctrl+Backquote`).
- **Wayland**: uses the XDG desktop portal **GlobalShortcuts** interface
  (`org.freedesktop.portal.GlobalShortcuts`, v1) through `ashpd`:
  - the process registers the host app id `com.aspik.terminal` on the same
    D-Bus connection used for the portal session;
  - the configured chord is translated into the XDG shortcuts-spec trigger
    syntax (for example `ctrl+Backquote` → `CTRL+grave`, `Super+Space` →
    `LOGO+space`; modifiers are canonicalised in `CTRL+ALT+SHIFT+LOGO` order);
  - the desktop shows its standard permission/configuration dialog on first
    bind; the portal thread then listens for `Activated` signals and toggles the
    window via `TOGGLE_REQUESTED`;
  - the portal session is kept alive for the lifetime of the background thread.
- If the portal is unavailable, the user denies permission, or the chord uses a
  key that cannot be translated, aspi-k logs the reason and suggests binding a
  compositor shortcut to `aspi-k --toggle`. There is no automatic X11
  `global-hotkey` fallback on native Wayland because XWayland behaviour varies
  by compositor.

Evaluated locally on GNOME Wayland: `org.freedesktop.portal.GlobalShortcuts`
(version 1) and `org.freedesktop.host.portal.Registry` are present; the
interactive consent dialog is intentionally left to the user session.

### Tray

Uses StatusNotifierItem over the session D-Bus (`zbus`). It requires a watcher
such as KDE's tray or the GNOME AppIndicator extension; without one the tray is
unavailable and aspi-k logs the error only under `ASPI_STATS=1`.

### Packaging & desktop integration

`.deb` and AppImage include desktop entry, AppStream metadata
(`com.aspik.terminal.metainfo.xml`), hicolor icons from 16 to 1024 px, shell
integration scripts and the `buff` alias. See [`QUALITY.md`](QUALITY.md) for smoke
commands.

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

### Rendering & taskbar progress

GPU paint uses Vulkan/EGL through the compositor's Wayland/X11 backend. Taskbar
progress uses Unity `LauncherEntry` D-Bus signals where supported. `.deb` and
AppImage install desktop entries/icons; shell-installer users can run
`aspi-k --install-desktop`.

## macOS

- **Global hotkey**: works through the `global-hotkey` backend.
- **Secure Keyboard Entry — evaluated, deferred**: macOS exposes this as the
  process-wide Carbon/HIToolbox calls `EnableSecureEventInput` /
  `DisableSecureEventInput` (or `IsSecureEventInputEnabled` for querying).
  Implementing it needs an FFI/`unsafe` bridge and coordination with GPUI's
  keyboard/IME event path and password-prompt state; GPUI 0.3 exposes no
  secure-input hook. Blindly enabling it for the whole terminal process would
  affect all panes and is not an acceptable default. Revisit when GPUI exposes
  platform hooks or Secure Keyboard Entry becomes a blocking requirement.
- **Native menu bar / tray — evaluated, deferred**: GPUI 0.3 has no native
  `NSMenu` / `NSStatusItem` integration API. Adding it would require an
  AppKit/`objc2` bridge outside GPUI's current abstractions; the Linux tray is
  D-Bus-only. Native macOS menu/tray polish remains P2.
- **Dock badge / taskbar progress — Linux only today**: Unity
  `LauncherEntry` D-Bus signals drive Linux progress; an AppKit dock-tile badge
  bridge is evaluated under P2.
- **Signing and notarisation**: the workflow supports them when
  `CODESIGN_CERTIFICATE`, `CODESIGN_CERTIFICATE_PASSWORD`, `CODESIGN_IDENTITY`,
  `APPLE_ID`, `APPLE_TEAM_ID` and `APPLE_APP_PASSWORD` secrets exist; until then
  DMGs are unsigned and not notarised.

## Windows

Initial Windows support shipped in v0.3.0:

- **Build/CI**: the workspace cross-compiles for `x86_64-pc-windows-msvc` and
  `windows-latest` is part of the test matrix.
- **Config paths**: `ASPI_CONFIG`/`--config` first, then
  `%APPDATA%\aspi-k\config.toml` (session, workspaces, history and scrollback
  live beside it); `~` expansion uses `%USERPROFILE%`; user-local update copies
  use `%LOCALAPPDATA%\aspi-k`.
- **PTY and shells**: `portable-pty` uses ConPTY. The default shell prefers
  PowerShell 7 (`pwsh.exe`), then Windows PowerShell (`powershell.exe`), then
  `%COMSPEC%`/`cmd.exe`; profiles can override the shell.
- **PowerShell integration**: `shell/aspi-k.ps1` is injected at shell startup and
  emits OSC 7 cwd, OSC 133 prompt/exit marks, OSC 1337 shell env, and per-pane
  PSReadLine history via `ASPI_K_HISTORY_FILE`. Conda/venv activation is
  shell-aware (`Activate.ps1` for PowerShell, `activate.bat` for cmd).
  `cmd.exe` works as a basic shell fallback but has no persisted per-pane
  history or cwd/env OSC reporting yet.
- **Opening paths/URIs**: uses Explorer / Windows file handler for local
  paths/URLs.
- **IPC / single instance**: Unix uses `aspi-k.sock`; Windows uses a
  per-config loopback endpoint (`aspi-k.ipc` beside `config.toml` with a random
  auth token) so `--toggle`, `--new-tab`, `--send-text`, `--list-tabs`,
  `--focus-tab`, `--close-tab` and `--close-window` work like on Unix.
- **Updates**: Windows releases use the `x86_64-pc-windows-msvc` zip asset
  (extracted with `tar.exe` and PowerShell `Expand-Archive` fallback, SHA-256
  verified). Writable installs stage the new `.exe` and run a hidden PowerShell
  helper that swaps it after the current process exits; non-writable installs
  fall back to `%LOCALAPPDATA%\aspi-k` with startup re-exec.
- **Release packaging**: `dist-workspace.toml` includes the Windows target and
  PowerShell installer alongside shell/tarball/.deb/AppImage/DMG builds.
  `aspi-k --install-desktop` creates a per-user Start Menu shortcut
  (`aspi-k.lnk`).
- **Platform integrations**: global hotkey uses the Windows `global-hotkey`
  backend; tray icon uses a best-effort hidden PowerShell `NotifyIcon` helper
  (click toggles the window via `--toggle`); desktop notifications use a
  PowerShell WinRT toast; the audible bell uses PowerShell `[console]::beep()`.
- **Still pending for full parity**: Windows taskbar progress (`ITaskbarList3`),
  Windows-specific window transparency/blur/DPI/IME validation on real hardware,
  and optional cmd.exe prompt/OSC shim or PSReadLine OSC 133 `C` hook.
  Unix-only StatusNotifierItem and desktop-entry code remains compiled out on
  Windows.

## Updates

- `aspi-k --check-updates` checks GitHub Releases for the platform asset and
  prints up-to-date or update-available; GUI palette **Check for updates** /
  **Install update**, and the Settings → General → About button, perform the
  verified flow. The primary window also checks automatically once every 24h on
  startup (`auto_update_check = true` default; opt out in config/Settings or
  with `ASPI_NO_UPDATE_CHECK=1`); up-to-date/failed automatic checks are silent,
  and an available update shows a lightweight tab-strip chip.
- Writable installs (shell installer, tarball, zip, dev builds) replace the
  running binary after SHA-256 verification; on Windows a staged helper swaps
  the `.exe` after the current process exits because running executables cannot
  be overwritten in place.
- Non-writable installs (`.deb` under `/usr/bin`, read-only mounts, Windows
  system installs) install the verified binary to `~/.local/aspi-k/bin/aspi-k`
  (`%LOCALAPPDATA%\aspi-k\bin\aspi-k.exe` on Windows) with a `VERSION`
  marker (and a `~/.local/bin/aspi-k` symlink on Unix when available). System
  launchers re-exec the newer user-local copy; an `apt`-updated system binary of
  equal/newer version takes over again.
- The system package itself can be upgraded with `sudo apt install
  ./aspi-k_<version>_amd64.deb`; users on v0.2.1 or newer can also update in-app
  to the latest release via the verified user-local fallback (v0.2.1 has the
  manual palette check; v0.2.2+ adds automatic 24h checks and the Settings
  button). Version 0.2.0's updater predates the fallback, so users coming from
  0.2.0 install 0.2.1+ manually once.
