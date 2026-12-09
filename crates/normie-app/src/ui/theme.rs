//! Theme palettes and `Color Mode` resolution backed by [`normie_core::themes`].

use normie_core::config::ColorMode;
use normie_core::themes::{ActiveTheme, ResolvedTheme, Rgba8, ThemeTokens, ThemeType};
use rune::Color;
use rune::color::srgb_decode;

/// Converts 8-bit sRGB channels into linear `rune::Color`.
pub fn rgb(r: u8, g: u8, b: u8) -> Color {
    rgba(r, g, b, 255)
}

/// Converts 8-bit sRGB + alpha channels into linear `rune::Color`.
pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color {
        r: srgb_decode(f32::from(r) / 255.0),
        g: srgb_decode(f32::from(g) / 255.0),
        b: srgb_decode(f32::from(b) / 255.0),
        a: f32::from(a) / 255.0,
    }
}

/// Converts [`Rgba8`] into linear `rune::Color`.
pub fn from_rgba8(c: Rgba8) -> Color {
    rgba(c.r, c.g, c.b, c.a)
}

/// Semantic color tokens for Normie's Rune UI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemePalette {
    pub is_dark: bool,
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
    pub shadow: Color,
    pub scrim: Color,
    pub ansi: [Color; 16],
}

impl ThemePalette {
    /// Converts resolved [`ThemeTokens`] into linear Rune [`Color`]s.
    pub fn from_tokens(tokens: &ThemeTokens, is_dark: bool) -> Self {
        Self {
            is_dark,
            ground: from_rgba8(tokens.ground),
            paper: from_rgba8(tokens.paper),
            well: from_rgba8(tokens.well),
            sel: from_rgba8(tokens.sel),
            line: from_rgba8(tokens.line),
            line2: from_rgba8(tokens.line2),
            fg: from_rgba8(tokens.fg),
            fg2: from_rgba8(tokens.fg2),
            fg3: from_rgba8(tokens.fg3),
            accent: from_rgba8(tokens.accent),
            accent_fg: from_rgba8(tokens.accent_fg),
            shadow: from_rgba8(tokens.shadow),
            scrim: from_rgba8(tokens.scrim),
            ansi: tokens.ansi.map(from_rgba8),
        }
    }

    /// Resolves semantic Rune colors directly from a [`ResolvedTheme`].
    pub fn from_resolved(theme: &ResolvedTheme) -> Self {
        let tokens = ThemeTokens::from_resolved(theme);
        Self::from_tokens(&tokens, theme.theme_type == ThemeType::Dark)
    }

    /// Resolves semantic Rune colors from an [`ActiveTheme`].
    pub fn from_active(active: &ActiveTheme) -> Self {
        Self::from_resolved(&active.theme)
    }

    /// Normie Dark palette (`assets/themes/normie-dark.json`).
    pub fn normie_dark() -> Self {
        Self {
            is_dark: true,
            ground: rgb(0x1a, 0x17, 0x25),
            paper: rgb(0x22, 0x1e, 0x30),
            well: rgb(0x22, 0x1e, 0x30),
            sel: rgb(0x2b, 0x25, 0x45),
            line: rgb(0x2c, 0x27, 0x40),
            line2: rgb(0x3b, 0x35, 0x54),
            fg: rgb(0xec, 0xe9, 0xf7),
            fg2: rgb(0xaa, 0xa3, 0xc4),
            fg3: rgb(0x85, 0x7e, 0xa3),
            accent: rgb(0xb4, 0x9b, 0xff),
            accent_fg: rgb(0x1a, 0x17, 0x25),
            shadow: rgba(0x00, 0x00, 0x00, 0x80),
            scrim: rgba(0x1a, 0x17, 0x25, 0x8c),
            ansi: [
                rgb(0x0f, 0x0d, 0x16),
                rgb(0xff, 0x9a, 0x85),
                rgb(0x4f, 0xdc, 0x9c),
                rgb(0xff, 0xd1, 0x66),
                rgb(0x7f, 0xcf, 0xff),
                rgb(0xb4, 0x9b, 0xff),
                rgb(0x7e, 0xe0, 0xe0),
                rgb(0xaa, 0xa3, 0xc4),
                rgb(0x4f, 0x48, 0x70),
                rgb(0xff, 0xb3, 0xa3),
                rgb(0x7f, 0xe8, 0xb8),
                rgb(0xff, 0xe0, 0x99),
                rgb(0xa6, 0xdd, 0xff),
                rgb(0xcd, 0xbb, 0xff),
                rgb(0xa8, 0xed, 0xed),
                rgb(0xec, 0xe9, 0xf7),
            ],
        }
    }

    /// Normie Light palette (`assets/themes/normie-light.json`).
    pub fn normie_light() -> Self {
        Self {
            is_dark: false,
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
            shadow: rgba(0x26, 0x21, 0x3a, 0x24),
            scrim: rgba(0xfb, 0xfa, 0xff, 0x8c),
            ansi: [
                rgb(0x26, 0x21, 0x3a),
                rgb(0xd9, 0x48, 0x2f),
                rgb(0x1f, 0x8f, 0x5c),
                rgb(0xb0, 0x78, 0x00),
                rgb(0x1f, 0x78, 0xc2),
                rgb(0x6b, 0x4f, 0xe0),
                rgb(0x13, 0x87, 0x8a),
                rgb(0x77, 0x70, 0x8f),
                rgb(0x5b, 0x55, 0x73),
                rgb(0xff, 0x8a, 0x73),
                rgb(0x3c, 0xcf, 0x8e),
                rgb(0xff, 0xd1, 0x66),
                rgb(0x6c, 0xc4, 0xff),
                rgb(0x9d, 0x84, 0xff),
                rgb(0x4f, 0xc9, 0xc9),
                rgb(0xfb, 0xfa, 0xff),
            ],
        }
    }

    /// Resolves the default Normie palette from `ColorMode` and OS dark-mode state.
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
