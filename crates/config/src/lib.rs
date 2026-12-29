// SPDX-License-Identifier: AGPL-3.0-or-later

//! User configuration for aspi-k.
//!
//! The file lives at `$XDG_CONFIG_HOME/aspi-k/config.toml` (or
//! `~/.config/aspi-k/config.toml`) on Unix, and `%APPDATA%\aspi-k\config.toml`
//! on Windows. A missing file is not an error — every field has a default, so an
//! empty config is valid and a user can delete the file to reset.
//!
//! Unknown keys are rejected (`deny_unknown_fields`) on purpose: a typo like
//! `font_size = 16` silently doing nothing is worse than an error naming the key.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Action fired when a terminal-output trigger matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TriggerAction {
    /// Show a desktop notification (title/body templates).
    #[default]
    Notify,
    /// Visual/audible bell + attention request.
    Bell,
    /// Request OS window attention without sound.
    Attention,
}

impl TriggerAction {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Notify => "notify",
            Self::Bell => "bell",
            Self::Attention => "attention",
        }
    }
}

/// One output trigger: match `pattern` against striped terminal output and fire
/// `action`. `title`/`body` support `$0`/`$1`..`$9` capture interpolation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Trigger {
    pub pattern: String,
    pub action: TriggerAction,
    pub title: String,
    pub body: String,
    pub enabled: bool,
}

impl Default for Trigger {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            action: TriggerAction::Notify,
            title: "Trigger".to_string(),
            body: "$0".to_string(),
            enabled: true,
        }
    }
}

/// Current config schema version used for one-time migrations.
pub const CONFIG_SCHEMA_VERSION: u32 = 3;

/// Platform default monospace font family.
#[cfg(windows)]
pub const DEFAULT_FONT_FAMILY: &str = "Consolas";
/// Platform default monospace font family.
#[cfg(not(windows))]
pub const DEFAULT_FONT_FAMILY: &str = "DejaVu Sans Mono";

/// Default font fallback families for the current platform.
pub fn default_font_fallbacks() -> Vec<String> {
    #[cfg(windows)]
    {
        vec![
            "Cascadia Mono".to_string(),
            "Segoe UI Emoji".to_string(),
            "Segoe UI Symbol".to_string(),
            "DejaVu Sans Mono".to_string(),
        ]
    }
    #[cfg(not(windows))]
    {
        vec![
            "Noto Color Emoji".to_string(),
            "Symbols Nerd Font".to_string(),
            "DejaVu Sans".to_string(),
        ]
    }
}

/// Top-level configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Schema marker written by newer versions so migrations run only once.
    /// Missing in configs written before v0.2.2.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_version: Option<u32>,
    pub font: Font,
    pub theme: Theme,
    pub window: WindowStyle,
    /// Tab bar placement and colours.
    pub tabs: TabsStyle,
    /// Lines of scrollback kept per terminal.
    pub scrollback: usize,
    /// Shell to spawn. `None` means `$SHELL`, then `/bin/bash`, then `/bin/sh`.
    ///
    /// Convenience for the common case; [`Config::profiles`] overrides it.
    pub shell: Option<String>,
    /// Named launch profiles: a shell plus args, working directory and environment.
    pub profiles: BTreeMap<String, Profile>,
    /// User-chosen profile order (names; unknown names are ignored). Missing
    /// names are appended sorted by `profile_names`.
    pub profile_order: Vec<String>,
    /// Which profile new tabs use. `None` falls back to the `default` profile if it
    /// exists, then to the top-level `shell`.
    pub default_profile: Option<String>,
    /// Key binding overrides: action name -> chord (`"ctrl-shift-t"`). An empty
    /// chord unbinds the action. See [`default_keys`] for the actions and defaults.
    pub keys: BTreeMap<String, String>,
    /// Name of a saved workspace to open at launch instead of the last session.
    /// `None` restores the last session. See `session::workspaces_path`.
    #[serde(alias = "default_layout")]
    pub default_workspace: Option<String>,
    /// Allow programs to read the system clipboard via OSC 52 (`52;c;?`).
    /// Writes (OSC 52 store) are always allowed; reads are opt-in.
    pub clipboard_read: bool,
    /// Copy mouse selections to the system clipboard automatically (in addition
    /// to the X11/Wayland PRIMARY selection).
    pub copy_on_select: bool,
    /// Play an audible system bell in addition to the visual tab indicator.
    pub audible_bell: bool,
    /// Persist each pane's terminal scrollback under the config directory and
    /// restore it when the session opens again.
    pub persist_scrollback: bool,
    /// Restore the active conda/venv environment in restored panes by running
    /// the matching activation command once the shell is ready.
    pub restore_shell_env: bool,
    /// Check GitHub Releases once every 24h on startup for a newer version.
    pub auto_update_check: bool,
    /// Give each pane its own shell history file (instead of sharing
    /// `~/.bash_history`/`~/.zsh_history` across panes).
    pub separate_pane_history: bool,
    /// Regex triggers matched against terminal output lines.
    pub triggers: Vec<Trigger>,
    /// Commands sent to each new local shell once its prompt is ready (or after
    /// a short fallback delay).
    pub startup_commands: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            config_version: None,
            font: Font::default(),
            theme: Theme::default(),
            window: WindowStyle::default(),
            tabs: TabsStyle::default(),
            scrollback: 10_000,
            shell: None,
            profiles: BTreeMap::new(),
            profile_order: Vec::new(),
            default_profile: None,
            keys: BTreeMap::new(),
            default_workspace: None,
            clipboard_read: false,
            copy_on_select: false,
            audible_bell: false,
            persist_scrollback: true,
            restore_shell_env: true,
            auto_update_check: true,
            separate_pane_history: true,
            triggers: Vec::new(),
            startup_commands: Vec::new(),
        }
    }
}

impl Config {
    /// Apply one-time migrations for configs written by older versions.
    fn migrate_legacy(&mut self) {
        let version = self.config_version.unwrap_or(0);
        if version < 2 {
            // v2: shell environment restore became enabled by default. Older
            // versions serialized their old `false` default explicitly.
            self.restore_shell_env = true;
        }
        if version < CONFIG_SCHEMA_VERSION {
            // v3 renames default_layout -> default_workspace (handled by the
            // serde alias above); stamp the schema marker after migrating.
            self.config_version = Some(CONFIG_SCHEMA_VERSION);
        }
    }

    /// Clamp/clean values loaded from a hand-edited file so invalid numbers or
    /// blank names cannot break the app.
    pub fn normalize(&mut self) {
        self.config_version = Some(
            self.config_version
                .unwrap_or(CONFIG_SCHEMA_VERSION)
                .max(CONFIG_SCHEMA_VERSION),
        );
        let size = if self.font.size.is_finite() {
            self.font.size.clamp(6.0, 72.0)
        } else {
            14.0
        };
        self.font.size = size;
        let family = self.font.family.trim();
        self.font.family = if family.is_empty() {
            DEFAULT_FONT_FAMILY.to_string()
        } else {
            family.to_string()
        };
        self.font.fallbacks = self
            .font
            .fallbacks
            .iter()
            .map(|fallback| fallback.trim())
            .filter(|fallback| !fallback.is_empty())
            .map(str::to_string)
            .collect();
        self.font.features = self
            .font
            .features
            .iter()
            .map(|feature| feature.trim())
            .filter(|feature| parse_font_feature(feature).is_some())
            .map(str::to_string)
            .collect();
        let normalize_font_family = |value: Option<String>| {
            value.and_then(|name| {
                let name = name.trim();
                (!name.is_empty()).then(|| name.to_string())
            })
        };
        self.font.bold_family = normalize_font_family(self.font.bold_family.take());
        self.font.italic_family = normalize_font_family(self.font.italic_family.take());
        self.font.bold_italic_family = normalize_font_family(self.font.bold_italic_family.take());
        self.font.minimum_contrast = if self.font.minimum_contrast.is_finite() {
            self.font.minimum_contrast.clamp(1.0, 21.0)
        } else {
            1.0
        };
        self.font.symbol_map = self
            .font
            .symbol_map
            .iter()
            .filter_map(|(ranges, family)| {
                let ranges = ranges.trim();
                let family = family.trim();
                let valid = !ranges.is_empty()
                    && !family.is_empty()
                    && ranges
                        .split(',')
                        .all(|part| parse_unicode_range(part).is_some());
                valid.then(|| (ranges.to_string(), family.to_string()))
            })
            .collect();
        let name = self.theme.name.trim();
        self.theme.name = if name.is_empty() {
            "one-dark".to_string()
        } else {
            name.to_string()
        };
        let light = self.theme.light.trim();
        self.theme.light = if light.is_empty() {
            "one-light".to_string()
        } else {
            light.to_string()
        };
        let dark = self.theme.dark.trim();
        self.theme.dark = if dark.is_empty() {
            "one-dark".to_string()
        } else {
            dark.to_string()
        };
        self.scrollback = self.scrollback.min(100_000);
        self.window.opacity = if self.window.opacity.is_finite() {
            self.window.opacity.clamp(0.2, 1.0)
        } else {
            1.0
        };
        if let Some(hotkey) = self.window.hotkey.take() {
            let hotkey = hotkey.trim();
            self.window.hotkey = if hotkey.is_empty() {
                None
            } else {
                Some(hotkey.to_string())
            };
        }
        self.tabs.active_color = self.tabs.active_color.take().and_then(|value| {
            let value = value.trim();
            if value.is_empty() || aspi_k_themes::parse_hex(value).is_err() {
                None
            } else {
                Some(value.to_string())
            }
        });
        self.tabs.inactive_color = self.tabs.inactive_color.take().and_then(|value| {
            let value = value.trim();
            if value.is_empty() || aspi_k_themes::parse_hex(value).is_err() {
                None
            } else {
                Some(value.to_string())
            }
        });
        if self
            .shell
            .as_deref()
            .is_some_and(|shell| shell.trim().is_empty())
        {
            self.shell = None;
        }
        if self
            .default_profile
            .as_deref()
            .is_some_and(|name| name.trim().is_empty())
        {
            self.default_profile = None;
        }
        if self
            .default_workspace
            .as_deref()
            .is_some_and(|name| name.trim().is_empty())
        {
            self.default_workspace = None;
        }
        let mut triggers = Vec::new();
        for mut trigger in std::mem::take(&mut self.triggers) {
            if triggers.len() >= 32 {
                break;
            }
            let pattern = trigger.pattern.trim().to_string();
            if pattern.is_empty() || pattern.len() > 512 || regex::Regex::new(&pattern).is_err() {
                continue;
            }
            trigger.pattern = pattern;
            let title = trigger.title.trim();
            trigger.title =
                truncate_config_text(if title.is_empty() { "Trigger" } else { title }, 256);
            let body = trigger.body.trim();
            trigger.body = truncate_config_text(if body.is_empty() { "$0" } else { body }, 256);
            triggers.push(trigger);
        }
        self.triggers = triggers;
        self.startup_commands =
            normalize_startup_commands(std::mem::take(&mut self.startup_commands));
        for profile in self.profiles.values_mut() {
            for slot in [
                &mut profile.shell,
                &mut profile.ssh,
                &mut profile.remote_command,
                &mut profile.serial,
                &mut profile.tcp,
                &mut profile.group,
                &mut profile.jump,
            ] {
                if let Some(value) = slot.take() {
                    let value = value.trim();
                    *slot = if value.is_empty() {
                        None
                    } else {
                        Some(value.to_string())
                    };
                }
            }
            if let Some(baud) = profile.baud {
                if baud == 0 {
                    profile.baud = None;
                } else {
                    profile.baud = Some(baud.clamp(300, 4_000_000));
                }
            }
            profile.forwards = profile
                .forwards
                .iter()
                .map(|spec| spec.trim())
                .filter(|spec| !spec.is_empty())
                .map(str::to_string)
                .collect();
            profile.startup_commands =
                normalize_startup_commands(std::mem::take(&mut profile.startup_commands));
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut order = Vec::new();
        for name in self.profile_order.drain(..) {
            let name = name.trim().to_string();
            if !name.is_empty()
                && name != "default"
                && self.profiles.contains_key(&name)
                && seen.insert(name.clone())
            {
                order.push(name);
            }
        }
        for name in self.profiles.keys() {
            if name != "default" && seen.insert(name.clone()) {
                order.push(name.clone());
            }
        }
        self.profile_order = order;
    }
}

/// What to launch for a tab.
///
/// Every field is optional: `shell` falls back to the platform default, `args` to
/// empty, `cwd` to the inherited directory, `env` to additional variables on top of
/// the inherited environment.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    /// Local shell to spawn. Ignored when `ssh` is set.
    pub shell: Option<String>,
    /// SSH destination (`[user@]host[:port]`) launched through the system `ssh`.
    /// When set, this profile is an SSH connection instead of a local shell.
    pub ssh: Option<String>,
    /// Optional command run on the remote host after connecting (e.g. `tmux attach`).
    /// Only used when `ssh` is set.
    pub remote_command: Option<String>,
    /// Serial device path (e.g. `/dev/ttyUSB0` or `COM3`). When set this profile
    /// opens a raw serial port instead of a pty/ssh session.
    pub serial: Option<String>,
    /// Raw TCP endpoint (`host:port`). When set this profile connects directly
    /// over TCP instead of spawning a shell/ssh/serial session.
    pub tcp: Option<String>,
    /// Baud rate for a serial profile (defaults to 115200).
    pub baud: Option<u32>,
    /// Optional SSH jump host (`-J [user@]host[:port]`) for this profile.
    pub jump: Option<String>,
    /// SSH port-forwarding specs used by the background tunnel manager.
    /// Each entry is `L <spec>`, `R <spec>` or `D <port>` (e.g. `L 8080:localhost:80`).
    pub forwards: Vec<String>,
    /// Optional grouping label for the connection picker/settings list.
    pub group: Option<String>,
    /// Local shell arguments, or extra `ssh` options when `ssh` is set.
    pub args: Vec<String>,
    /// Working directory. A leading `~` is expanded to `$HOME`.
    pub cwd: Option<String>,
    /// Extra environment variables; the parent environment is inherited.
    pub env: BTreeMap<String, String>,
    /// Commands sent once the shell/remote prompt is ready (after OSC 133 or a
    /// short fallback delay). Empty inherits top-level `startup_commands` for
    /// local shells.
    pub startup_commands: Vec<String>,
}

impl Profile {
    /// True when this profile opens a serial device.
    #[must_use]
    pub fn is_serial(&self) -> bool {
        self.serial
            .as_deref()
            .is_some_and(|device| !device.trim().is_empty())
    }

    /// True when this profile connects to a raw TCP endpoint.
    #[must_use]
    pub fn is_tcp(&self) -> bool {
        self.tcp
            .as_deref()
            .is_some_and(|target| !target.trim().is_empty())
    }

    /// True when this profile launches a remote SSH session via system `ssh`.
    #[must_use]
    pub fn is_ssh(&self) -> bool {
        self.ssh
            .as_deref()
            .is_some_and(|target| !target.trim().is_empty())
    }

    /// Expand a leading `~` in `cwd` against the user's home directory.
    #[must_use]
    pub fn resolved_cwd(&self) -> Option<PathBuf> {
        let cwd = self.cwd.as_deref()?;
        Some(PathBuf::from(expand_home(cwd)))
    }
}

/// Where the tab bar is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TabBarPosition {
    #[default]
    Top,
    Bottom,
    Hidden,
}

impl TabBarPosition {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Hidden => "hidden",
        }
    }

    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Hidden,
            Self::Hidden => Self::Top,
        }
    }
}

/// `[tabs]` section: tab bar placement/style/colour overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TabsStyle {
    pub position: TabBarPosition,
    pub compact: bool,
    /// Optional `#rrggbb` active-tab background override.
    pub active_color: Option<String>,
    /// Optional `#rrggbb` inactive-tab background override.
    pub inactive_color: Option<String>,
}

impl Default for TabsStyle {
    fn default() -> Self {
        Self {
            position: TabBarPosition::Top,
            compact: false,
            active_color: None,
            inactive_color: None,
        }
    }
}

fn normalize_startup_commands(commands: Vec<String>) -> Vec<String> {
    commands
        .into_iter()
        .map(|command| command.trim().to_string())
        .filter(|command| !command.is_empty())
        .take(32)
        .map(|command| truncate_config_text(&command, 1024))
        .collect()
}

fn truncate_config_text(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}

/// Parse a single Unicode range/codepoint spec (`U+E0A0`, `U+E0A0-U+E0A3`).
#[must_use]
pub fn parse_unicode_range(spec: &str) -> Option<std::ops::RangeInclusive<u32>> {
    let parse_hex = |value: &str| -> Option<u32> {
        let value = value.trim();
        let value = value
            .strip_prefix("U+")
            .or_else(|| value.strip_prefix("u+"))
            .or_else(|| value.strip_prefix("0x"))
            .or_else(|| value.strip_prefix("0X"))
            .unwrap_or(value);
        if value.is_empty() {
            return None;
        }
        let code = u32::from_str_radix(value, 16).ok()?;
        (code <= 0x10_FFFF).then_some(code)
    };
    let spec = spec.trim();
    if let Some((start, end)) = spec.split_once('-') {
        let start = parse_hex(start)?;
        let end = parse_hex(end)?;
        (start <= end).then_some(start..=end)
    } else {
        let code = parse_hex(spec)?;
        Some(code..=code)
    }
}

/// Flatten `Font::symbol_map` into validated `(range, family)` entries in map
/// order. Invalid/empty entries are skipped. Later overlapping ranges are
/// ignored by the renderer's first-match lookup.
#[must_use]
pub fn parse_symbol_map(font: &Font) -> Vec<(std::ops::RangeInclusive<u32>, String)> {
    let mut out = Vec::new();
    for (ranges, family) in &font.symbol_map {
        let family = family.trim();
        if family.is_empty() {
            continue;
        }
        for part in ranges.split(',') {
            if let Some(range) = parse_unicode_range(part) {
                out.push((range, family.to_string()));
            }
        }
    }
    out
}

/// Parse an OpenType feature override: `+tag` (enable), `-tag` (disable),
/// `tag` (enable), or `tag=N` (numeric value). Tags are 4 ASCII alphanumerics.
#[must_use]
pub fn parse_font_feature(spec: &str) -> Option<(String, u32)> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }
    let (tag, value) = if let Some(rest) = spec.strip_prefix('+') {
        (rest, 1)
    } else if let Some(rest) = spec.strip_prefix('-') {
        (rest, 0)
    } else if let Some((tag, value)) = spec.split_once('=') {
        (tag, value.trim().parse::<u32>().ok()?)
    } else {
        (spec, 1)
    };
    if tag.len() != 4 || !tag.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some((tag.to_string(), value))
}

/// `[font]` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Font {
    pub family: String,
    /// Point size in logical pixels.
    pub size: f32,
    /// Enable OpenType ligatures/contextual alternates (`calt`) when the font
    /// provides them. Disable for strict one-glyph-per-cell rendering.
    pub ligatures: bool,
    /// Families shaped for glyphs the primary family lacks (emoji, symbols,
    /// powerline, CJK...). Tried in order.
    pub fallbacks: Vec<String>,
    /// Extra OpenType feature overrides, e.g. `["+ss01", "-calt", "smpl=2"]`.
    pub features: Vec<String>,
    /// Optional font family used for bold cells (falls back to `family`).
    pub bold_family: Option<String>,
    /// Optional font family used for italic cells (falls back to `family`).
    pub italic_family: Option<String>,
    /// Optional font family used for bold+italic cells (falls back to
    /// `bold_family`/`italic_family`/`family`).
    pub bold_italic_family: Option<String>,
    /// Minimum WCAG contrast ratio enforced between cell foreground/background
    /// (1.0 disables; normalized to 1.0..=21.0).
    pub minimum_contrast: f32,
    /// Unicode range -> font family overrides (kitty-style symbol maps), e.g.
    /// `"U+E0A0-U+E0A3" = "Symbols Nerd Font"`. Multiple comma-separated ranges
    /// may share one family.
    pub symbol_map: BTreeMap<String, String>,
}

impl Default for Font {
    fn default() -> Self {
        Self {
            family: DEFAULT_FONT_FAMILY.to_string(),
            size: 14.0,
            ligatures: true,
            fallbacks: default_font_fallbacks(),
            features: Vec::new(),
            bold_family: None,
            italic_family: None,
            bold_italic_family: None,
            minimum_contrast: 1.0,
            symbol_map: BTreeMap::new(),
        }
    }
}

/// `[window]` section: compositor transparency/blur support.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WindowStyle {
    /// Background opacity in `0.2..=1.0` (1.0 = opaque). Values outside the range
    /// are clamped by the app.
    pub opacity: f32,
    /// Ask the compositor to blur content behind a translucent window
    /// (`WindowBackgroundAppearance::Blurred`); compositor support varies.
    pub blur: bool,
    /// Optional global hotkey to toggle the window (global-hotkey syntax, e.g.
    /// `ctrl+Backquote` or `Super+Space`). Applied at startup; Linux is X11-only.
    pub hotkey: Option<String>,
}

impl Default for WindowStyle {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            blur: false,
            hotkey: None,
        }
    }
}

/// `[theme]` section: a built-in name plus optional colour overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    pub name: String,
    /// Follow the OS light/dark appearance, choosing [`Theme::light`] or
    /// [`Theme::dark`] instead of [`Theme::name`].
    pub follow_system: bool,
    /// Theme used when following the system and it reports a light appearance.
    pub light: String,
    /// Theme used when following the system and it reports a dark appearance.
    pub dark: String,
    /// Path to a kitty `.conf` or alacritty `[colors]` file imported on top of
    /// the named theme. Inline `[theme.overrides]` still win over it.
    pub import: Option<String>,
    pub overrides: ThemeOverrides,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            name: "one-dark".to_string(),
            follow_system: false,
            light: "one-light".to_string(),
            dark: "one-dark".to_string(),
            import: None,
            overrides: ThemeOverrides::default(),
        }
    }
}

/// `[theme.overrides]`: hex colours laid over the named theme.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeOverrides {
    pub foreground: Option<String>,
    pub background: Option<String>,
    pub cursor: Option<String>,
    pub selection: Option<String>,
    /// 16 `#rrggbb` strings, ANSI 0-15.
    pub ansi: Option<Vec<String>>,
}

/// Built-in key chords per action. `[keys]` entries override these.
#[must_use]
pub fn default_keys() -> BTreeMap<String, String> {
    [
        ("new_tab", "ctrl-shift-t"),
        ("new_window", "ctrl-shift-n"),
        ("close_pane", "ctrl-shift-w"),
        ("split_right", "ctrl-shift-d"),
        ("split_down", "ctrl-shift-e"),
        ("focus_left", "ctrl-shift-left"),
        ("focus_right", "ctrl-shift-right"),
        ("focus_up", "ctrl-shift-up"),
        ("focus_down", "ctrl-shift-down"),
        ("next_tab", "ctrl-tab"),
        ("prev_tab", "ctrl-shift-tab"),
        ("copy", "ctrl-shift-c"),
        ("paste", "ctrl-shift-v"),
        ("profile_picker", "ctrl-shift-p"),
        ("search", "ctrl-shift-f"),
        ("link_hints", "ctrl-shift-h"),
        ("copy_mode", "ctrl-shift-b"),
        ("toggle_broadcast", ""),
        ("command_palette", "ctrl-shift-space"),
        ("zoom_in", "ctrl-="),
        ("zoom_out", "ctrl--"),
        ("zoom_reset", "ctrl-0"),
        ("prompt_up", "alt-shift-up"),
        ("prompt_down", "alt-shift-down"),
        ("settings", "ctrl-,"),
        ("reopen_tab", "ctrl-shift-r"),
        ("duplicate_tab", ""),
        ("rename_tab", ""),
        ("minimize_window", ""),
        ("maximize_window", ""),
        ("toggle_fullscreen", ""),
        ("swap_pane_next", ""),
        ("swap_pane_prev", ""),
        ("grow_pane", ""),
        ("shrink_pane", ""),
        ("rotate_split", ""),
        ("clear_scrollback", "ctrl-shift-k"),
        ("select_all", "ctrl-shift-a"),
        ("reset_terminal", ""),
        ("copy_screen", ""),
        ("clear_selection", ""),
        ("copy_current_line", ""),
        ("pane_maximize", "ctrl-shift-m"),
    ]
    .into_iter()
    .map(|(action, chord)| (action.to_string(), chord.to_string()))
    .collect()
}

/// Default chord per action, with `[keys]` overrides applied. An empty chord
/// removes the action's binding.
#[must_use]
pub fn resolve_keys(config: &Config) -> BTreeMap<String, String> {
    let mut keys = default_keys();
    for (action, chord) in &config.keys {
        let chord = chord.trim();
        if chord.is_empty() {
            keys.remove(action);
        } else {
            keys.insert(action.clone(), chord.to_string());
        }
    }
    keys
}

static CONFIG_PATH_OVERRIDE: std::sync::OnceLock<std::sync::Mutex<Option<PathBuf>>> =
    std::sync::OnceLock::new();

/// Override the config file path (used by `--config`). Session, layouts and
/// per-window save files derive their directory from this path.
pub fn set_config_path_override(path: PathBuf) {
    let slot = CONFIG_PATH_OVERRIDE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(path);
    }
}

/// Where the config file lives, honouring `ASPI_CONFIG` override, then the
/// platform config directory (`%APPDATA%` on Windows, `$XDG_CONFIG_HOME` on
/// Unix), then `~/.config`.
#[must_use]
pub fn default_path() -> PathBuf {
    if let Some(slot) = CONFIG_PATH_OVERRIDE.get()
        && let Ok(guard) = slot.lock()
        && let Some(path) = guard.as_ref()
    {
        return path.clone();
    }
    if let Some(path) = std::env::var_os("ASPI_CONFIG")
        && !path.is_empty()
    {
        return PathBuf::from(path);
    }
    #[cfg(windows)]
    if let Some(dir) = std::env::var_os("APPDATA")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join("aspi-k").join("config.toml");
    }
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join("aspi-k").join("config.toml");
    }
    let home = home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("aspi-k").join("config.toml")
}

/// User home directory (`$HOME` on Unix, `%USERPROFILE%` on Windows with the
/// other variable as a fallback).
#[must_use]
pub fn home_dir() -> Option<PathBuf> {
    let non_empty = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    #[cfg(windows)]
    let value = non_empty("USERPROFILE").or_else(|| non_empty("HOME"));
    #[cfg(not(windows))]
    let value = non_empty("HOME").or_else(|| non_empty("USERPROFILE"));
    value.map(PathBuf::from)
}

/// Read and parse the config at `path`.
///
/// A missing file yields [`Config::default`]. A malformed file is an error, so the
/// app can report it and keep running with defaults rather than silently ignoring
/// the user's settings.
///
/// # Errors
///
/// Returns a message suitable for showing to the user.
pub fn load(path: &Path) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => decode(&text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let mut config = Config::default();
            config.migrate_legacy();
            config.normalize();
            Ok(config)
        }
        Err(err) => Err(format!("could not read {}: {err}", path.display())),
    }
}

/// Parse config text, apply one-time migrations and normalize values.
///
/// # Errors
///
/// Returns a message when the TOML is invalid or contains unknown fields.
pub fn decode(text: &str) -> Result<Config, String> {
    let mut config = parse(text)?;
    config.migrate_legacy();
    config.normalize();
    Ok(config)
}

/// Write only the profiles section to `path` as a config-compatible TOML file
/// (`[profiles.<name>]`), creating parent directories if needed.
///
/// # Errors
///
/// Returns a message when serialising or writing fails.
pub fn export_profiles(path: &Path, profiles: &BTreeMap<String, Profile>) -> Result<(), String> {
    let profiles_value = toml::Value::try_from(profiles)
        .map_err(|err| format!("could not serialise profiles: {err}"))?;
    let mut root = toml::map::Map::new();
    root.insert("profiles".to_string(), profiles_value);
    let mut text = toml::to_string_pretty(&toml::Value::Table(root))
        .map_err(|err| format!("could not serialise profiles: {err}"))?;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("could not create {}: {err}", parent.display()))?;
    }
    std::fs::write(path, text).map_err(|err| format!("could not write {}: {err}", path.display()))
}

/// Read profiles from a config-compatible TOML file. Unknown keys/fields are
/// rejected by the same strict rules as `config.toml`.
///
/// # Errors
///
/// Returns a message when reading or parsing fails.
pub fn import_profiles(path: &Path) -> Result<BTreeMap<String, Profile>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("could not read {}: {err}", path.display()))?;
    let config = parse(&text)?;
    Ok(config.profiles)
}

/// Write `config` to `path` as TOML, creating parent directories if needed.
///
/// # Errors
///
/// Returns a message suitable for showing to the user.
pub fn save(path: &Path, config: &Config) -> Result<(), String> {
    let text = serialize(config)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("could not create {}: {err}", parent.display()))?;
    }
    std::fs::write(path, text).map_err(|err| format!("could not write {}: {err}", path.display()))
}

/// Serialise `config` to the canonical TOML written by aspi-k.
///
/// # Errors
///
/// Returns a message when serialising fails.
pub fn serialize(config: &Config) -> Result<String, String> {
    // Always stamp the schema version so legacy one-time migrations do not run
    // again after the user explicitly changes a migrated default.
    let mut stamped = config.clone();
    stamped.config_version = Some(
        stamped
            .config_version
            .unwrap_or(CONFIG_SCHEMA_VERSION)
            .max(CONFIG_SCHEMA_VERSION),
    );
    // Go through `toml::Value` so scalar keys are emitted before tables
    // regardless of the field order in the structs.
    let value = toml::Value::try_from(&stamped)
        .map_err(|err| format!("could not serialise config: {err}"))?;
    let mut text = toml::to_string_pretty(&value)
        .map_err(|err| format!("could not serialise config: {err}"))?;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(text)
}

/// Parse config text.
///
/// # Errors
///
/// Returns the TOML error with its position.
pub fn parse(text: &str) -> Result<Config, String> {
    toml::from_str(text).map_err(|err| err.to_string())
}

/// Modification time of `path`, or `None` if it does not exist.
///
/// Used for cheap hot-reload polling: the app compares this on a timer.
#[must_use]
pub fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The profile new tabs should use, and its name.
///
/// Order: `default_profile`, then a profile called `default`, then a synthetic
/// profile built from the legacy top-level `shell`, then an empty profile (platform
/// default shell, no args).
#[must_use]
pub fn active_profile(config: &Config) -> (String, Profile) {
    if let Some(name) = &config.default_profile
        && let Some(profile) = config.profiles.get(name)
    {
        return (name.clone(), profile.clone());
    }
    if let Some(profile) = config.profiles.get("default") {
        return ("default".to_string(), profile.clone());
    }
    (
        "default".to_string(),
        Profile {
            shell: config.shell.clone(),
            ..Profile::default()
        },
    )
}

/// Look up a profile by name, falling back to `active_profile` when `None` or
/// unknown.
#[must_use]
pub fn profile_named(config: &Config, name: Option<&str>) -> Profile {
    if let Some(name) = name
        && let Some(profile) = config.profiles.get(name)
    {
        return profile.clone();
    }
    active_profile(config).1
}

/// Names offered by the picker: `default` first, then the configured profiles.
#[must_use]
pub fn profile_names(config: &Config) -> Vec<String> {
    let mut names = vec!["default".to_string()];
    let mut seen = std::collections::BTreeSet::new();
    for name in &config.profile_order {
        if name != "default" && config.profiles.contains_key(name) && seen.insert(name.clone()) {
            names.push(name.clone());
        }
    }
    for name in config.profiles.keys() {
        if name != "default" && seen.insert(name.clone()) {
            names.push(name.clone());
        }
    }
    names
}

/// Expand a leading `~`, `~/`, or `~\` against the user's home directory.
#[must_use]
pub fn expand_home(path: &str) -> String {
    let Some(home) = home_dir() else {
        return path.to_string();
    };
    if path == "~" {
        return home.to_string_lossy().into_owned();
    }
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        return home.join(rest).to_string_lossy().into_owned();
    }
    path.to_string()
}

/// Resolve the configured theme: base palette by name (falling back to one-dark),
/// then hex overrides on top.
///
/// # Errors
///
/// Returns a message naming the invalid override value.
pub fn resolve_theme(config: &Config) -> Result<aspi_k_vt::Palette, String> {
    resolve_theme_named(config, &config.theme.name)
}

/// Resolve the configured theme for an OS appearance (`system_dark = true` for
/// dark). When `theme.follow_system` is set, uses `theme.dark`/`theme.light`;
/// otherwise behaves like [`resolve_theme`].
pub fn resolve_theme_with_appearance(
    config: &Config,
    system_dark: bool,
) -> Result<aspi_k_vt::Palette, String> {
    let name = if config.theme.follow_system {
        if system_dark {
            config.theme.dark.as_str()
        } else {
            config.theme.light.as_str()
        }
    } else {
        config.theme.name.as_str()
    };
    resolve_theme_named(config, name)
}

fn resolve_theme_named(config: &Config, theme_name: &str) -> Result<aspi_k_vt::Palette, String> {
    let mut palette =
        aspi_k_themes::by_name(theme_name).unwrap_or_else(aspi_k_vt::Palette::one_dark);

    if let Some(path) = &config.theme.import {
        let expanded = expand_home(path);
        let imported = aspi_k_themes::import(std::path::Path::new(&expanded))
            .map_err(|err| format!("theme.import {path:?}: {err}"))?;
        imported.apply(&mut palette);
    }

    let o = &config.theme.overrides;
    let mut overrides = aspi_k_themes::Overrides::default();
    if let Some(value) = &o.foreground {
        overrides.foreground = Some(
            aspi_k_themes::parse_hex(value)
                .map_err(|e| format!("theme.overrides.foreground: {e}"))?,
        );
    }
    if let Some(value) = &o.background {
        overrides.background = Some(
            aspi_k_themes::parse_hex(value)
                .map_err(|e| format!("theme.overrides.background: {e}"))?,
        );
    }
    if let Some(value) = &o.cursor {
        overrides.cursor = Some(
            aspi_k_themes::parse_hex(value).map_err(|e| format!("theme.overrides.cursor: {e}"))?,
        );
    }
    if let Some(value) = &o.selection {
        overrides.selection = Some(
            aspi_k_themes::parse_hex(value)
                .map_err(|e| format!("theme.overrides.selection: {e}"))?,
        );
    }
    if let Some(ansi) = &o.ansi {
        if ansi.len() != 16 {
            return Err(format!(
                "theme.overrides.ansi: expected 16 colours, got {}",
                ansi.len()
            ));
        }
        let mut parsed = [aspi_k_vt::Rgb::default(); 16];
        for (i, value) in ansi.iter().enumerate() {
            parsed[i] = aspi_k_themes::parse_hex(value)
                .map_err(|e| format!("theme.overrides.ansi[{i}]: {e}"))?;
        }
        overrides.ansi = Some(parsed);
    }
    overrides.apply(&mut palette);
    Ok(palette)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_parses_with_all_fields() {
        let cfg = parse(
            r#"
            default_profile = "work"

            [profiles.work]
            shell = "/bin/zsh"
            args = ["-l"]
            cwd = "~/projects"
            env = { EDITOR = "nvim" }
            "#,
        )
        .unwrap();
        let (name, profile) = active_profile(&cfg);
        assert_eq!(name, "work");
        assert_eq!(profile.shell.as_deref(), Some("/bin/zsh"));
        assert_eq!(profile.args, vec!["-l"]);
        assert_eq!(profile.env.get("EDITOR").map(String::as_str), Some("nvim"));
    }

    #[test]
    fn default_profile_falls_back_to_a_profile_called_default() {
        let cfg = parse("[profiles.default]\nshell = \"/bin/sh\"\n").unwrap();
        let (name, profile) = active_profile(&cfg);
        assert_eq!(name, "default");
        assert_eq!(profile.shell.as_deref(), Some("/bin/sh"));
    }

    #[test]
    fn legacy_top_level_shell_still_works() {
        let cfg = parse("shell = \"/bin/dash\"\n").unwrap();
        let (_, profile) = active_profile(&cfg);
        assert_eq!(profile.shell.as_deref(), Some("/bin/dash"));
    }

    #[test]
    fn unknown_profile_names_fall_back() {
        let cfg = parse(
            r#"
            default_profile = "nope"
            [profiles.default]
            shell = "/bin/sh"
            "#,
        )
        .unwrap();
        let (name, _) = active_profile(&cfg);
        assert_eq!(name, "default");
    }

    #[test]
    fn tilde_expands_against_home() {
        let profile = Profile {
            cwd: Some("~/projects".to_string()),
            ..Profile::default()
        };
        let home = home_dir().unwrap_or_else(|| PathBuf::from("."));
        assert_eq!(profile.resolved_cwd(), Some(home.join("projects")));
        assert_eq!(expand_home("~"), home.to_string_lossy());
        assert_eq!(
            expand_home("~\\projects"),
            home.join("projects").to_string_lossy()
        );
        assert_eq!(expand_home("relative/path"), "relative/path");
    }

    #[test]
    fn profile_typos_are_rejected() {
        let err = parse("[profiles.x]\nshel = \"/bin/sh\"\n").unwrap_err();
        assert!(err.contains("shel"), "{err}");
    }

    #[test]
    fn profile_names_put_default_first() {
        let cfg =
            parse("[profiles.work]\nshell = \"/bin/zsh\"\n[profiles.mail]\nshell = \"/bin/sh\"\n")
                .unwrap();
        let names = profile_names(&cfg);
        assert_eq!(names[0], "default");
        assert!(names.contains(&"work".to_string()));
        assert!(names.contains(&"mail".to_string()));
    }

    #[test]
    fn profile_order_is_respected_and_normalized() {
        let cfg = parse(
            "profile_order = [\"mail\", \"work\"]\n[profiles.work]\nshell = \"/bin/zsh\"\n[profiles.mail]\nshell = \"/bin/sh\"\n[profiles.extra]\nshell = \"/bin/dash\"\n",
        )
        .unwrap();
        assert_eq!(
            profile_names(&cfg),
            vec!["default", "mail", "work", "extra"]
        );

        let mut cfg = cfg;
        cfg.profile_order = vec!["work".into(), "missing".into(), "work".into()];
        cfg.normalize();
        assert_eq!(cfg.profile_order, vec!["work", "extra", "mail"]);
    }

    #[test]
    fn profile_named_falls_back_when_unknown() {
        let cfg = parse("shell = \"/bin/dash\"\n").unwrap();
        assert_eq!(
            profile_named(&cfg, Some("nope")).shell.as_deref(),
            Some("/bin/dash")
        );
    }

    #[test]
    fn missing_file_uses_defaults() {
        let cfg = load(Path::new("/nonexistent/aspi-k/config.toml")).unwrap();
        assert_eq!(cfg.config_version, Some(CONFIG_SCHEMA_VERSION));
        assert_eq!(cfg.restore_shell_env, Config::default().restore_shell_env);
        assert_eq!(cfg.auto_update_check, Config::default().auto_update_check);
        assert_eq!(cfg.scrollback, Config::default().scrollback);
    }

    #[test]
    fn empty_file_is_valid() {
        assert_eq!(parse("").unwrap(), Config::default());
    }

    #[test]
    fn parses_a_full_config() {
        let cfg = parse(
            r##"
            scrollback = 5000
            shell = "/bin/zsh"

            [font]
            family = "JetBrains Mono"
            size = 16.0

            [theme]
            name = "dracula"

            [theme.overrides]
            background = "#101010"
            "##,
        )
        .unwrap();
        assert_eq!(cfg.scrollback, 5000);
        assert_eq!(cfg.shell.as_deref(), Some("/bin/zsh"));
        assert_eq!(cfg.font.family, "JetBrains Mono");
        assert_eq!(cfg.font.size, 16.0);
        assert_eq!(cfg.theme.name, "dracula");
        assert_eq!(cfg.theme.overrides.background.as_deref(), Some("#101010"));
    }

    #[test]
    fn unknown_keys_are_an_error_not_silence() {
        let err = parse("font_size = 16").unwrap_err();
        assert!(err.contains("font_size"), "should name the key: {err}");
    }

    #[test]
    fn persistence_and_shell_env_options_parse_with_defaults() {
        let defaults = parse("").unwrap();
        assert!(defaults.persist_scrollback);
        assert!(defaults.restore_shell_env);
        assert!(defaults.auto_update_check);
        let cfg = parse(
            "persist_scrollback = false\nrestore_shell_env = false\nseparate_pane_history = false\nauto_update_check = false\n",
        )
        .unwrap();
        assert!(!cfg.persist_scrollback);
        assert!(!cfg.restore_shell_env);
        assert!(!cfg.separate_pane_history);
        assert!(!cfg.auto_update_check);
        let serialized = toml::to_string(&cfg).unwrap();
        assert!(serialized.contains("persist_scrollback = false"));
        assert!(serialized.contains("restore_shell_env = false"));
        assert!(serialized.contains("separate_pane_history = false"));
        assert!(serialized.contains("auto_update_check = false"));
    }

    #[test]
    fn legacy_config_migrates_restore_shell_env_once() {
        let dir = std::env::temp_dir().join(format!(
            "aspi-k-config-migrate-{}-{}",
            std::process::id(),
            CONFIG_SCHEMA_VERSION
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        // Old app auto-wrote the old default `false` without a schema marker.
        std::fs::write(&path, "restore_shell_env = false\nscrollback = 8000\n").unwrap();
        let cfg = load(&path).unwrap();
        assert!(cfg.restore_shell_env);
        assert_eq!(cfg.scrollback, 8000);
        assert_eq!(cfg.config_version, Some(CONFIG_SCHEMA_VERSION));
        // Saving writes the marker, so an explicit opt-out afterwards sticks.
        save(&path, &cfg).unwrap();
        let mut opted_out = cfg.clone();
        opted_out.restore_shell_env = false;
        save(&path, &opted_out).unwrap();
        assert!(!load(&path).unwrap().restore_shell_env);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn v2_restore_shell_env_opt_out_is_respected_after_v3_migration() {
        let cfg = parse("config_version = 2\nrestore_shell_env = false\n").unwrap();
        // `load` applies migrations; parse alone keeps explicit v2 values.
        assert!(!cfg.restore_shell_env);
        let dir = std::env::temp_dir().join(format!(
            "aspi-k-config-v3-migrate-{}-{}",
            std::process::id(),
            CONFIG_SCHEMA_VERSION
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "config_version = 2\nrestore_shell_env = false\ndefault_layout = \"work\"\n",
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        assert!(!loaded.restore_shell_env);
        assert_eq!(loaded.default_workspace.as_deref(), Some("work"));
        assert_eq!(loaded.config_version, Some(CONFIG_SCHEMA_VERSION));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_default_layout_migrates_to_default_workspace() {
        let cfg = parse("default_layout = \"moderust\"\n").unwrap();
        assert_eq!(cfg.default_workspace.as_deref(), Some("moderust"));
        let serialized = toml::to_string(&cfg).unwrap();
        assert!(serialized.contains("default_workspace = \"moderust\""));
        assert!(!serialized.contains("default_layout"));
    }

    #[test]
    fn malformed_toml_is_an_error() {
        assert!(parse("scrollback = ").is_err());
    }

    #[test]
    fn theme_resolution_uses_overrides() {
        let cfg = parse(
            r##"
            [theme]
            name = "one-dark"
            [theme.overrides]
            background = "#010203"
            "##,
        )
        .unwrap();
        let palette = resolve_theme(&cfg).unwrap();
        assert_eq!(palette.background, aspi_k_vt::Rgb::new(1, 2, 3));
    }

    #[test]
    fn bad_override_names_the_field() {
        let cfg = parse(
            r#"
            [theme.overrides]
            cursor = "nope"
            "#,
        )
        .unwrap();
        let err = resolve_theme(&cfg).unwrap_err();
        assert!(err.contains("theme.overrides.cursor"), "{err}");
    }

    #[test]
    fn tcp_profile_parses_and_detects() {
        let mut cfg = parse(
            "[profiles.raw]\ntcp = \"  localhost:6379  \"\n\n[profiles.empty]\ntcp = \"  \"\n",
        )
        .unwrap();
        cfg.normalize();
        let raw = &cfg.profiles["raw"];
        assert_eq!(raw.tcp.as_deref(), Some("localhost:6379"));
        assert!(raw.is_tcp());
        assert!(!raw.is_ssh());
        assert!(!raw.is_serial());
        assert!(!cfg.profiles["empty"].is_tcp());
        assert_eq!(cfg.profiles["empty"].tcp, None);
    }

    #[test]
    fn startup_commands_parse_for_config_and_profiles() {
        let mut cfg = parse(
            "startup_commands = [\"  echo top  \", \"\", \"ls\"]\n\n[profiles.work]\nstartup_commands = [\"tmux attach\", \"  \"]\n",
        )
        .unwrap();
        cfg.normalize();
        assert_eq!(cfg.startup_commands, vec!["echo top", "ls"]);
        assert_eq!(cfg.profiles["work"].startup_commands, vec!["tmux attach"]);
        assert!(default_keys().contains_key("toggle_broadcast"));
    }

    #[test]
    fn triggers_parse_and_normalize_invalid_entries() {
        let mut cfg = parse(
            "[[triggers]]\npattern = \"(?i)error\"\naction = \"bell\"\ntitle = \" Build \"\nbody = \"\"\n\n[[triggers]]\npattern = \"[\"\n\n[[triggers]]\npattern = \"ok\"\naction = \"attention\"\nenabled = false\n",
        )
        .unwrap();
        cfg.normalize();
        assert_eq!(cfg.triggers.len(), 2);
        assert_eq!(cfg.triggers[0].pattern, "(?i)error");
        assert_eq!(cfg.triggers[0].action, TriggerAction::Bell);
        assert_eq!(cfg.triggers[0].title, "Build");
        assert_eq!(cfg.triggers[0].body, "$0");
        assert_eq!(cfg.triggers[1].action, TriggerAction::Attention);
        assert!(!cfg.triggers[1].enabled);
        assert_eq!(TriggerAction::Notify.label(), "notify");
    }

    #[test]
    fn symbol_map_parses_ranges_and_normalizes_entries() {
        assert_eq!(parse_unicode_range("U+E0A0"), Some(0xE0A0..=0xE0A0));
        assert_eq!(parse_unicode_range("U+E0A0-U+E0A3"), Some(0xE0A0..=0xE0A3));
        assert_eq!(parse_unicode_range("0x2500-257f"), Some(0x2500..=0x257F));
        assert_eq!(parse_unicode_range("U+E0A3-U+E0A0"), None);
        assert_eq!(parse_unicode_range("nope"), None);
        assert_eq!(parse_unicode_range("U+110000"), None);

        let mut cfg = parse(
            "[font]\n[font.symbol_map]\n\" U+E0A0-U+E0A3 \" = \" Symbols Nerd Font \"\n\"U+2500-U+257F,U+E0B0\" = \"Mono\"\n\"U+ZZZZ\" = \"X\"\n\"U+E000\" = \"  \"\n",
        )
        .unwrap();
        cfg.normalize();
        assert_eq!(
            cfg.font.symbol_map.get("U+E0A0-U+E0A3").map(String::as_str),
            Some("Symbols Nerd Font")
        );
        assert!(!cfg.font.symbol_map.contains_key("U+ZZZZ"));
        assert!(!cfg.font.symbol_map.contains_key("U+E000"));
        let parsed = parse_symbol_map(&cfg.font);
        assert!(parsed.contains(&(0xE0A0..=0xE0A3, "Symbols Nerd Font".to_string())));
        assert!(parsed.contains(&(0x2500..=0x257F, "Mono".to_string())));
        assert!(parsed.contains(&(0xE0B0..=0xE0B0, "Mono".to_string())));
    }

    #[test]
    fn minimum_contrast_parses_and_normalizes() {
        let mut cfg = parse("[font]\nminimum_contrast = 7.5\n").unwrap();
        cfg.normalize();
        assert_eq!(cfg.font.minimum_contrast, 7.5);
        cfg.font.minimum_contrast = 0.5;
        cfg.normalize();
        assert_eq!(cfg.font.minimum_contrast, 1.0);
        cfg.font.minimum_contrast = 99.0;
        cfg.normalize();
        assert_eq!(cfg.font.minimum_contrast, 21.0);
        cfg.font.minimum_contrast = f32::NAN;
        cfg.normalize();
        assert_eq!(cfg.font.minimum_contrast, 1.0);
    }

    #[test]
    fn per_style_font_families_parse_and_normalize() {
        let mut cfg = parse(
            "[font]\nfamily = \"Mono\"\nbold_family = \" Mono Bold \"\nitalic_family = \"\"\nbold_italic_family = \" Mono BI \"\n",
        )
        .unwrap();
        cfg.normalize();
        assert_eq!(cfg.font.bold_family.as_deref(), Some("Mono Bold"));
        assert_eq!(cfg.font.bold_italic_family.as_deref(), Some("Mono BI"));
        assert_eq!(cfg.font.italic_family, None);
        cfg.font.bold_family = Some("   ".into());
        cfg.font.bold_italic_family = Some("\t".into());
        cfg.normalize();
        assert_eq!(cfg.font.bold_family, None);
        assert_eq!(cfg.font.bold_italic_family, None);
        assert_eq!(cfg.font.italic_family, None);
    }

    #[test]
    fn follow_system_theme_switches_light_and_dark() {
        let cfg =
            parse("[theme]\nfollow_system = true\nlight = \"one-light\"\ndark = \"dracula\"\n")
                .unwrap();
        let light = resolve_theme_with_appearance(&cfg, false).unwrap();
        let dark = resolve_theme_with_appearance(&cfg, true).unwrap();
        assert_eq!(
            light.background,
            aspi_k_themes::by_name("one-light").unwrap().background
        );
        assert_eq!(
            dark.background,
            aspi_k_themes::by_name("dracula").unwrap().background
        );
        assert_eq!(
            resolve_theme(&cfg).unwrap().background,
            aspi_k_themes::by_name("one-dark").unwrap().background
        );
        // Manual mode ignores light/dark even when set.
        let manual = parse("[theme]\nname = \"gruvbox-dark\"\nfollow_system = false\n").unwrap();
        assert_eq!(
            resolve_theme_with_appearance(&manual, false)
                .unwrap()
                .background,
            aspi_k_themes::by_name("gruvbox-dark").unwrap().background
        );
    }

    #[test]
    fn empty_theme_names_normalize_to_defaults() {
        let mut cfg = parse("[theme]\nname = \" \"\nlight = \"\"\ndark = \"  \"\n").unwrap();
        cfg.normalize();
        assert_eq!(cfg.theme.name, "one-dark");
        assert_eq!(cfg.theme.light, "one-light");
        assert_eq!(cfg.theme.dark, "one-dark");
    }

    #[test]
    fn unknown_theme_falls_back_to_one_dark() {
        let cfg = parse("[theme]\nname = \"nope\"\n").unwrap();
        let palette = resolve_theme(&cfg).unwrap();
        assert_eq!(palette, aspi_k_vt::Palette::one_dark());
    }
}

#[cfg(test)]
mod profile_io_tests {
    use super::*;

    #[test]
    fn export_import_profiles_round_trips() {
        let mut profiles = BTreeMap::new();
        profiles.insert(
            "work".to_string(),
            Profile {
                shell: Some("/bin/zsh".to_string()),
                ssh: None,
                remote_command: None,
                args: vec!["-l".to_string()],
                cwd: Some("~/projects".to_string()),
                env: BTreeMap::from([("EDITOR".to_string(), "nvim".to_string())]),
                ..Profile::default()
            },
        );
        profiles.insert(
            "prod".to_string(),
            Profile {
                ssh: Some("deploy@example.com:2222".to_string()),
                remote_command: Some("tmux attach".to_string()),
                ..Default::default()
            },
        );
        let dir = std::env::temp_dir().join(format!("aspi-k-profiles-{}", std::process::id()));
        let path = dir.join("profiles.toml");
        export_profiles(&path, &profiles).expect("export");
        let text = std::fs::read_to_string(&path).expect("read export");
        assert!(text.contains("[profiles.work]"), "{text}");
        assert_eq!(import_profiles(&path).unwrap(), profiles);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod save_tests {
    use super::*;

    #[test]
    fn save_round_trips_through_parse() {
        let mut config = Config {
            config_version: Some(CONFIG_SCHEMA_VERSION),
            ..Config::default()
        };
        config.theme.name = "dracula".into();
        config.font.size = 16.0;
        config.scrollback = 5000;
        config.profiles.insert(
            "work".into(),
            Profile {
                shell: Some("/bin/zsh".into()),
                ssh: None,
                remote_command: None,
                args: vec!["-l".into()],
                cwd: Some("/tmp".into()),
                env: BTreeMap::from([("FOO".to_string(), "bar".to_string())]),
                ..Profile::default()
            },
        );
        let dir = std::env::temp_dir().join(format!("aspi-k-config-{}", std::process::id()));
        let path = dir.join("config.toml");
        save(&path, &config).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        let parsed = parse(&text).expect("parse round-trip");
        assert_eq!(parsed, config);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;

    #[test]
    fn ssh_profiles_parse_and_default_to_none() {
        let cfg = parse(
            "[profiles.prod]\nssh = \"deploy@example.com:2222\"\nargs = [\"-o\", \"ServerAliveInterval=30\"]",
        )
        .unwrap();
        let profile = cfg.profiles.get("prod").unwrap();
        assert_eq!(profile.ssh.as_deref(), Some("deploy@example.com:2222"));
        assert!(profile.is_ssh());
        assert_eq!(profile.args, vec!["-o", "ServerAliveInterval=30"]);
        assert!(profile.remote_command.is_none());

        let with_cmd =
            parse("[profiles.tmux]\nssh = \"dev@box\"\nremote_command = \"tmux attach\"").unwrap();
        assert_eq!(
            with_cmd.profiles["tmux"].remote_command.as_deref(),
            Some("tmux attach")
        );
        assert!(!Profile::default().is_ssh());

        // Old config without `ssh` still parses.
        let old = parse("[profiles.local]\nshell = \"/bin/bash\"").unwrap();
        assert!(old.profiles["local"].ssh.is_none());
        assert!(!old.profiles["local"].is_ssh());
    }

    #[test]
    fn normalize_clamps_and_cleans_invalid_values() {
        let mut config = Config::default();
        config.font.size = 500.0;
        config.font.family = "  ".into();
        config.font.fallbacks = vec!["  ".into(), " Mono ".into(), "Emoji".into()];
        config.scrollback = 999_999;
        config.window.opacity = 3.0;
        config.shell = Some("   ".into());
        config.default_profile = Some(" ".into());
        config.default_workspace = Some("".into());
        config.normalize();
        assert_eq!(config.font.size, 72.0);
        assert_eq!(config.font.family, DEFAULT_FONT_FAMILY);
        assert_eq!(config.font.fallbacks, vec!["Mono", "Emoji"]);
        assert_eq!(config.scrollback, 100_000);
        assert_eq!(config.window.opacity, 1.0);
        assert_eq!(config.shell, None);
        assert_eq!(config.default_profile, None);
        assert_eq!(config.default_workspace, None);
        config.font.size = f32::NAN;
        config.window.opacity = f32::NAN;
        config.normalize();
        assert_eq!(config.font.size, 14.0);
        assert_eq!(config.window.opacity, 1.0);
    }

    #[test]
    fn window_style_defaults_and_parses() {
        let default = Config::default();
        assert_eq!(default.window.opacity, 1.0);
        assert!(!default.window.blur);
        let cfg = parse("[window]\nopacity = 0.85\nblur = true").unwrap();
        assert_eq!(cfg.window.opacity, 0.85);
        assert!(cfg.window.blur);
    }

    #[test]
    fn font_ligatures_default_on_and_parse() {
        assert!(Font::default().ligatures);
        let cfg = parse("[font]\nligatures = false").unwrap();
        assert!(!cfg.font.ligatures);
        let cfg = parse("[font]\nfamily = \"Mono\"").unwrap();
        assert!(cfg.font.ligatures, "old configs keep ligatures enabled");
    }

    #[test]
    fn clipboard_read_defaults_off_and_parses() {
        assert!(!Config::default().clipboard_read);
        let cfg = parse("clipboard_read = true").unwrap();
        assert!(cfg.clipboard_read);
    }

    #[test]
    fn keys_default_override_and_unbind() {
        let mut config = Config::default();
        config.keys.insert("new_tab".into(), "alt-n".into());
        config.keys.insert("copy".into(), String::new());
        let keys = resolve_keys(&config);
        assert_eq!(keys.get("new_tab").map(String::as_str), Some("alt-n"));
        assert!(!keys.contains_key("copy"));
        assert_eq!(keys.get("search").map(String::as_str), Some("ctrl-shift-f"));
        assert_eq!(keys.get("settings").map(String::as_str), Some("ctrl-,"));
    }
}

#[cfg(test)]
mod import_tests {
    use super::*;

    #[test]
    fn theme_import_applies_below_inline_overrides() {
        let dir = std::env::temp_dir().join(format!("aspi-k-theme-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("kitty.conf");
        std::fs::write(
            &file,
            "background #010203\nforeground #040506\ncursor #070809\n",
        )
        .unwrap();
        let cfg = parse(&format!(
            "[theme]\nname = \"dracula\"\nimport = {:?}\n\n[theme.overrides]\nforeground = \"#0a0b0c\"\n",
            file.display().to_string()
        ))
        .unwrap();
        let palette = resolve_theme(&cfg).unwrap();
        assert_eq!(palette.background, aspi_k_vt::Rgb::new(1, 2, 3));
        assert_eq!(palette.foreground, aspi_k_vt::Rgb::new(0x0a, 0x0b, 0x0c));
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod connection_tests {
    use super::*;

    #[test]
    fn serial_and_tunnel_profile_fields_round_trip_and_normalize() {
        let text = r#"
[profiles.board]
serial = "  /dev/ttyUSB0  "
baud = 100
forwards = ["  L 8080:localhost:80  ", " ", "D 1080"]
group = "  lab  "
"#;
        let mut config = parse(text).expect("parse");
        config.normalize();
        let profile = &config.profiles["board"];
        assert_eq!(profile.serial.as_deref(), Some("/dev/ttyUSB0"));
        assert_eq!(profile.baud, Some(300));
        assert_eq!(profile.forwards, vec!["L 8080:localhost:80", "D 1080"]);
        assert_eq!(profile.group.as_deref(), Some("lab"));
        assert!(profile.is_serial());

        let mut blank = parse("[profiles.x]\nserial = \"\"\ngroup = \" \"\n").unwrap();
        blank.normalize();
        assert!(blank.profiles["x"].serial.is_none());
        assert!(blank.profiles["x"].group.is_none());
        assert!(!blank.profiles["x"].is_serial());
    }
}

#[cfg(test)]
mod tabs_style_tests {
    use super::*;

    #[test]
    fn tabs_style_parses_and_normalizes_colors() {
        let mut config = parse(
            "[tabs]\nposition = \"bottom\"\ncompact = true\nactive_color = \"#112233\"\ninactive_color = \"bad\"\n",
        )
        .expect("parse");
        assert_eq!(config.tabs.position, TabBarPosition::Bottom);
        assert!(config.tabs.compact);
        config.normalize();
        assert_eq!(config.tabs.active_color.as_deref(), Some("#112233"));
        assert!(config.tabs.inactive_color.is_none());
        assert_eq!(TabBarPosition::Top.next(), TabBarPosition::Bottom);
        assert_eq!(TabBarPosition::Bottom.next(), TabBarPosition::Hidden);
        assert_eq!(TabBarPosition::Hidden.next(), TabBarPosition::Top);
    }
}

#[cfg(test)]
mod font_feature_tests {
    use super::*;

    #[test]
    fn font_feature_parser_and_normalization() {
        assert_eq!(parse_font_feature("+ss01"), Some(("ss01".into(), 1)));
        assert_eq!(parse_font_feature("-calt"), Some(("calt".into(), 0)));
        assert_eq!(parse_font_feature("smpl=2"), Some(("smpl".into(), 2)));
        assert_eq!(parse_font_feature("liga"), Some(("liga".into(), 1)));
        assert!(parse_font_feature("bad").is_none());
        assert!(parse_font_feature("abc!").is_none());
        assert!(parse_font_feature("smpl=x").is_none());
        let mut config = parse("[font]\nfeatures = [\"+ss01\", \"bad\", \"-calt\"]\n").unwrap();
        config.normalize();
        assert_eq!(config.font.features, vec!["+ss01", "-calt"]);
    }
}
