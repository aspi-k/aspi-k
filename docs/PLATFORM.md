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

### Packaging

`.deb` and AppImage include desktop entry, AppStream metadata
(`com.aspik.terminal.metainfo.xml`), hicolor icons from 16 to 1024 px, shell
integration scripts and the `buff` alias. See `docs/QUALITY.md` for smoke
commands.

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

Not implemented; Windows parity is an explicit non-goal. Unix-only IPC,
StatusNotifierItem and desktop integration code is compiled out on Windows.
