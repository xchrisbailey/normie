//! Grouped VS Code `Theme` loader, JSONC parser, `Color Mode` resolution, and semantic tokens.

use crate::config::ColorMode;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Default `Theme` group identifier.
pub const DEFAULT_THEME: &str = "normie";
/// Default light `Theme` file identifier.
pub const DEFAULT_LIGHT: &str = "normie-light";
/// Default dark `Theme` file identifier.
pub const DEFAULT_DARK: &str = "normie-dark";

/// Whether a `Theme` variant is light or dark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeType {
    Light,
    Dark,
}

/// Origin of a loaded `Theme` or variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeSource {
    Bundled,
    User,
}

/// Parsed single VS Code color theme JSONC file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeFile {
    pub name: Option<String>,
    pub theme_type: Option<ThemeType>,
    pub include: Option<String>,
    pub colors: BTreeMap<String, String>,
}

/// A `Theme` variant ready to apply: its colors merged over any included base themes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTheme {
    pub id: String,
    pub name: String,
    pub theme_type: ThemeType,
    pub colors: BTreeMap<String, String>,
}

/// A single light or dark file inside a grouped `Theme`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeVariant {
    pub id: String,
    pub theme_type: ThemeType,
    pub source: ThemeSource,
    pub colors: BTreeMap<String, String>,
}

/// One resolved theme file reduced to what grouping and previews need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeFileSummary {
    pub id: String,
    pub name: String,
    pub theme_type: ThemeType,
    pub source: ThemeSource,
    pub colors: BTreeMap<String, String>,
}

/// User-facing grouped `Theme` (paired light/dark or single-look).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeSummary {
    pub id: String,
    pub name: String,
    pub source: ThemeSource,
    pub light: Option<ThemeVariant>,
    pub dark: Option<ThemeVariant>,
}

/// Catalog of loaded `Theme`s plus any broken user/bundled theme files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThemeList {
    pub themes: Vec<ThemeSummary>,
    pub problems: Vec<String>,
}

/// Static bundled `Theme` pairing definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundledThemeGroup {
    pub id: &'static str,
    pub name: &'static str,
    pub light: &'static str,
    pub dark: &'static str,
}

/// The 8 bundled light/dark `Theme` pairs.
pub const BUNDLED_THEME_GROUPS: &[BundledThemeGroup] = &[
    BundledThemeGroup {
        id: "normie",
        name: "Normie",
        light: "normie-light",
        dark: "normie-dark",
    },
    BundledThemeGroup {
        id: "catppuccin",
        name: "Catppuccin",
        light: "catppuccin-latte",
        dark: "catppuccin-mocha",
    },
    BundledThemeGroup {
        id: "github",
        name: "GitHub",
        light: "github-light-default",
        dark: "github-dark-default",
    },
    BundledThemeGroup {
        id: "gruvbox",
        name: "Gruvbox",
        light: "gruvbox-light-medium",
        dark: "gruvbox-dark-medium",
    },
    BundledThemeGroup {
        id: "kanagawa",
        name: "Kanagawa",
        light: "kanagawa-lotus",
        dark: "kanagawa-wave",
    },
    BundledThemeGroup {
        id: "rose-pine",
        name: "Rosé Pine",
        light: "rose-pine-dawn",
        dark: "rose-pine",
    },
    BundledThemeGroup {
        id: "solarized",
        name: "Solarized",
        light: "solarized-light",
        dark: "solarized-dark",
    },
    BundledThemeGroup {
        id: "tokyo-night",
        name: "Tokyo Night",
        light: "tokyo-night-light",
        dark: "tokyo-night",
    },
];

/// Bundled VS Code theme JSON files (`assets/themes/*.json`).
pub const BUNDLED_THEME_FILES: &[(&str, &str)] = &[
    (
        "catppuccin-frappe",
        include_str!("../../../assets/themes/catppuccin-frappe.json"),
    ),
    (
        "catppuccin-latte",
        include_str!("../../../assets/themes/catppuccin-latte.json"),
    ),
    (
        "catppuccin-macchiato",
        include_str!("../../../assets/themes/catppuccin-macchiato.json"),
    ),
    (
        "catppuccin-mocha",
        include_str!("../../../assets/themes/catppuccin-mocha.json"),
    ),
    (
        "dracula",
        include_str!("../../../assets/themes/dracula.json"),
    ),
    (
        "github-dark-default",
        include_str!("../../../assets/themes/github-dark-default.json"),
    ),
    (
        "github-light-default",
        include_str!("../../../assets/themes/github-light-default.json"),
    ),
    (
        "gruvbox-dark-medium",
        include_str!("../../../assets/themes/gruvbox-dark-medium.json"),
    ),
    (
        "gruvbox-light-medium",
        include_str!("../../../assets/themes/gruvbox-light-medium.json"),
    ),
    (
        "kanagawa-lotus",
        include_str!("../../../assets/themes/kanagawa-lotus.json"),
    ),
    (
        "kanagawa-wave",
        include_str!("../../../assets/themes/kanagawa-wave.json"),
    ),
    ("nord", include_str!("../../../assets/themes/nord.json")),
    (
        "normie-dark",
        include_str!("../../../assets/themes/normie-dark.json"),
    ),
    (
        "normie-light",
        include_str!("../../../assets/themes/normie-light.json"),
    ),
    (
        "rose-pine-dawn",
        include_str!("../../../assets/themes/rose-pine-dawn.json"),
    ),
    (
        "rose-pine",
        include_str!("../../../assets/themes/rose-pine.json"),
    ),
    (
        "solarized-dark",
        include_str!("../../../assets/themes/solarized-dark.json"),
    ),
    (
        "solarized-light",
        include_str!("../../../assets/themes/solarized-light.json"),
    ),
    (
        "tokyo-night-light",
        include_str!("../../../assets/themes/tokyo-night-light.json"),
    ),
    (
        "tokyo-night",
        include_str!("../../../assets/themes/tokyo-night.json"),
    ),
];

/// Errors returned while loading or parsing VS Code theme files.
#[derive(Debug, Error)]
pub enum ThemeError {
    #[error("isn't valid JSON: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("{0}")]
    InvalidTheme(String),
    #[error("there's no theme {0}")]
    NotFound(String),
    #[error("includes {0}, which isn't there")]
    MissingInclude(String),
    #[error("includes too many themes (8 at most)")]
    IncludeDepthExceeded,
    #[error("includes itself ({0})")]
    IncludeCycle(String),
    #[error("could not read theme file: {0}")]
    Io(#[from] std::io::Error),
}

/// Strips `//` and `/* ... */` comments and trailing commas outside JSON strings.
pub fn strip_jsonc(input: &str) -> String {
    let no_comments = strip_comments(input);
    strip_trailing_commas(&no_comments)
}

fn strip_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&input[start..i.min(bytes.len())]);
            continue;
        }
        if ch == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = if i + 1 < bytes.len() {
                    i + 2
                } else {
                    bytes.len()
                };
                continue;
            }
        }
        let c = input[i..].chars().next().expect("valid utf-8 boundary");
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn strip_trailing_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&input[start..i.min(bytes.len())]);
            continue;
        }
        if ch == b',' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == b'}' || bytes[j] == b']') {
                i += 1;
                continue;
            }
        }
        let c = input[i..].chars().next().expect("valid utf-8 boundary");
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Maps VS Code `type` / `uiTheme` strings onto [`ThemeType`].
pub fn theme_type_of(value: Option<&str>) -> Option<ThemeType> {
    match value? {
        "light" | "hc-light" | "vs" => Some(ThemeType::Light),
        "dark" | "hc-dark" | "hc-black" | "vs-dark" => Some(ThemeType::Dark),
        _ => None,
    }
}

/// Returns `true` if `s` is a valid VS Code `#hex` color (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`).
pub fn is_hex_color(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('#') else {
        return false;
    };
    matches!(rest.len(), 3 | 4 | 6 | 8) && rest.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parses a `#hex` color into `(r, g, b, alpha_0_to_1)`.
pub fn parse_hex_rgba(hex: &str) -> Option<(u8, u8, u8, f32)> {
    let h = hex.strip_prefix('#')?;
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let hex_byte = |pair: &str| u8::from_str_radix(pair, 16).ok();
    match h.len() {
        3 => {
            let b = h.as_bytes();
            let r = u8::from_str_radix(&format!("{}{}", b[0] as char, b[0] as char), 16).ok()?;
            let g = u8::from_str_radix(&format!("{}{}", b[1] as char, b[1] as char), 16).ok()?;
            let bl = u8::from_str_radix(&format!("{}{}", b[2] as char, b[2] as char), 16).ok()?;
            Some((r, g, bl, 1.0))
        }
        4 => {
            let b = h.as_bytes();
            let r = u8::from_str_radix(&format!("{}{}", b[0] as char, b[0] as char), 16).ok()?;
            let g = u8::from_str_radix(&format!("{}{}", b[1] as char, b[1] as char), 16).ok()?;
            let bl = u8::from_str_radix(&format!("{}{}", b[2] as char, b[2] as char), 16).ok()?;
            let a = u8::from_str_radix(&format!("{}{}", b[3] as char, b[3] as char), 16).ok()?;
            Some((r, g, bl, f32::from(a) / 255.0))
        }
        6 => Some((
            hex_byte(&h[0..2])?,
            hex_byte(&h[2..4])?,
            hex_byte(&h[4..6])?,
            1.0,
        )),
        8 => Some((
            hex_byte(&h[0..2])?,
            hex_byte(&h[2..4])?,
            hex_byte(&h[4..6])?,
            f32::from(hex_byte(&h[6..8])?) / 255.0,
        )),
        _ => None,
    }
}

fn srgb_to_linear(x: u8) -> f64 {
    let s = f64::from(x) / 255.0;
    if s <= 0.03928 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// Relative luminance of a `#hex` color, ignoring alpha.
pub fn luminance(hex: &str) -> f64 {
    let Some((r, g, b, _)) = parse_hex_rgba(hex) else {
        return 0.0;
    };
    0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b)
}

/// 8-bit sRGB + alpha color value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba8 {
    /// Constructs an opaque color from RGB channels.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Constructs a color from RGBA channels.
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Parses a `#hex` string (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`).
    pub fn from_hex(hex: &str) -> Option<Self> {
        let (r, g, b, alpha) = parse_hex_rgba(hex)?;
        Some(Self {
            r,
            g,
            b,
            a: (alpha * 255.0).round().clamp(0.0, 255.0) as u8,
        })
    }

    /// Formats as `#rrggbb` (ignoring alpha).
    pub fn to_hex_rgb(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// WCAG contrast ratio of two opaque `#hex` colors.
pub fn contrast(a: &str, b: &str) -> f64 {
    let la = luminance(a);
    let lb = luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn flatten_hex(a: &str, under: &str) -> String {
    let (r, g, b, al) = parse_hex_rgba(a).unwrap_or((0, 0, 0, 1.0));
    let (r2, g2, b2, _) = parse_hex_rgba(under).unwrap_or((0, 0, 0, 1.0));
    let ch = |c1: u8, c2: u8| -> u8 {
        (f32::from(c1) * al + f32::from(c2) * (1.0 - al))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    format!("#{:02x}{:02x}{:02x}", ch(r, r2), ch(g, g2), ch(b, b2))
}

/// Linearly interpolates `t` of the way from `a` to `b` (both `#hex`, opaque).
pub fn mix(a: &str, b: &str, t: f64) -> String {
    let (r, g, bl, _) = parse_hex_rgba(a).unwrap_or((0, 0, 0, 1.0));
    let (r2, g2, b2, _) = parse_hex_rgba(b).unwrap_or((0, 0, 0, 1.0));
    let ch = |c1: u8, c2: u8| -> u8 {
        (f64::from(c1) + (f64::from(c2) - f64::from(c1)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    format!("#{:02x}{:02x}{:02x}", ch(r, r2), ch(g, g2), ch(bl, b2))
}

fn readable(c: &str, bg: &str, toward: &str, min_contrast: f64) -> String {
    let base = flatten_hex(c, bg);
    let mut out = base.clone();
    let mut step = 1;
    while contrast(&out, bg) < min_contrast && step <= 10 {
        out = mix(&base, toward, f64::from(step) * 0.1);
        step += 1;
    }
    out
}

fn first_opaque<F>(colors: &[Option<&str>], ground: &str, ok: F) -> Option<String>
where
    F: Fn(&str) -> bool,
{
    for c in colors.iter().flatten() {
        let flat = flatten_hex(c, ground);
        if ok(&flat) {
            return Some(flat);
        }
    }
    None
}

const ANSI_SUFFIXES: [&str; 16] = [
    "Black",
    "Red",
    "Green",
    "Yellow",
    "Blue",
    "Magenta",
    "Cyan",
    "White",
    "BrightBlack",
    "BrightRed",
    "BrightGreen",
    "BrightYellow",
    "BrightBlue",
    "BrightMagenta",
    "BrightCyan",
    "BrightWhite",
];

const DEFAULT_ANSI_DARK: [&str; 16] = [
    "#000000", "#cd3131", "#0dbc79", "#e5e510", "#2472c8", "#bc3fbc", "#11a8cd", "#e5e5e5",
    "#666666", "#f14c4c", "#23d18b", "#f5f543", "#3b8eea", "#d670d6", "#29b8db", "#e5e5e5",
];

const DEFAULT_ANSI_LIGHT: [&str; 16] = [
    "#000000", "#cd3131", "#00bc00", "#949800", "#0451a5", "#bc05bc", "#0598bc", "#555555",
    "#666666", "#cd3131", "#14ce14", "#b5ba00", "#0451a5", "#bc05bc", "#0598bc", "#a5a5a5",
];

/// Semantic color tokens resolved from a VS Code color theme (matching `theme-tokens.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeTokens {
    pub ground: Rgba8,
    pub paper: Rgba8,
    pub well: Rgba8,
    pub sel: Rgba8,
    pub line: Rgba8,
    pub line2: Rgba8,
    pub fg: Rgba8,
    pub fg2: Rgba8,
    pub fg3: Rgba8,
    pub accent: Rgba8,
    pub accent_fg: Rgba8,
    pub shadow: Rgba8,
    pub scrim: Rgba8,
    pub ansi: [Rgba8; 16],
}

impl ThemeTokens {
    /// Resolves semantic tokens from a [`ResolvedTheme`].
    pub fn from_resolved(theme: &ResolvedTheme) -> Self {
        Self::from_colors(&theme.colors, theme.theme_type)
    }

    /// Resolves semantic tokens from raw VS Code `colors` and [`ThemeType`].
    pub fn from_colors(colors: &BTreeMap<String, String>, theme_type: ThemeType) -> Self {
        let set = |key: &str| -> Option<&str> {
            let c = colors.get(key)?.as_str();
            let (_, _, _, alpha) = parse_hex_rgba(c)?;
            (alpha > 0.0).then_some(c)
        };
        let first = |keys: &[&str]| -> Option<&str> { keys.iter().find_map(|k| set(k)) };

        let default_bg = match theme_type {
            ThemeType::Dark => "#1e1e1e",
            ThemeType::Light => "#ffffff",
        };
        let default_fg = match theme_type {
            ThemeType::Dark => "#cccccc",
            ThemeType::Light => "#3b3b3b",
        };
        let ground = flatten_hex(
            first(&["editor.background"]).unwrap_or(default_bg),
            default_bg,
        );
        let toward = match theme_type {
            ThemeType::Dark => "#ffffff",
            ThemeType::Light => "#000000",
        };
        let theme_fg = readable(
            first(&["editor.foreground", "foreground"]).unwrap_or(default_fg),
            &ground,
            toward,
            4.5,
        );

        let sel = first_opaque(
            &[
                set("list.inactiveSelectionBackground"),
                set("list.activeSelectionBackground"),
            ],
            &ground,
            |x| contrast(&theme_fg, x) >= 4.5,
        )
        .unwrap_or_else(|| mix(&ground, &theme_fg, 0.12));

        let fg = readable(&theme_fg, &sel, toward, 4.5);
        let surface = |fallback: f64, keys: &[&str]| -> String {
            match first(keys) {
                Some(c) => flatten_hex(c, &ground),
                None => mix(&ground, &fg, fallback),
            }
        };

        let default_ansi = match theme_type {
            ThemeType::Dark => &DEFAULT_ANSI_DARK,
            ThemeType::Light => &DEFAULT_ANSI_LIGHT,
        };
        let mut ansi_hex: Vec<String> = Vec::with_capacity(16);
        for (i, suffix) in ANSI_SUFFIXES.iter().enumerate() {
            let key = format!("terminal.ansi{suffix}");
            ansi_hex.push(set(&key).unwrap_or(default_ansi[i]).to_string());
        }

        let accent = first_opaque(
            &[
                set("focusBorder"),
                set("button.background"),
                set("textLink.foreground"),
                Some(ansi_hex[4].as_str()),
            ],
            &ground,
            |x| contrast(x, &ground) >= 3.0,
        )
        .unwrap_or_else(|| fg.clone());

        let accent_fg = match set("button.foreground") {
            Some(bfg) if contrast(&flatten_hex(bfg, &accent), &accent) >= 4.5 => {
                flatten_hex(bfg, &accent)
            }
            _ => {
                if luminance(&accent) > 0.4 {
                    "#000000".to_string()
                } else {
                    "#ffffff".to_string()
                }
            }
        };

        let paper = surface(0.04, &["editorWidget.background", "sideBar.background"]);
        let well = surface(0.06, &["list.hoverBackground"]);
        let line = surface(
            0.14,
            &[
                "editorGroup.border",
                "panel.border",
                "sideBar.border",
                "editorWidget.border",
            ],
        );
        let line2 = surface(0.24, &["input.border", "dropdown.border"]);
        let fg2 = readable(
            set("descriptionForeground").unwrap_or(&mix(&ground, &fg, 0.7)),
            &ground,
            &fg,
            4.5,
        );
        let fg3 = readable(
            first(&["editorLineNumber.foreground", "disabledForeground"])
                .unwrap_or(&mix(&ground, &fg, 0.5)),
            &ground,
            &fg,
            3.0,
        );
        let shadow_hex = set("widget.shadow").unwrap_or(match theme_type {
            ThemeType::Dark => "#0000005c",
            ThemeType::Light => "#00000029",
        });
        let ground_rgba = Rgba8::from_hex(&ground).unwrap_or(Rgba8::rgb(0, 0, 0));
        let scrim = Rgba8::rgba(ground_rgba.r, ground_rgba.g, ground_rgba.b, 0x8c);

        let mut ansi = [Rgba8::rgb(0, 0, 0); 16];
        for (i, hex) in ansi_hex.iter().enumerate() {
            ansi[i] = Rgba8::from_hex(hex)
                .unwrap_or(Rgba8::from_hex(&fg).unwrap_or(Rgba8::rgb(255, 255, 255)));
        }

        Self {
            ground: ground_rgba,
            paper: Rgba8::from_hex(&paper).unwrap_or(ground_rgba),
            well: Rgba8::from_hex(&well).unwrap_or(ground_rgba),
            sel: Rgba8::from_hex(&sel).unwrap_or(ground_rgba),
            line: Rgba8::from_hex(&line).unwrap_or(ground_rgba),
            line2: Rgba8::from_hex(&line2).unwrap_or(ground_rgba),
            fg: Rgba8::from_hex(&fg).unwrap_or(Rgba8::rgb(255, 255, 255)),
            fg2: Rgba8::from_hex(&fg2).unwrap_or(Rgba8::rgb(200, 200, 200)),
            fg3: Rgba8::from_hex(&fg3).unwrap_or(Rgba8::rgb(150, 150, 150)),
            accent: Rgba8::from_hex(&accent).unwrap_or(Rgba8::rgb(128, 128, 255)),
            accent_fg: Rgba8::from_hex(&accent_fg).unwrap_or(Rgba8::rgb(255, 255, 255)),
            shadow: Rgba8::from_hex(shadow_hex).unwrap_or(Rgba8::rgba(0, 0, 0, 0x5c)),
            scrim,
            ansi,
        }
    }
}

/// Parses a VS Code color theme JSONC file.
pub fn parse_theme_file(text: &str) -> Result<ThemeFile, ThemeError> {
    let stripped = strip_jsonc(text);
    let value: serde_json::Value = serde_json::from_str(&stripped)?;
    let Some(obj) = value.as_object() else {
        return Err(ThemeError::InvalidTheme(
            "should be a VS Code color theme: an object with \"colors\"".to_string(),
        ));
    };

    let mut colors = BTreeMap::new();
    let has_colors = match obj.get("colors") {
        None => false,
        Some(serde_json::Value::Object(map)) => {
            for (k, v) in map {
                if let Some(c) = v.as_str()
                    && is_hex_color(c)
                {
                    colors.insert(k.clone(), c.to_string());
                }
            }
            true
        }
        Some(_) => {
            return Err(ThemeError::InvalidTheme(
                "\"colors\" should be an object of color names to colors".to_string(),
            ));
        }
    };

    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            obj.get("displayName")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string);

    let theme_type = theme_type_of(obj.get("type").and_then(|v| v.as_str()));
    let include = obj
        .get("include")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if !has_colors && include.is_none() {
        return Err(ThemeError::InvalidTheme(
            "has no \"colors\" (only color themes work, not icon or product themes)".to_string(),
        ));
    }

    Ok(ThemeFile {
        name,
        theme_type,
        include,
        colors,
    })
}

const TOKEN_KEYS: &[&str] = &[
    "editor.background",
    "editor.foreground",
    "foreground",
    "list.inactiveSelectionBackground",
    "list.activeSelectionBackground",
    "list.hoverBackground",
    "editorWidget.background",
    "editorWidget.border",
    "sideBar.background",
    "sideBar.border",
    "editorGroup.border",
    "panel.border",
    "input.border",
    "dropdown.border",
    "descriptionForeground",
    "editorLineNumber.foreground",
    "disabledForeground",
    "focusBorder",
    "button.background",
    "button.foreground",
    "textLink.foreground",
    "widget.shadow",
];

/// Keeps only the VS Code color keys that Normie reads for semantic tokens and previews.
pub fn preview_colors(colors: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    colors
        .iter()
        .filter(|(k, _)| TOKEN_KEYS.contains(&k.as_str()) || k.starts_with("terminal.ansi"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn strip_mode_suffix(name: &str) -> String {
    let trimmed = name.trim();
    for suffix in [" light", " dark", " Light", " Dark", " LIGHT", " DARK"] {
        if let Some(prefix) = trimmed.strip_suffix(suffix) {
            return prefix.trim().to_string();
        }
    }
    trimmed.to_string()
}

/// Groups loaded theme files into bundled light/dark pairs, `<base>-light`/`<base>-dark` pairs,
/// and standalone single-look themes, sorted by display name.
pub fn group_themes(files: &[ThemeFileSummary]) -> Vec<ThemeSummary> {
    let by_id: HashMap<&str, &ThemeFileSummary> =
        files.iter().map(|f| (f.id.as_str(), f)).collect();
    let mut used: HashSet<&str> = HashSet::new();
    let mut emitted_ids: HashSet<String> = HashSet::new();
    let mut themes: Vec<ThemeSummary> = Vec::new();

    for g in BUNDLED_THEME_GROUPS {
        let light = by_id.get(g.light).copied();
        let dark = by_id.get(g.dark).copied();
        if light.is_none() && dark.is_none() {
            continue;
        }
        if let Some(l) = light {
            used.insert(l.id.as_str());
        }
        if let Some(d) = dark {
            used.insert(d.id.as_str());
        }
        emitted_ids.insert(g.id.to_string());
        let source = if light.is_some_and(|l| l.source == ThemeSource::User)
            || dark.is_some_and(|d| d.source == ThemeSource::User)
        {
            ThemeSource::User
        } else {
            ThemeSource::Bundled
        };
        themes.push(ThemeSummary {
            id: g.id.to_string(),
            name: g.name.to_string(),
            source,
            light: light.map(to_variant),
            dark: dark.map(to_variant),
        });
    }

    for f in files {
        if used.contains(f.id.as_str()) || f.theme_type != ThemeType::Light {
            continue;
        }
        let Some(base) = f.id.strip_suffix("-light") else {
            continue;
        };
        if base.is_empty() || emitted_ids.contains(base) {
            continue;
        }
        let dark_id = format!("{base}-dark");
        let Some(dark) = by_id.get(dark_id.as_str()).copied() else {
            continue;
        };
        if used.contains(dark.id.as_str()) || dark.theme_type != ThemeType::Dark {
            continue;
        }
        used.insert(f.id.as_str());
        used.insert(dark.id.as_str());
        emitted_ids.insert(base.to_string());
        let name = {
            let a = strip_mode_suffix(&f.name);
            if !a.is_empty() {
                a
            } else {
                let b = strip_mode_suffix(&dark.name);
                if !b.is_empty() { b } else { base.to_string() }
            }
        };
        let source = if f.source == ThemeSource::User || dark.source == ThemeSource::User {
            ThemeSource::User
        } else {
            ThemeSource::Bundled
        };
        themes.push(ThemeSummary {
            id: base.to_string(),
            name,
            source,
            light: Some(to_variant(f)),
            dark: Some(to_variant(dark)),
        });
    }

    for f in files {
        if used.contains(f.id.as_str()) {
            continue;
        }
        let (light, dark) = match f.theme_type {
            ThemeType::Light => (Some(to_variant(f)), None),
            ThemeType::Dark => (None, Some(to_variant(f))),
        };
        themes.push(ThemeSummary {
            id: f.id.clone(),
            name: f.name.clone(),
            source: f.source,
            light,
            dark,
        });
    }

    themes.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    themes
}

fn to_variant(f: &ThemeFileSummary) -> ThemeVariant {
    ThemeVariant {
        id: f.id.clone(),
        theme_type: f.theme_type,
        source: f.source,
        colors: f.colors.clone(),
    }
}

fn is_valid_theme_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
        && !id.contains("..")
}

/// How the user chose a `Theme` and `Color Mode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeChoice {
    pub theme: String,
    pub mode: ColorMode,
}

impl Default for ThemeChoice {
    fn default() -> Self {
        Self {
            theme: DEFAULT_THEME.to_string(),
            mode: ColorMode::System,
        }
    }
}

/// The resolved `Theme` currently on screen, its group id/name, the preserved choice, and any fallback reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTheme {
    pub theme: ResolvedTheme,
    pub theme_id: String,
    pub theme_name: String,
    pub choice: ThemeChoice,
    pub problem: Option<String>,
}

/// Loads bundled and user-defined VS Code `Theme` files.
#[derive(Debug, Clone)]
pub struct ThemeStore {
    bundled_dir: Option<PathBuf>,
    user_dir: PathBuf,
}

impl ThemeStore {
    /// Creates a store backed by the embedded bundled themes and `user_dir` (`themes/*.json`).
    pub fn new(user_dir: impl Into<PathBuf>) -> Self {
        Self {
            bundled_dir: None,
            user_dir: user_dir.into(),
        }
    }

    /// Creates a store loading bundled themes from `bundled_dir` and user overrides from `user_dir`.
    pub fn from_dirs(bundled_dir: impl Into<PathBuf>, user_dir: impl Into<PathBuf>) -> Self {
        Self {
            bundled_dir: Some(bundled_dir.into()),
            user_dir: user_dir.into(),
        }
    }

    /// Returns the user themes directory path.
    pub fn user_dir(&self) -> &Path {
        &self.user_dir
    }

    /// Returns whether a theme file `id` exists in user or bundled themes.
    pub fn has_file(&self, id: &str) -> bool {
        self.read_by_id(id).is_ok()
    }

    /// Returns whether a grouped `Theme` id (or legacy file id) exists in the catalog.
    pub fn has_theme(&self, id: &str) -> bool {
        if self.has_file(id) {
            return true;
        }
        if BUNDLED_THEME_GROUPS
            .iter()
            .any(|g| g.id == id && (self.has_file(g.light) || self.has_file(g.dark)))
        {
            return true;
        }
        self.list().themes.iter().any(|t| t.id == id)
    }

    /// Resolves `choice` right now given `system_dark`. Single-look `Theme`s render in their
    /// available look without mutating `choice.mode`. Missing or broken themes fall back to Normie.
    pub fn active(&self, choice: &ThemeChoice, system_dark: bool) -> ActiveTheme {
        let want_dark = match choice.mode {
            ColorMode::Dark => true,
            ColorMode::Light => false,
            ColorMode::System => system_dark,
        };
        let (file_id, theme_id, theme_name) = self.pick_target(&choice.theme, want_dark);
        match self.resolve(&file_id) {
            Ok(theme) => ActiveTheme {
                theme,
                theme_id,
                theme_name,
                choice: choice.clone(),
                problem: None,
            },
            Err(err) => {
                let fallback = if want_dark {
                    DEFAULT_DARK
                } else {
                    DEFAULT_LIGHT
                };
                let theme = self.resolve(fallback).unwrap_or_else(|_| ResolvedTheme {
                    id: fallback.to_string(),
                    name: "Normie".to_string(),
                    theme_type: if want_dark {
                        ThemeType::Dark
                    } else {
                        ThemeType::Light
                    },
                    colors: BTreeMap::new(),
                });
                ActiveTheme {
                    theme,
                    theme_id: DEFAULT_THEME.to_string(),
                    theme_name: "Normie".to_string(),
                    choice: choice.clone(),
                    problem: Some(format!("Theme {} {err}; using {fallback}", choice.theme)),
                }
            }
        }
    }

    fn pick_target(&self, id: &str, want_dark: bool) -> (String, String, String) {
        if let Some(group) = BUNDLED_THEME_GROUPS.iter().find(|g| g.id == id) {
            let primary = if want_dark { group.dark } else { group.light };
            let secondary = if want_dark { group.light } else { group.dark };
            let file_id = if self.has_file(primary) || !self.has_file(secondary) {
                primary
            } else {
                secondary
            };
            return (
                file_id.to_string(),
                group.id.to_string(),
                group.name.to_string(),
            );
        }

        let all = self.list().themes;
        let found = all.iter().find(|t| t.id == id).or_else(|| {
            all.iter().find(|t| {
                t.light.as_ref().is_some_and(|v| v.id == id)
                    || t.dark.as_ref().is_some_and(|v| v.id == id)
            })
        });

        if let Some(found) = found {
            let variant = if want_dark {
                found.dark.as_ref().or(found.light.as_ref())
            } else {
                found.light.as_ref().or(found.dark.as_ref())
            };
            if let Some(v) = variant {
                return (v.id.clone(), found.id.clone(), found.name.clone());
            }
        }

        (id.to_string(), id.to_string(), id.to_string())
    }

    /// Lists every grouped `Theme` that loads, sorted by name, plus any broken files.
    pub fn list(&self) -> ThemeList {
        let mut loaded = Vec::new();
        let mut problems = Vec::new();
        for (id, source) in self.ids() {
            match self.resolve(&id) {
                Ok(t) => loaded.push(ThemeFileSummary {
                    id,
                    name: t.name,
                    theme_type: t.theme_type,
                    source,
                    colors: preview_colors(&t.colors),
                }),
                Err(err) => problems.push(format!("themes/{id}.json {err}")),
            }
        }
        ThemeList {
            themes: group_themes(&loaded),
            problems,
        }
    }

    /// Resolves a theme file by `id`, merging any `include` chain base-first.
    pub fn resolve(&self, id: &str) -> Result<ResolvedTheme, ThemeError> {
        let mut chain: Vec<ThemeFile> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut next_ref: Option<String> = Some(id.to_string());
        let mut from_ref: Option<ThemeSourceLoc> = None;

        while let Some(r) = next_ref {
            if chain.len() >= 8 {
                return Err(ThemeError::IncludeDepthExceeded);
            }
            let (loc, text) = if let Some(ref from) = from_ref {
                self.read_include(&r, from)?
            } else {
                self.read_by_id(&r)?
            };
            let key = loc.cache_key();
            if !seen.insert(key) {
                return Err(ThemeError::IncludeCycle(r));
            }
            let file = parse_theme_file(&text)?;
            next_ref = file.include.clone();
            from_ref = Some(loc);
            chain.push(file);
        }

        let top_name = chain.first().and_then(|f| f.name.clone());
        let mut colors = BTreeMap::new();
        for f in chain.iter().rev() {
            for (k, v) in &f.colors {
                colors.insert(k.clone(), v.clone());
            }
        }
        let explicit_type = chain.iter().find_map(|f| f.theme_type);
        let theme_type = explicit_type.unwrap_or_else(|| {
            let bg = colors.get("editor.background").map(String::as_str);
            if bg.is_some_and(|hex| luminance(hex) > 0.4) {
                ThemeType::Light
            } else {
                ThemeType::Dark
            }
        });

        Ok(ResolvedTheme {
            id: id.to_string(),
            name: top_name.unwrap_or_else(|| id.to_string()),
            theme_type,
            colors,
        })
    }

    fn ids(&self) -> BTreeMap<String, ThemeSource> {
        let mut ids = BTreeMap::new();
        if let Some(ref dir) = self.bundled_dir {
            for id in json_ids_in_dir(dir) {
                ids.insert(id, ThemeSource::Bundled);
            }
        } else {
            for (id, _) in BUNDLED_THEME_FILES {
                ids.insert((*id).to_string(), ThemeSource::Bundled);
            }
        }
        for id in json_ids_in_dir(&self.user_dir) {
            ids.insert(id, ThemeSource::User);
        }
        ids
    }

    fn read_by_id(&self, id: &str) -> Result<(ThemeSourceLoc, String), ThemeError> {
        if !is_valid_theme_id(id) {
            return Err(ThemeError::NotFound(id.to_string()));
        }
        let user_file = self.user_dir.join(format!("{id}.json"));
        if user_file.is_file() {
            let text = std::fs::read_to_string(&user_file)?;
            return Ok((ThemeSourceLoc::File(user_file), text));
        }
        if let Some(ref bundled_dir) = self.bundled_dir {
            let bundled_file = bundled_dir.join(format!("{id}.json"));
            if bundled_file.is_file() {
                let text = std::fs::read_to_string(&bundled_file)?;
                return Ok((ThemeSourceLoc::File(bundled_file), text));
            }
        } else if let Some((_, text)) = BUNDLED_THEME_FILES.iter().find(|(bid, _)| *bid == id) {
            return Ok((
                ThemeSourceLoc::Embedded((*id).to_string()),
                (*text).to_string(),
            ));
        }
        Err(ThemeError::NotFound(id.to_string()))
    }

    fn read_include(
        &self,
        rel: &str,
        from: &ThemeSourceLoc,
    ) -> Result<(ThemeSourceLoc, String), ThemeError> {
        match from {
            ThemeSourceLoc::File(from_path) => {
                let Some(parent) = from_path.parent() else {
                    return Err(ThemeError::MissingInclude(rel.to_string()));
                };
                let candidate = parent.join(rel);
                let Ok(canonical) = candidate.canonicalize() else {
                    return Err(ThemeError::MissingInclude(rel.to_string()));
                };
                let allowed_user = self
                    .user_dir
                    .canonicalize()
                    .ok()
                    .is_some_and(|d| canonical.starts_with(&d));
                let allowed_bundled = self
                    .bundled_dir
                    .as_ref()
                    .and_then(|d| d.canonicalize().ok())
                    .is_some_and(|d| canonical.starts_with(&d));
                if !allowed_user && !allowed_bundled {
                    return Err(ThemeError::MissingInclude(rel.to_string()));
                }
                let text = std::fs::read_to_string(&canonical)?;
                Ok((ThemeSourceLoc::File(canonical), text))
            }
            ThemeSourceLoc::Embedded(_) => {
                let trimmed = rel.trim_start_matches("./").trim_end_matches(".json");
                if let Some((_, text)) = BUNDLED_THEME_FILES.iter().find(|(bid, _)| *bid == trimmed)
                {
                    return Ok((
                        ThemeSourceLoc::Embedded(trimmed.to_string()),
                        (*text).to_string(),
                    ));
                }
                Err(ThemeError::MissingInclude(rel.to_string()))
            }
        }
    }
}

enum ThemeSourceLoc {
    File(PathBuf),
    Embedded(String),
}

impl ThemeSourceLoc {
    fn cache_key(&self) -> String {
        match self {
            Self::File(p) => format!("file:{}", p.display()),
            Self::Embedded(id) => format!("embedded:{id}"),
        }
    }
}

fn json_ids_in_dir(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(id) = name_str.strip_suffix(".json")
            && is_valid_theme_id(id)
        {
            out.push(id.to_string());
        }
    }
    out
}
