//! Theme palettes and `Color Mode` resolution matching `normie-dark.json` / `normie-light.json`.

use normie_core::config::ColorMode;
use rune::Color;
use rune::color::srgb_decode;

/// Converts 8-bit sRGB channels into linear `rune::Color`.
pub fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: srgb_decode(f32::from(r) / 255.0),
        g: srgb_decode(f32::from(g) / 255.0),
        b: srgb_decode(f32::from(b) / 255.0),
        a: 1.0,
    }
}

/// Semantic color tokens for Normie's UI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemePalette {
    pub ground: Color,
    pub paper: Color,
    pub well: Color,
    pub sel: Color,
    pub line: Color,
    pub line2: Color,
    pub fg: Color,
    pub fg2: Color,
    pub fg3: Color,
    pub accent: Color,
    pub accent_fg: Color,
}

impl ThemePalette {
    /// Normie Dark palette (`src/main/assets/themes/normie-dark.json`).
    pub fn normie_dark() -> Self {
        Self {
            ground: rgb(0x1a, 0x17, 0x25),
            paper: rgb(0x22, 0x1e, 0x30),
            well: rgb(0x15, 0x13, 0x1e),
            sel: rgb(0x2b, 0x25, 0x45),
            line: rgb(0x2c, 0x27, 0x40),
            line2: rgb(0x3b, 0x35, 0x54),
            fg: rgb(0xec, 0xe9, 0xf7),
            fg2: rgb(0xaa, 0xa3, 0xc4),
            fg3: rgb(0x85, 0x7e, 0xa3),
            accent: rgb(0xb4, 0x9b, 0xff),
            accent_fg: rgb(0x1a, 0x17, 0x25),
        }
    }

    /// Normie Light palette (`src/main/assets/themes/normie-light.json`).
    pub fn normie_light() -> Self {
        Self {
            ground: rgb(0xfb, 0xfa, 0xff),
            paper: rgb(0xff, 0xff, 0xff),
            well: rgb(0xf2, 0xf0, 0xf8),
            sel: rgb(0xec, 0xe6, 0xff),
            line: rgb(0xe3, 0xe0, 0xee),
            line2: rgb(0xcf, 0xca, 0xe0),
            fg: rgb(0x26, 0x21, 0x3a),
            fg2: rgb(0x5b, 0x55, 0x73),
            fg3: rgb(0x77, 0x70, 0x8f),
            accent: rgb(0x6b, 0x4f, 0xe0),
            accent_fg: rgb(0xff, 0xff, 0xff),
        }
    }

    /// Resolves the active palette from `ColorMode` and the OS dark-mode state.
    pub fn resolve(mode: ColorMode, system_dark: bool) -> Self {
        let use_dark = match mode {
            ColorMode::System => system_dark,
            ColorMode::Dark => true,
            ColorMode::Light => false,
        };
        if use_dark {
            Self::normie_dark()
        } else {
            Self::normie_light()
        }
    }
}
