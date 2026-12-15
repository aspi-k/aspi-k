// SPDX-License-Identifier: AGPL-3.0-or-later

//! Colour schemes for aspi-k.
//!
//! A theme is exactly an [`aspi_k_vt::Palette`] plus a name. Keeping it that way
//! means the renderer never learns about themes — it already takes a `Palette`
//! (`ARCHITECTURE.md` rule R1).

#![forbid(unsafe_code)]

use aspi_k_vt::{Palette, Rgb};

/// A named colour scheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: &'static str,
    pub palette: Palette,
}

/// Parse `#rrggbb` (or `rrggbb`) into an [`Rgb`].
///
/// # Errors
///
/// Returns a message naming the offending value; config files are hand-edited, so
/// `invalid #fg colour "#zzz"` is more useful than a parse error.
pub fn parse_hex(value: &str) -> Result<Rgb, String> {
    let hex = value.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return Err(format!("expected #rrggbb, got {value:?}"));
    }
    let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| format!("invalid hex in {value:?}"))?;
    let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| format!("invalid hex in {value:?}"))?;
    let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| format!("invalid hex in {value:?}"))?;
    Ok(Rgb::new(r, g, b))
}

/// Format an [`Rgb`] as `#rrggbb`.
#[must_use]
pub fn format_hex(color: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

/// Colour overrides applied on top of a base theme.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    pub cursor: Option<Rgb>,
    pub selection: Option<Rgb>,
    /// All 16 ANSI slots, in order, if provided.
    pub ansi: Option<[Rgb; 16]>,
}

impl Overrides {
    /// Apply these overrides to `palette`.
    pub fn apply(&self, palette: &mut Palette) {
        if let Some(c) = self.foreground {
            palette.foreground = c;
        }
        if let Some(c) = self.background {
            palette.background = c;
        }
        if let Some(c) = self.cursor {
            palette.cursor = c;
        }
        if let Some(c) = self.selection {
            palette.selection = c;
        }
        if let Some(ansi) = self.ansi {
            palette.ansi = ansi;
        }
    }
}

/// Parse the colour lines of a kitty `.conf`: `foreground`, `background`,
/// `cursor`, `selection_background`/`selection_foreground`, `color0`..`color15`.
///
/// # Errors
///
/// Returns a message naming the offending key or "no colours found".
pub fn parse_kitty(text: &str) -> Result<Overrides, String> {
    let mut o = Overrides::default();
    let mut ansi: [Option<Rgb>; 16] = [None; 16];
    let mut selection_fg = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(key), Some(value)) = (parts.next(), parts.next()) else {
            continue;
        };
        let color = || parse_hex(value).map_err(|e| format!("{key}: {e}"));
        match key {
            "foreground" => o.foreground = Some(color()?),
            "background" => o.background = Some(color()?),
            "cursor" => o.cursor = Some(color()?),
            "selection_background" => o.selection = Some(color()?),
            "selection_foreground" => selection_fg = Some(color()?),
            other => {
                if let Some(rest) = other.strip_prefix("color")
                    && let Ok(index) = rest.parse::<usize>()
                    && index < 16
                {
                    ansi[index] = Some(color()?);
                }
            }
        }
    }
    if o.selection.is_none() {
        o.selection = selection_fg;
    }
    if let Some(all) = complete_ansi(&ansi) {
        o.ansi = Some(all);
    }
    if o.foreground.is_none()
        && o.background.is_none()
        && o.cursor.is_none()
        && o.selection.is_none()
        && o.ansi.is_none()
    {
        return Err("no colours found".to_string());
    }
    Ok(o)
}

/// Parse an alacritty `[colors]` block: `primary`, `cursor`, `selection`,
/// `normal` and `bright` tables.
///
/// # Errors
///
/// Returns a message naming the offending key or "no colours found".
pub fn parse_alacritty(text: &str) -> Result<Overrides, String> {
    let mut o = Overrides::default();
    let mut ansi: [Option<Rgb>; 16] = [None; 16];
    let mut cursor_text = None;
    let mut section = String::new();
    for raw in text.lines() {
        let line = strip_toml_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.trim().to_string();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim().trim_matches('"');
        let color = || parse_hex(value).map_err(|e| format!("{section}.{key}: {e}"));
        match (section.as_str(), key) {
            ("colors.primary", "foreground") => o.foreground = Some(color()?),
            ("colors.primary", "background") => o.background = Some(color()?),
            ("colors.cursor", "cursor") => o.cursor = Some(color()?),
            ("colors.cursor", "text") => cursor_text = Some(color()?),
            ("colors.selection", "background") => o.selection = Some(color()?),
            ("colors.normal", name) => {
                if let Some(slot) = ansi_name(name) {
                    ansi[slot] = Some(color()?);
                }
            }
            ("colors.bright", name) => {
                if let Some(slot) = ansi_name(name) {
                    ansi[slot + 8] = Some(color()?);
                }
            }
            _ => {}
        }
    }
    if o.selection.is_none() {
        o.selection = cursor_text;
    }
    if let Some(all) = complete_ansi(&ansi) {
        o.ansi = Some(all);
    }
    if o.foreground.is_none()
        && o.background.is_none()
        && o.cursor.is_none()
        && o.selection.is_none()
        && o.ansi.is_none()
    {
        return Err("no colours found".to_string());
    }
    Ok(o)
}

/// Import a theme file: alacritty TOML (has `[colors.`) or kitty `.conf`.
///
/// # Errors
///
/// Returns a message when the file cannot be read or has no colours.
pub fn import(path: &std::path::Path) -> Result<Overrides, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("could not read {}: {err}", path.display()))?;
    if text.contains("[colors.") {
        parse_alacritty(&text)
    } else {
        parse_kitty(&text)
    }
}

fn complete_ansi(ansi: &[Option<Rgb>; 16]) -> Option<[Rgb; 16]> {
    let mut out = [Rgb::default(); 16];
    for (i, slot) in ansi.iter().enumerate() {
        out[i] = (*slot)?;
    }
    Some(out)
}

fn ansi_name(name: &str) -> Option<usize> {
    match name {
        "black" => Some(0),
        "red" => Some(1),
        "green" => Some(2),
        "yellow" => Some(3),
        "blue" => Some(4),
        "magenta" => Some(5),
        "cyan" => Some(6),
        "white" => Some(7),
        _ => None,
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    for (i, byte) in bytes.iter().enumerate() {
        if *byte == b'#'
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            && bytes[..i].iter().filter(|b| **b == b'"').count() % 2 == 0
        {
            return &line[..i];
        }
    }
    line
}

/// The built-in themes, in the order they are listed to the user.
#[must_use]
pub fn builtin() -> Vec<Theme> {
    vec![
        Theme {
            name: "one-dark",
            palette: Palette::one_dark(),
        },
        Theme {
            name: "dracula",
            palette: Palette {
                ansi: [
                    Rgb::new(0x21, 0x22, 0x2c),
                    Rgb::new(0xff, 0x55, 0x55),
                    Rgb::new(0x50, 0xfa, 0x7b),
                    Rgb::new(0xf1, 0xfa, 0x8c),
                    Rgb::new(0xbd, 0x93, 0xf9),
                    Rgb::new(0xff, 0x79, 0xc6),
                    Rgb::new(0x8b, 0xe9, 0xfd),
                    Rgb::new(0xf8, 0xf8, 0xf2),
                    Rgb::new(0x62, 0x72, 0xa4),
                    Rgb::new(0xff, 0x6e, 0x6e),
                    Rgb::new(0x69, 0xff, 0x94),
                    Rgb::new(0xff, 0xff, 0xa5),
                    Rgb::new(0xd6, 0xac, 0xff),
                    Rgb::new(0xff, 0x92, 0xd5),
                    Rgb::new(0xa4, 0xff, 0xff),
                    Rgb::new(0xff, 0xff, 0xff),
                ],
                foreground: Rgb::new(0xf8, 0xf8, 0xf2),
                background: Rgb::new(0x28, 0x2a, 0x36),
                cursor: Rgb::new(0xf8, 0xf8, 0xf2),
                selection: Rgb::new(0x44, 0x47, 0x5a),
            },
        },
        Theme {
            name: "solarized-dark",
            palette: Palette {
                ansi: [
                    Rgb::new(0x07, 0x36, 0x42),
                    Rgb::new(0xdc, 0x32, 0x2f),
                    Rgb::new(0x85, 0x99, 0x00),
                    Rgb::new(0xb5, 0x89, 0x00),
                    Rgb::new(0x26, 0x8b, 0xd2),
                    Rgb::new(0xd3, 0x36, 0x82),
                    Rgb::new(0x2a, 0xa1, 0x98),
                    Rgb::new(0xee, 0xe8, 0xd5),
                    Rgb::new(0x00, 0x2b, 0x36),
                    Rgb::new(0xcb, 0x4b, 0x16),
                    Rgb::new(0x58, 0x6e, 0x75),
                    Rgb::new(0x65, 0x7b, 0x83),
                    Rgb::new(0x83, 0x94, 0x96),
                    Rgb::new(0x6c, 0x71, 0xc4),
                    Rgb::new(0x93, 0xa1, 0xa1),
                    Rgb::new(0xfd, 0xf6, 0xe3),
                ],
                foreground: Rgb::new(0x83, 0x94, 0x96),
                background: Rgb::new(0x00, 0x2b, 0x36),
                cursor: Rgb::new(0x83, 0x94, 0x96),
                selection: Rgb::new(0x07, 0x36, 0x42),
            },
        },
        Theme {
            name: "gruvbox-dark",
            palette: Palette {
                ansi: [
                    Rgb::new(0x28, 0x28, 0x28),
                    Rgb::new(0xcc, 0x24, 0x1d),
                    Rgb::new(0x98, 0x97, 0x1a),
                    Rgb::new(0xd7, 0x99, 0x21),
                    Rgb::new(0x45, 0x85, 0x88),
                    Rgb::new(0xb1, 0x62, 0x86),
                    Rgb::new(0x68, 0x9d, 0x6a),
                    Rgb::new(0xa8, 0x99, 0x84),
                    Rgb::new(0x92, 0x83, 0x74),
                    Rgb::new(0xfb, 0x49, 0x34),
                    Rgb::new(0xb8, 0xbb, 0x26),
                    Rgb::new(0xfa, 0xbd, 0x2f),
                    Rgb::new(0x83, 0xa5, 0x98),
                    Rgb::new(0xd3, 0x86, 0x9c),
                    Rgb::new(0x8e, 0xc0, 0x7c),
                    Rgb::new(0xeb, 0xdb, 0xb2),
                ],
                foreground: Rgb::new(0xeb, 0xdb, 0xb2),
                background: Rgb::new(0x28, 0x28, 0x28),
                cursor: Rgb::new(0xeb, 0xdb, 0xb2),
                selection: Rgb::new(0x50, 0x49, 0x45),
            },
        },
    ]
}

/// Look a theme up by name (case-insensitive, `-`/`_` interchangeable).
#[must_use]
pub fn by_name(name: &str) -> Option<Palette> {
    let wanted = name.trim().to_ascii_lowercase().replace('_', "-");
    builtin()
        .into_iter()
        .find(|theme| theme.name == wanted)
        .map(|theme| theme.palette)
}

/// Names of the built-in themes.
#[must_use]
pub fn names() -> Vec<&'static str> {
    builtin().into_iter().map(|theme| theme.name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        let c = parse_hex("#282c34").unwrap();
        assert_eq!(c, Rgb::new(0x28, 0x2c, 0x34));
        assert_eq!(format_hex(c), "#282c34");
    }

    #[test]
    fn hex_accepts_without_hash_and_with_spaces() {
        assert_eq!(
            parse_hex("  ff00aa \n").unwrap(),
            Rgb::new(0xff, 0x00, 0xaa)
        );
    }

    #[test]
    fn bad_hex_is_a_useful_error() {
        let err = parse_hex("#zzz").unwrap_err();
        assert!(err.contains("#zzz"), "error should name the value: {err}");
    }

    #[test]
    fn themes_are_found_case_insensitively() {
        assert!(by_name("One_Dark").is_some());
        assert!(by_name("dracula").is_some());
        assert!(by_name("no-such-theme").is_none());
    }

    #[test]
    fn names_lists_all_builtins() {
        let names = names();
        assert!(names.contains(&"one-dark"));
        assert!(names.len() >= 3);
    }

    #[test]
    fn overrides_apply_only_what_they_set() {
        let mut palette = Palette::one_dark();
        let overrides = Overrides {
            background: Some(Rgb::new(1, 2, 3)),
            ..Overrides::default()
        };
        overrides.apply(&mut palette);
        assert_eq!(palette.background, Rgb::new(1, 2, 3));
        assert_eq!(palette.foreground, Palette::one_dark().foreground);
    }
}

#[cfg(test)]
mod import_tests {
    use super::*;

    #[test]
    fn kitty_conf_parses_primary_cursor_selection_and_ansi() {
        let text = "background #1a1b26\nforeground #c0caf5\ncursor #c0caf5\nselection_background #33467c\n";
        let mut text = text.to_string();
        for i in 0..16 {
            text.push_str(&format!("color{i} #{i:02x}0000\n"));
        }
        let o = parse_kitty(&text).unwrap();
        assert_eq!(o.background, Some(Rgb::new(0x1a, 0x1b, 0x26)));
        assert_eq!(o.foreground, Some(Rgb::new(0xc0, 0xca, 0xf5)));
        assert_eq!(o.selection, Some(Rgb::new(0x33, 0x46, 0x7c)));
        assert_eq!(o.ansi.unwrap()[5], Rgb::new(5, 0, 0));
    }

    #[test]
    fn alacritty_toml_parses_primary_cursor_and_tables() {
        let text = r##"
        [colors.primary]
        background = "#282a36" # comment
        foreground = "#f8f8f2"

        [colors.cursor]
        cursor = "#f8f8f2"

        [colors.selection]
        background = "#44475a"

        [colors.normal]
        black = "#000000"
        red = "#ff0000"
        green = "#00ff00"
        yellow = "#ffff00"
        blue = "#0000ff"
        magenta = "#ff00ff"
        cyan = "#00ffff"
        white = "#ffffff"

        [colors.bright]
        black = "#111111"
        red = "#ff1111"
        green = "#11ff11"
        yellow = "#ffff11"
        blue = "#1111ff"
        magenta = "#ff11ff"
        cyan = "#11ffff"
        white = "#ffffff"
        "##;
        let o = parse_alacritty(text).unwrap();
        assert_eq!(o.background, Some(Rgb::new(0x28, 0x2a, 0x36)));
        assert_eq!(o.selection, Some(Rgb::new(0x44, 0x47, 0x5a)));
        assert_eq!(o.ansi.unwrap()[9], Rgb::new(0xff, 0x11, 0x11));
    }

    #[test]
    fn empty_input_is_an_error() {
        assert!(parse_kitty("# just a comment\n").is_err());
        assert!(parse_alacritty("[colors.primary]\n").is_err());
    }
}
