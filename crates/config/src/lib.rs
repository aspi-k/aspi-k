// SPDX-License-Identifier: AGPL-3.0-or-later

//! User configuration for aspi-k.
//!
//! The file lives at `$XDG_CONFIG_HOME/aspi-k/config.toml` (or
//! `~/.config/aspi-k/config.toml`). A missing file is not an error — every field has
//! a default, so an empty config is valid and a user can delete the file to reset.
//!
//! Unknown keys are rejected (`deny_unknown_fields`) on purpose: a typo like
//! `font_size = 16` silently doing nothing is worse than an error naming the key.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Top-level configuration.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub font: Font,
    pub theme: Theme,
    /// Lines of scrollback kept per terminal.
    pub scrollback: usize,
    /// Shell to spawn. `None` means `$SHELL`, then `/bin/bash`, then `/bin/sh`.
    pub shell: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font: Font::default(),
            theme: Theme::default(),
            scrollback: 10_000,
            shell: None,
        }
    }
}

/// `[font]` section.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Font {
    pub family: String,
    /// Point size in logical pixels.
    pub size: f32,
}

impl Default for Font {
    fn default() -> Self {
        Self {
            family: "DejaVu Sans Mono".to_string(),
            size: 14.0,
        }
    }
}

/// `[theme]` section: a built-in name plus optional colour overrides.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    pub name: String,
    pub overrides: ThemeOverrides,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            name: "one-dark".to_string(),
            overrides: ThemeOverrides::default(),
        }
    }
}

/// `[theme.overrides]`: hex colours laid over the named theme.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeOverrides {
    pub foreground: Option<String>,
    pub background: Option<String>,
    pub cursor: Option<String>,
    pub selection: Option<String>,
    /// 16 `#rrggbb` strings, ANSI 0-15.
    pub ansi: Option<Vec<String>>,
}

/// Where the config file lives, honouring `XDG_CONFIG_HOME`.
#[must_use]
pub fn default_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join("aspi-k").join("config.toml");
    }
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from);
    home.join(".config").join("aspi-k").join("config.toml")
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
        Ok(text) => parse(&text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(err) => Err(format!("could not read {}: {err}", path.display())),
    }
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

/// Resolve the configured theme: base palette by name (falling back to one-dark),
/// then hex overrides on top.
///
/// # Errors
///
/// Returns a message naming the invalid override value.
pub fn resolve_theme(config: &Config) -> Result<aspi_k_vt::Palette, String> {
    let mut palette =
        aspi_k_themes::by_name(&config.theme.name).unwrap_or_else(aspi_k_vt::Palette::one_dark);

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
    fn missing_file_uses_defaults() {
        let cfg = load(Path::new("/nonexistent/aspi-k/config.toml")).unwrap();
        assert_eq!(cfg, Config::default());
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
    fn unknown_theme_falls_back_to_one_dark() {
        let cfg = parse("[theme]\nname = \"nope\"\n").unwrap();
        let palette = resolve_theme(&cfg).unwrap();
        assert_eq!(palette, aspi_k_vt::Palette::one_dark());
    }
}
