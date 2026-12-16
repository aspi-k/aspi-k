# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Entries are generated from [Conventional Commits](https://www.conventionalcommits.org/)
via `git-cliff` and hand-curated before release.

## [Unreleased]

### Added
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

<!--
[Unreleased]: https://github.com/aspi-k/aspi-k/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/aspi-k/aspi-k/releases/tag/v0.1.0
-->
