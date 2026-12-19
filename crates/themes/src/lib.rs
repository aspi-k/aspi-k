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

/// Parse a base16 scheme file (`base00:` .. `base0F:` YAML-ish lines).
///
/// Mapping: base00 background, base05 foreground, base03 bright black, base07
/// bright white; ANSI 1-6 use base08/base0B/base0A/base0D/base0E/base0C (repeated
/// for the bright half), ANSI 0 = base00 and ANSI 8 = base03.
///
/// # Errors
///
/// Returns a message naming a bad colour or a missing required base key.
pub fn parse_base16(text: &str) -> Result<Overrides, String> {
    let mut slots: [Option<Rgb>; 16] = [None; 16];
    let mut saw_base = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_start_matches('-').to_ascii_lowercase();
        let Some(hex_index) = key.strip_prefix("base") else {
            continue;
        };
        if hex_index.len() != 2 {
            continue;
        }
        let Ok(index) = usize::from_str_radix(hex_index, 16) else {
            continue;
        };
        if index >= 16 {
            continue;
        }
        saw_base = true;
        let raw_value = value.trim();
        let value = if let Some(rest) = raw_value.strip_prefix('"') {
            rest.split('"').next().unwrap_or("")
        } else if let Some(rest) = raw_value.strip_prefix('\'') {
            rest.split('\'').next().unwrap_or("")
        } else {
            raw_value.split_whitespace().next().unwrap_or("")
        };
        slots[index] = Some(parse_hex(value).map_err(|e| format!("base{index:02X}: {e}"))?);
    }
    if !saw_base {
        return Err("no colours found".to_string());
    }
    let need = |i: usize| -> Result<Rgb, String> {
        slots[i].ok_or_else(|| format!("base16 scheme is missing base{i:02X}"))
    };
    let background = need(0)?;
    let bright_black = need(3)?;
    let foreground = need(5)?;
    let bright_white = need(7)?;
    let red = need(8)?;
    let yellow = need(0x0A)?;
    let green = need(0x0B)?;
    let cyan = need(0x0C)?;
    let blue = need(0x0D)?;
    let magenta = need(0x0E)?;
    let selection = slots[2].unwrap_or(bright_black);
    let ansi = [
        background,
        red,
        green,
        yellow,
        blue,
        magenta,
        cyan,
        foreground,
        bright_black,
        red,
        green,
        yellow,
        blue,
        magenta,
        cyan,
        bright_white,
    ];
    Ok(Overrides {
        foreground: Some(foreground),
        background: Some(background),
        cursor: Some(foreground),
        selection: Some(selection),
        ansi: Some(ansi),
    })
}

fn plist_component(dict: &str, name: &str) -> Option<u8> {
    let needle = format!("<key>{name}</key>");
    let start = dict.find(&needle)? + needle.len();
    let rest = &dict[start..];
    for tag in ["real", "integer", "string"] {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        if let Some(pos) = rest.find(&open) {
            let after = &rest[pos + open.len()..];
            let end = after.find(&close)?;
            let value: f64 = after[..end].trim().parse().ok()?;
            return Some((value.clamp(0.0, 1.0) * 255.0).round() as u8);
        }
    }
    None
}

fn plist_rgb(dict: &str) -> Option<Rgb> {
    Some(Rgb::new(
        plist_component(dict, "Red Component")?,
        plist_component(dict, "Green Component")?,
        plist_component(dict, "Blue Component")?,
    ))
}

/// Parse an iTerm2 `.colorschemes` XML plist.
///
/// # Errors
///
/// Returns a message when a recognised colour entry is malformed, or when no
/// colours are found.
pub fn parse_iterm2(text: &str) -> Result<Overrides, String> {
    let mut o = Overrides::default();
    let mut ansi: [Option<Rgb>; 16] = [None; 16];
    let mut found = false;
    let mut rest = text;
    while let Some(pos) = rest.find("<key>") {
        let after = &rest[pos + 5..];
        let Some(end) = after.find("</key>") else {
            break;
        };
        let key = after[..end].trim();
        let tail = &after[end + 6..];
        let Some(dict_start) = tail.find("<dict>") else {
            rest = tail;
            continue;
        };
        let after_dict = &tail[dict_start + 6..];
        let Some(dict_end) = after_dict.find("</dict>") else {
            break;
        };
        let dict = &after_dict[..dict_end];
        let parse_target = |label: &str| -> Result<Rgb, String> {
            plist_rgb(dict).ok_or_else(|| format!("iTerm2 {label} is missing RGB components"))
        };
        match key {
            "Foreground Color" => {
                o.foreground = Some(parse_target(key)?);
                found = true;
            }
            "Background Color" => {
                o.background = Some(parse_target(key)?);
                found = true;
            }
            "Cursor Color" => {
                o.cursor = Some(parse_target(key)?);
                found = true;
            }
            "Selection Color" | "Selection Background Color" => {
                o.selection = Some(parse_target(key)?);
                found = true;
            }
            _ => {
                if let Some(index) = key
                    .strip_prefix("Ansi ")
                    .and_then(|s| s.strip_suffix(" Color"))
                    .and_then(|s| s.parse::<usize>().ok())
                    && index < 16
                {
                    ansi[index] = Some(parse_target(key)?);
                    found = true;
                }
            }
        }
        rest = &after_dict[dict_end + 7..];
    }
    if !found {
        return Err("no colours found".to_string());
    }
    if let Some(complete) = complete_ansi(&ansi) {
        o.ansi = Some(complete);
    }
    Ok(o)
}

fn wt_color(scheme: &serde_json::Value, keys: &[&str], label: &str) -> Result<Option<Rgb>, String> {
    for key in keys {
        match scheme.get(*key) {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::String(value)) => {
                return parse_hex(value)
                    .map(Some)
                    .map_err(|e| format!("{label}: {e}"));
            }
            Some(other) => {
                return Err(format!("{label}: expected a hex string, got {other}"));
            }
        }
    }
    Ok(None)
}

/// Parse a Windows Terminal `scheme` object or a full `settings.json` with
/// `"schemes": [ ... ]` (the first scheme with colours is used).
///
/// # Errors
///
/// Returns a message for invalid JSON, bad colour strings, or no colours found.
pub fn parse_windows_terminal(text: &str) -> Result<Overrides, String> {
    let root: serde_json::Value =
        serde_json::from_str(text).map_err(|err| format!("invalid JSON: {err}"))?;
    let has_colors = |scheme: &serde_json::Value| {
        scheme.is_object()
            && (scheme.get("background").is_some()
                || scheme.get("foreground").is_some()
                || scheme.get("black").is_some()
                || scheme.get("cursorColor").is_some())
    };
    let scheme = if let Some(schemes) = root.get("schemes").and_then(|v| v.as_array()) {
        schemes
            .iter()
            .find(|scheme| has_colors(scheme))
            .ok_or_else(|| "no colour scheme found in schemes".to_string())?
    } else if let Some(schemes) = root.as_array() {
        schemes
            .iter()
            .find(|scheme| has_colors(scheme))
            .ok_or_else(|| "no colour scheme found in array".to_string())?
    } else if has_colors(&root) {
        &root
    } else {
        return Err("no colours found".to_string());
    };

    let mut o = Overrides {
        foreground: wt_color(scheme, &["foreground"], "foreground")?,
        background: wt_color(scheme, &["background"], "background")?,
        cursor: wt_color(scheme, &["cursorColor", "cursor"], "cursorColor")?,
        selection: wt_color(
            scheme,
            &["selectionBackground", "selection"],
            "selectionBackground",
        )?,
        ansi: None,
    };
    const NAMES: [&str; 16] = [
        "black",
        "red",
        "green",
        "yellow",
        "blue",
        "purple",
        "cyan",
        "white",
        "brightBlack",
        "brightRed",
        "brightGreen",
        "brightYellow",
        "brightBlue",
        "brightPurple",
        "brightCyan",
        "brightWhite",
    ];
    let mut ansi: [Option<Rgb>; 16] = [None; 16];
    for (index, name) in NAMES.iter().enumerate() {
        let mut value = wt_color(scheme, &[*name], name)?;
        if value.is_none() && *name == "purple" {
            value = wt_color(scheme, &["magenta"], "magenta")?;
        }
        if value.is_none() && *name == "brightPurple" {
            value = wt_color(scheme, &["brightMagenta"], "brightMagenta")?;
        }
        ansi[index] = value;
    }
    if let Some(complete) = complete_ansi(&ansi) {
        o.ansi = Some(complete);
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

/// Import a theme file: alacritty TOML, kitty `.conf`, iTerm2 `.colorschemes`,
/// Windows Terminal JSON, or base16.
///
/// # Errors
///
/// Returns a message when the file cannot be read or has no colours.
pub fn import(path: &std::path::Path) -> Result<Overrides, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("could not read {}: {err}", path.display()))?;
    let trimmed = text.trim_start();
    if text.contains("[colors.") {
        parse_alacritty(&text)
    } else if trimmed.starts_with('{') || trimmed.starts_with('[') {
        parse_windows_terminal(&text)
    } else if text.contains("<plist")
        || text.contains("Ansi 0 Color")
        || text.contains("Color Space")
    {
        parse_iterm2(&text)
    } else if text.lines().any(|line| {
        let key = line.trim().split(':').next().unwrap_or("").trim();
        let key = key.to_ascii_lowercase();
        key.len() == 6 && key.starts_with("base") && key[4..].chars().all(|c| c.is_ascii_hexdigit())
    }) {
        parse_base16(&text)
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
            name: "one-light",
            palette: Palette {
                ansi: [
                    Rgb::new(0x38, 0x3a, 0x42),
                    Rgb::new(0xe4, 0x56, 0x49),
                    Rgb::new(0x50, 0xa1, 0x4f),
                    Rgb::new(0xc1, 0x84, 0x01),
                    Rgb::new(0x40, 0x78, 0xf2),
                    Rgb::new(0xa6, 0x26, 0xa4),
                    Rgb::new(0x01, 0x84, 0xbc),
                    Rgb::new(0xa0, 0xa1, 0xa7),
                    Rgb::new(0x69, 0x6c, 0x77),
                    Rgb::new(0xe4, 0x56, 0x49),
                    Rgb::new(0x50, 0xa1, 0x4f),
                    Rgb::new(0xc1, 0x84, 0x01),
                    Rgb::new(0x40, 0x78, 0xf2),
                    Rgb::new(0xa6, 0x26, 0xa4),
                    Rgb::new(0x01, 0x84, 0xbc),
                    Rgb::new(0xff, 0xff, 0xff),
                ],
                foreground: Rgb::new(0x38, 0x3a, 0x42),
                background: Rgb::new(0xfa, 0xfa, 0xfa),
                cursor: Rgb::new(0x52, 0x66, 0xff),
                selection: Rgb::new(0xe5, 0xe5, 0xe6),
            },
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
        assert!(names.contains(&"one-light"));
        assert!(by_name("one-light").is_some());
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
    fn iterm2_colorscheme_parses_colors_and_ansi() {
        let text = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>Foreground Color</key>
    <dict>
        <key>Red Component</key><real>1</real>
        <key>Green Component</key><real>0.5</real>
        <key>Blue Component</key><real>0</real>
    </dict>
    <key>Background Color</key>
    <dict>
        <key>Red Component</key><real>0.1</real>
        <key>Green Component</key><real>0.2</real>
        <key>Blue Component</key><real>0.3</real>
    </dict>
    <key>Selection Color</key>
    <dict>
        <key>Red Component</key><real>0.4</real>
        <key>Green Component</key><real>0.5</real>
        <key>Blue Component</key><real>0.6</real>
    </dict>
    <key>Ansi 1 Color</key>
    <dict>
        <key>Red Component</key><real>1</real>
        <key>Green Component</key><real>0</real>
        <key>Blue Component</key><real>0</real>
    </dict>
</dict>
</plist>"#;
        let o = parse_iterm2(text).unwrap();
        assert_eq!(o.foreground, Some(Rgb::new(255, 128, 0)));
        assert_eq!(o.background, Some(Rgb::new(26, 51, 77)));
        assert_eq!(o.selection, Some(Rgb::new(102, 128, 153)));
        // Only one ANSI slot was present, so the 16-colour set is not complete.
        assert!(o.ansi.is_none());
    }

    #[test]
    fn windows_terminal_scheme_parses_json_and_ansi() {
        let text = r##"{
            "schemes": [
                {
                    "name": "Test",
                    "background": "#101010",
                    "foreground": "#f0f0f0",
                    "cursorColor": "#ff0000",
                    "selectionBackground": "#202020",
                    "black": "#000000", "red": "#ff0000", "green": "#00ff00",
                    "yellow": "#ffff00", "blue": "#0000ff", "purple": "#ff00ff",
                    "cyan": "#00ffff", "white": "#ffffff",
                    "brightBlack": "#111111", "brightRed": "#ff1111",
                    "brightGreen": "#11ff11", "brightYellow": "#ffff11",
                    "brightBlue": "#1111ff", "brightPurple": "#ff11ff",
                    "brightCyan": "#11ffff", "brightWhite": "#ffffff"
                }
            ]
        }"##;
        let o = parse_windows_terminal(text).unwrap();
        assert_eq!(o.background, Some(Rgb::new(0x10, 0x10, 0x10)));
        assert_eq!(o.cursor, Some(Rgb::new(0xff, 0, 0)));
        assert_eq!(o.selection, Some(Rgb::new(0x20, 0x20, 0x20)));
        let ansi = o.ansi.expect("complete ANSI palette");
        assert_eq!(ansi[1], Rgb::new(0xff, 0, 0));
        assert_eq!(ansi[9], Rgb::new(0xff, 0x11, 0x11));
    }

    #[test]
    fn base16_scheme_maps_base_keys_to_palette() {
        let text = "\
scheme: \"Test\"
base00: \"#101010\"
base01: \"#202020\"
base02: \"#303030\"
base03: \"#404040\"
base04: \"#505050\"
base05: \"#f0f0f0\"
base06: \"#e0e0e0\"
base07: \"#ffffff\"
base08: \"#ff0000\"
base09: \"#ff8000\"
base0A: \"#ffff00\"
base0B: \"#00ff00\"
base0C: \"#00ffff\"
base0D: \"#0000ff\"
base0E: \"#ff00ff\"
base0F: \"#800000\"
";
        let o = parse_base16(text).unwrap();
        assert_eq!(o.background, Some(Rgb::new(0x10, 0x10, 0x10)));
        assert_eq!(o.foreground, Some(Rgb::new(0xf0, 0xf0, 0xf0)));
        let ansi = o.ansi.expect("complete ANSI palette");
        assert_eq!(ansi[0], Rgb::new(0x10, 0x10, 0x10));
        assert_eq!(ansi[1], Rgb::new(0xff, 0, 0));
        assert_eq!(ansi[2], Rgb::new(0, 0xff, 0));
        assert_eq!(ansi[3], Rgb::new(0xff, 0xff, 0));
        assert_eq!(ansi[4], Rgb::new(0, 0, 0xff));
        assert_eq!(ansi[5], Rgb::new(0xff, 0, 0xff));
        assert_eq!(ansi[6], Rgb::new(0, 0xff, 0xff));
        assert_eq!(ansi[8], Rgb::new(0x40, 0x40, 0x40));
        assert_eq!(ansi[15], Rgb::new(0xff, 0xff, 0xff));
        assert!(parse_base16("base00: \"#101010\"").is_err());
    }

    #[test]
    fn empty_input_is_an_error() {
        assert!(parse_kitty("# just a comment\n").is_err());
        assert!(parse_alacritty("[colors.primary]\n").is_err());
    }
}
