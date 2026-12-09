//! Configuration loaders and appearance settings (`settings.json`, `accounts.json`, etc.).

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Whether the app renders in **Light**, **Dark**, or follows **System**.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMode {
    #[default]
    System,
    Light,
    Dark,
}

/// Bundled typeface family selection (`Geist` or `Katagami`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FontFamily {
    #[default]
    Geist,
    Katagami,
}

/// Face choice within a [`FontFamily`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FontChoice {
    #[default]
    Sans,
    Round,
    Text,
    Serif,
    Mono,
}

/// Row density in the `Unified Inbox` list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    Compact,
    #[default]
    Comfortable,
    Roomy,
}

impl Density {
    /// Height in logical pixels for each row in the virtualized `Unified Inbox`.
    pub const fn row_height_px(self) -> f32 {
        match self {
            Self::Compact => 36.0,
            Self::Comfortable => 44.0,
            Self::Roomy => 52.0,
        }
    }
}

/// Reader / compose column width preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColumnWidth {
    Narrow,
    #[default]
    Standard,
    Wide,
}

/// Appearance settings persisted in `settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Appearance {
    pub family: FontFamily,
    pub font: FontChoice,
    pub size: u16,
    pub density: Density,
    pub width: ColumnWidth,
    pub reduce_motion: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            family: FontFamily::Geist,
            font: FontChoice::Sans,
            size: 13,
            density: Density::Comfortable,
            width: ColumnWidth::Standard,
            reduce_motion: false,
        }
    }
}

impl Appearance {
    /// Returns the row height in logical pixels for the configured [`Density`].
    pub const fn row_height_px(&self) -> f32 {
        self.density.row_height_px()
    }
}

/// Top-level `settings.json` representation (skeleton for M1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub theme: String,
    pub color_mode: ColorMode,
    pub appearance: Appearance,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "normie".to_string(),
            color_mode: ColorMode::System,
            appearance: Appearance::default(),
        }
    }
}

/// Loads `settings.json` from `path`, falling back to [`Settings::default`] if missing or invalid.
pub fn load_settings_or_default(path: &Path) -> Settings {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Settings::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}
