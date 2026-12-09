//! Configuration loaders and appearance settings (`settings.json`, `accounts.json`, etc.).

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use thiserror::Error;

static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

/// Errors returned when saving configuration files.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to serialize settings: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("failed to write settings file: {0}")]
    Io(#[from] std::io::Error),
}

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

impl FontFamily {
    /// Supported [`FontChoice`]s for this typeface family.
    pub const fn available_fonts(self) -> &'static [FontChoice] {
        match self {
            Self::Geist => &[FontChoice::Sans, FontChoice::Serif, FontChoice::Mono],
            Self::Katagami => &[
                FontChoice::Sans,
                FontChoice::Round,
                FontChoice::Text,
                FontChoice::Serif,
                FontChoice::Mono,
            ],
        }
    }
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColumnWidth {
    Narrow,
    #[default]
    Standard,
    Wide,
}

impl ColumnWidth {
    /// Column width in logical pixels matching Electron's `--column` (`600 / 720 / 900`).
    pub const fn width_px(self) -> f32 {
        match self {
            Self::Narrow => 600.0,
            Self::Standard => 720.0,
            Self::Wide => 900.0,
        }
    }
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
    /// Valid UI text sizes in logical pixels (`12..=16`).
    pub const TEXT_SIZES: [u16; 5] = [12, 13, 14, 15, 16];

    /// Returns the row height in logical pixels for the configured [`Density`].
    pub const fn row_height_px(&self) -> f32 {
        self.density.row_height_px()
    }

    /// Returns the column width in logical pixels for the configured [`ColumnWidth`].
    pub const fn column_width_px(&self) -> f32 {
        self.width.width_px()
    }

    /// Normalizes `font` (must be supported by `family`) and `size` (`12..=16`, defaulting to `13`).
    pub fn normalize(mut self) -> Self {
        if !self.family.available_fonts().contains(&self.font) {
            self.font = FontChoice::Sans;
        }
        if !Self::TEXT_SIZES.contains(&self.size) {
            self.size = 13;
        }
        self
    }

    /// Returns the `(sans_slot, mono_slot)` font family names for Rune text rendering.
    pub const fn font_families(&self) -> (&'static str, &'static str) {
        match (self.family, self.font) {
            (FontFamily::Geist, FontChoice::Serif) => ("Geist Serif", "Geist Mono"),
            (FontFamily::Geist, FontChoice::Mono) => ("Geist Mono", "Geist Mono"),
            (FontFamily::Geist, _) => ("Geist", "Geist Mono"),
            (FontFamily::Katagami, FontChoice::Sans) => ("Katagami Sans", "Katagami Mono"),
            (FontFamily::Katagami, FontChoice::Round) => ("Katagami Round", "Katagami Mono"),
            (FontFamily::Katagami, FontChoice::Text) => ("Katagami Text", "Katagami Mono"),
            (FontFamily::Katagami, FontChoice::Serif) => ("Katagami Serif", "Katagami Mono"),
            (FontFamily::Katagami, FontChoice::Mono) => ("Katagami Mono", "Katagami Mono"),
        }
    }
}

/// Top-level `settings.json` representation (skeleton for M1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub theme: String,
    pub color_mode: ColorMode,
    pub appearance: Appearance,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launch_at_login: Option<bool>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "normie".to_string(),
            color_mode: ColorMode::System,
            appearance: Appearance::default(),
            launch_at_login: None,
        }
    }
}

impl Settings {
    /// Returns whether launch-at-login is desired (defaults to `true` per `docs/adr/0002-no-backend.md`).
    pub fn launch_at_login_enabled(&self) -> bool {
        self.launch_at_login.unwrap_or(true)
    }

    /// Parses `settings.json`, supporting both Rust's flat fields and Electron v0.1.3's nested
    /// `theme: { theme, mode }` object, falling back to defaults for missing/invalid parts.
    pub fn from_json_str(raw: &str) -> Self {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
            return Self::default();
        };
        let Some(obj) = value.as_object() else {
            return Self::default();
        };

        let mut settings = Self::default();
        let mut migrated_mode = None;

        if let Some(theme_val) = obj.get("theme") {
            match theme_val {
                serde_json::Value::String(s) if !s.trim().is_empty() => {
                    settings.theme = s.trim().to_string();
                }
                serde_json::Value::Object(t_obj) => {
                    if let Some(t_name) = t_obj.get("theme").and_then(|v| v.as_str())
                        && !t_name.trim().is_empty()
                    {
                        settings.theme = t_name.trim().to_string();
                    } else if let Some(id) = t_obj.get("id").and_then(|v| v.as_str())
                        && !id.trim().is_empty()
                    {
                        settings.theme = id.trim().to_string();
                    }
                    if let Some(m) = t_obj.get("mode").cloned()
                        && let Ok(parsed_mode) = serde_json::from_value::<ColorMode>(m)
                    {
                        migrated_mode = Some(parsed_mode);
                    }
                }
                _ => {}
            }
        }

        if let Some(mode_val) = obj.get("colorMode").cloned()
            && let Ok(parsed_mode) = serde_json::from_value::<ColorMode>(mode_val)
        {
            settings.color_mode = parsed_mode;
        } else if let Some(mode) = migrated_mode {
            settings.color_mode = mode;
        }

        if let Some(app_val) = obj.get("appearance").cloned()
            && let Ok(parsed_app) = serde_json::from_value::<Appearance>(app_val)
        {
            settings.appearance = parsed_app.normalize();
        }

        settings.launch_at_login = obj
            .get("launchAtLogin")
            .and_then(|v| v.as_bool())
            .or_else(|| obj.get("openAtLogin").and_then(|v| v.as_bool()));

        settings
    }
}

/// Loads `settings.json` from `path`, falling back to [`Settings::default`] if missing or invalid.
pub fn load_settings_or_default(path: &Path) -> Settings {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Settings::default();
    };
    Settings::from_json_str(&raw)
}

/// Persists `settings` to `path` atomically (`write` + `sync_all` + `rename`), preserving
/// unrelated top-level fields already present in `settings.json`.
pub fn save_settings_atomic(path: &Path, settings: &Settings) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let mut root = match std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
    {
        Some(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };

    let normalized_appearance = settings.appearance.clone().normalize();
    root.insert(
        "theme".to_string(),
        serde_json::Value::String(settings.theme.clone()),
    );
    root.insert(
        "colorMode".to_string(),
        serde_json::to_value(settings.color_mode)?,
    );
    root.insert(
        "appearance".to_string(),
        serde_json::to_value(normalized_appearance)?,
    );
    if let Some(launch_at_login) = settings.launch_at_login {
        root.insert(
            "launchAtLogin".to_string(),
            serde_json::Value::Bool(launch_at_login),
        );
    }

    let serialized = serde_json::to_string_pretty(&serde_json::Value::Object(root))?;
    write_file_atomic(path, serialized.as_bytes())?;
    Ok(())
}

/// Writes `bytes` + trailing newline to `path` atomically (`write` + `sync_all` + `rename`).
pub(crate) fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.json");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(())
}
