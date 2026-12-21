//! Line SVG icons ported from Electron's `src/renderer/icons.tsx` and rendered via [`rune::Icon`].

use crate::ui::theme::ThemePalette;
use rune::{Color, El, Icon};

pub static MAIL_ICON: Icon = Icon {
    name: "normie.mail",
    view: 24.0,
    body: r#"<rect x="3" y="5" width="18" height="14" rx="3" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><path d="M4 7l8 6 8-6" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static SETTINGS_ICON: Icon = Icon {
    name: "normie.settings",
    view: 24.0,
    body: r#"<path d="M4 7h9M17 7h3M4 17h3M11 17h9" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><circle cx="15" cy="7" r="2" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><circle cx="9" cy="17" r="2" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static SEARCH_ICON: Icon = Icon {
    name: "normie.search",
    view: 24.0,
    body: r#"<circle cx="11" cy="11" r="6.5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><path d="M16 16l4.5 4.5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static COMPOSE_ICON: Icon = Icon {
    name: "normie.compose",
    view: 24.0,
    body: r#"<path d="M4 20l1-4.5L15.5 5a2.1 2.1 0 013 3L8 18.5z" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><path d="M13.5 7l3 3" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static MORE_ICON: Icon = Icon {
    name: "normie.more",
    view: 24.0,
    body: r#"<path d="M6 12h.01M12 12h.01M18 12h.01" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Calm keycap check emblem for empty Split views.
pub static DONE_MARK: Icon = Icon {
    name: "normie.done-mark",
    view: 64.0,
    body: r#"<rect x="6" y="6" width="52" height="52" rx="14" fill="none" stroke="currentColor" stroke-width="2.5"/><path d="M14 46h36" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" opacity="0.35"/><path d="M21 29l8 8 14-15" fill="none" stroke="currentColor" stroke-width="3.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static DONE_ICON: Icon = Icon {
    name: "normie.done",
    view: 24.0,
    body: r#"<path d="M5 12.5l4.5 4.5L19 7.5" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static SNOOZE_ICON: Icon = Icon {
    name: "normie.snooze",
    view: 24.0,
    body: r#"<circle cx="12" cy="13" r="7.5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><path d="M12 9v4.5l3 2" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static REPLY_ICON: Icon = Icon {
    name: "normie.reply",
    view: 24.0,
    body: r#"<path d="M10 6L4 12l6 6M4.5 12H14a6 6 0 016 6v1" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static BACK_ICON: Icon = Icon {
    name: "normie.back",
    view: 24.0,
    body: r#"<path d="M14.5 6l-6 6 6 6" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static ALL_ICON: Icon = Icon {
    name: "normie.split.all",
    view: 24.0,
    body: r#"<rect x="4" y="9" width="16" height="11" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><path d="M6.5 6h11M9 3h6" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static STAR_ICON: Icon = Icon {
    name: "normie.split.star",
    view: 24.0,
    body: r#"<path d="M12 3.5l2.6 5.3 5.8.8-4.2 4.1 1 5.8L12 16.8l-5.2 2.7 1-5.8-4.2-4.1 5.8-.8z" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static STAR_FILLED_ICON: Icon = Icon {
    name: "normie.star.filled",
    view: 24.0,
    body: r#"<path d="M12 3.5l2.6 5.3 5.8.8-4.2 4.1 1 5.8L12 16.8l-5.2 2.7 1-5.8-4.2-4.1 5.8-.8z" fill="currentColor" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static CLOCK_ICON: Icon = Icon {
    name: "normie.split.clock",
    view: 24.0,
    body: r#"<circle cx="12" cy="13" r="7.5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><path d="M12 9v4.5l3 2M4 5l3-2M20 5l-3-2" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static NEWS_ICON: Icon = Icon {
    name: "normie.split.news",
    view: 24.0,
    body: r#"<rect x="3.5" y="4.5" width="14" height="15" rx="2" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><path d="M17.5 9H20v8.5a2 2 0 01-2 2M7 9h7M7 12.5h7M7 16h4" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static TRAY_ICON: Icon = Icon {
    name: "normie.split.tray",
    view: 24.0,
    body: r#"<path d="M3.5 13l2.7-7.2A2 2 0 018.1 4.5h7.8a2 2 0 011.9 1.3l2.7 7.2v5a1.5 1.5 0 01-1.5 1.5h-14A1.5 1.5 0 013.5 18z" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><path d="M3.5 13H8l1.5 2.5h5L16 13h4.5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static PERSON_ICON: Icon = Icon {
    name: "normie.split.person",
    view: 24.0,
    body: r#"<circle cx="12" cy="8.5" r="3.8" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><path d="M4.5 20a7.5 7.5 0 0115 0" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static TAG_ICON: Icon = Icon {
    name: "normie.split.tag",
    view: 24.0,
    body: r#"<path d="M3.5 12.2V4.5a1 1 0 011-1h7.7l8.3 8.3a1.4 1.4 0 010 2l-6.7 6.7a1.4 1.4 0 01-2 0z" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><circle cx="8" cy="8" r="1.3" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static TRASH_ICON: Icon = Icon {
    name: "normie.trash",
    view: 24.0,
    body: r#"<path d="M4 7h16M9 7V4.5h6V7M6.5 7l1 12.5a1.5 1.5 0 001.5 1.5h6a1.5 1.5 0 001.5-1.5L17.5 7M10 11v6M14 11v6" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static SPINNER_RING_ICON: Icon = Icon {
    name: "normie.spinner.ring",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" stroke-width="2"/>"#,
};

pub static SPINNER_ARC_ICON: Icon = Icon {
    name: "normie.spinner.arc",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/>"#,
};

/// Returns the vector line icon associated with a `Split` id (`Tag` fallback for custom/account splits).
pub fn split_icon(split_id: &str) -> &'static Icon {
    match split_id {
        "inbox" => &ALL_ICON,
        "important" => &STAR_ICON,
        "other" => &TRAY_ICON,
        "newsletters" => &NEWS_ICON,
        "vip" => &PERSON_ICON,
        "snoozed" => &CLOCK_ICON,
        _ => &TAG_ICON,
    }
}

/// Returns the semantic ANSI accent color for a built-in `Split` (`fg3` fallback for custom/account splits).
pub fn split_icon_color(split_id: &str, palette: &ThemePalette) -> Color {
    match split_id {
        "inbox" => palette.ansi[5],       // magenta
        "important" => palette.ansi[3],   // yellow
        "other" => palette.ansi[2],       // green
        "newsletters" => palette.ansi[1], // red
        "vip" => palette.ansi[6],         // cyan
        "snoozed" => palette.ansi[4],     // blue
        _ => palette.fg3,
    }
}

/// Builds a square tinted vector icon element.
pub fn svg_icon(icon: &'static Icon, size: f32, color: Color) -> El {
    rune::icon(icon, size).color(color)
}
