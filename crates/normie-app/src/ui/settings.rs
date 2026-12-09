//! Settings panel shell, Appearance controls, and diagonal split `Theme` preview tiles.

use crate::app::NormieApp;
use crate::ui::theme::ThemePalette;
use crate::updater::{UpdateState, update_note};
use normie_core::config::{
    Appearance, ColorMode, ColumnWidth, Density, FontChoice, FontFamily,
};
use normie_core::themes::{ThemeSource, ThemeSummary, ThemeTokens, ThemeVariant};
use rune::{
    Color, Cursor, El, Family, Key, KeyEvent, ScrollSpec, Shape, TextStyle, Tx, col, el, row, text,
};

/// Active tab inside the Settings panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    Accounts,
    #[default]
    Appearance,
    Mail,
    General,
}

impl SettingsTab {
    const ALL: [Self; 4] = [Self::Accounts, Self::Appearance, Self::Mail, Self::General];

    const fn label(self) -> &'static str {
        match self {
            Self::Accounts => "Accounts",
            Self::Appearance => "Appearance",
            Self::Mail => "Mail",
            Self::General => "General",
        }
    }

    const fn key(self) -> &'static str {
        match self {
            Self::Accounts => "settings-tab-accounts",
            Self::Appearance => "settings-tab-appearance",
            Self::Mail => "settings-tab-mail",
            Self::General => "settings-tab-general",
        }
    }
}

/// Builds the Settings panel view over the active [`ThemePalette`].
pub fn view(state: &NormieApp, palette: &ThemePalette, system_dark: bool) -> El {
    let base_size = f32::from(state.appearance.size);
    let title_style = TextStyle::new((base_size + 3.0).min(18.0), 600.0).family(Family::Sans);
    let heading_style = TextStyle::new(base_size + 1.0, 600.0).family(Family::Sans);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let label_style = TextStyle::new(base_size, 500.0).family(Family::Sans);
    let note_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);

    let header = row()
        .key("settings-header")
        .w_full()
        .h(48.0)
        .px(20.0)
        .gap(12.0)
        .center_y()
        .justify_between()
        .fill(palette.ground)
        .border_sides([0.0, 0.0, 1.0, 0.0], palette.line)
        .child(
            row()
                .gap(12.0)
                .center_y()
                .child(
                    el().key("settings-close-btn")
                        .role("button")
                        .label("Close Settings")
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .px(10.0)
                        .py(5.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.line)
                        .on_press(|app: &mut NormieApp| {
                            app.close_settings();
                        })
                        .child(text("← Back").font(label_style).color(palette.fg)),
                )
                .child(text("Settings").font(title_style).color(palette.fg)),
        )
        .child(
            text("Esc to close")
                .font(note_style)
                .color(palette.fg3),
        );

    let mut tabs = row()
        .key("settings-tabs")
        .role("tablist")
        .w_full()
        .px(20.0)
        .py(8.0)
        .gap(6.0)
        .fill(palette.ground)
        .border_sides([0.0, 0.0, 1.0, 0.0], palette.line);

    for tab in SettingsTab::ALL {
        let active = state.settings_tab == tab;
        tabs = tabs.child(
            el().key(tab.key())
                .role("tab")
                .label(tab.label())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(12.0)
                .py(6.0)
                .radius(6.0)
                .fill(if active { palette.sel } else { Color::TRANSPARENT })
                .on_press(move |app: &mut NormieApp| {
                    app.settings_tab = tab;
                })
                .child(
                    text(tab.label())
                        .font(label_style)
                        .color(if active { palette.fg } else { palette.fg2 }),
                ),
        );
    }

    let body_content = match state.settings_tab {
        SettingsTab::Appearance => appearance_tab(
            state,
            palette,
            system_dark,
            heading_style,
            body_style,
            label_style,
            note_style,
        ),
        SettingsTab::Accounts => placeholder_tab(
            "Accounts",
            "Account sign-in and Identity management land in M2.",
            palette,
            heading_style,
            note_style,
        ),
        SettingsTab::Mail => placeholder_tab(
            "Mail",
            "Splits, notifications, and triage preferences land in M3/M5.",
            palette,
            heading_style,
            note_style,
        ),
        SettingsTab::General => general_tab(
            state,
            palette,
            heading_style,
            body_style,
            label_style,
            note_style,
        ),
    };

    let body = el()
        .key("settings-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(
            col()
                .w_full()
                .items_center()
                .py(24.0)
                .px(24.0)
                .child(
                    col()
                        .key("settings-body")
                        .w_full()
                        .max_w(720.0)
                        .gap(28.0)
                        .child(body_content),
                ),
        );

    col()
        .key("settings-panel")
        .w_full()
        .h_full()
        .fill(palette.ground)
        .child(header)
        .child(tabs)
        .child(body)
}

fn placeholder_tab(
    title: &str,
    note: &str,
    palette: &ThemePalette,
    heading_style: TextStyle,
    note_style: TextStyle,
) -> El {
    col()
        .gap(8.0)
        .child(text(title).font(heading_style).color(palette.fg))
        .child(text(note).font(note_style).color(palette.fg3))
}

fn general_tab(
    state: &NormieApp,
    palette: &ThemePalette,
    heading_style: TextStyle,
    body_style: TextStyle,
    label_style: TextStyle,
    note_style: TextStyle,
) -> El {
    let running_version = &state.updater.config().current_version;
    let status_text = state
        .update_note
        .clone()
        .unwrap_or_else(|| update_note(&state.update_state, running_version));

    let (btn_key, btn_label, is_install) = match &state.update_state {
        UpdateState::ReadyToRestart { .. } => {
            ("settings-update-install", "Restart to Update", true)
        }
        UpdateState::ManualDownload { .. } => {
            ("settings-update-download", "Download update", true)
        }
        _ => ("settings-update-check", "Check for Updates", false),
    };

    let action_btn = el()
        .key(btn_key)
        .role("button")
        .label(btn_label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .px(12.0)
        .py(6.0)
        .radius(6.0)
        .fill(if is_install { palette.sel } else { palette.well })
        .border(1.0, if is_install { palette.accent } else { palette.line })
        .on_press_tx(move |app: &mut NormieApp, tx| {
            if is_install {
                app.install_or_download_update(Some(tx));
            } else {
                app.check_for_updates(Some(tx));
            }
        })
        .child(
            text(btn_label)
                .font(label_style)
                .color(if is_install { palette.accent } else { palette.fg }),
        );

    col()
        .gap(16.0)
        .child(text("Updates").font(heading_style).color(palette.fg))
        .child(setting_row(
            &format!("Normie {running_version}"),
            Some(&status_text),
            action_btn,
            palette,
            body_style,
            note_style,
        ))
}

fn appearance_tab(
    state: &NormieApp,
    palette: &ThemePalette,
    system_dark: bool,
    heading_style: TextStyle,
    body_style: TextStyle,
    label_style: TextStyle,
    note_style: TextStyle,
) -> El {
    let a = &state.appearance;

    // 1. Text and layout section
    let family_row = setting_row(
        "Typeface",
        None,
        segmented(
            "settings-family",
            palette,
            [
                ("settings-family-geist", "Geist", FontFamily::Geist),
                ("settings-family-katagami", "Katagami", FontFamily::Katagami),
            ],
            a.family,
            label_style,
            |app, tx, next_family| {
                let mut next = app.appearance.clone();
                next.family = next_family;
                next = next.normalize();
                app.set_appearance(next, Some(tx));
            },
        ),
        palette,
        body_style,
        note_style,
    );

    let font_options: Vec<(&'static str, &'static str, FontChoice)> = a
        .family
        .available_fonts()
        .iter()
        .map(|&f| {
            let (key, name) = match f {
                FontChoice::Sans => ("settings-font-sans", "Sans"),
                FontChoice::Round => ("settings-font-round", "Round"),
                FontChoice::Text => ("settings-font-text", "Text"),
                FontChoice::Serif => ("settings-font-serif", "Serif"),
                FontChoice::Mono => ("settings-font-mono", "Mono"),
            };
            (key, name, f)
        })
        .collect();

    let font_row = setting_row(
        "Font",
        None,
        segmented(
            "settings-font",
            palette,
            font_options,
            a.font,
            label_style,
            |app, tx, next_font| {
                let mut next = app.appearance.clone();
                next.font = next_font;
                app.set_appearance(next, Some(tx));
            },
        ),
        palette,
        body_style,
        note_style,
    );

    let size_row = setting_row(
        "Text size",
        None,
        size_segmented(a.size, palette),
        palette,
        body_style,
        note_style,
    );

    let density_row = setting_row(
        "Row height",
        None,
        segmented(
            "settings-density",
            palette,
            [
                ("settings-density-compact", "Compact", Density::Compact),
                (
                    "settings-density-comfortable",
                    "Comfortable",
                    Density::Comfortable,
                ),
                ("settings-density-roomy", "Roomy", Density::Roomy),
            ],
            a.density,
            label_style,
            |app, tx, next_density| {
                let mut next = app.appearance.clone();
                next.density = next_density;
                app.set_appearance(next, Some(tx));
            },
        ),
        palette,
        body_style,
        note_style,
    );

    let width_row = setting_row(
        "Column width",
        None,
        segmented(
            "settings-width",
            palette,
            [
                ("settings-width-narrow", "Narrow", ColumnWidth::Narrow),
                ("settings-width-standard", "Standard", ColumnWidth::Standard),
                ("settings-width-wide", "Wide", ColumnWidth::Wide),
            ],
            a.width,
            label_style,
            |app, tx, next_width| {
                let mut next = app.appearance.clone();
                next.width = next_width;
                app.set_appearance(next, Some(tx));
            },
        ),
        palette,
        body_style,
        note_style,
    );

    let motion_row = setting_row(
        "Reduce motion",
        Some("No sliding or fading, even when your system allows it."),
        switch_control(
            "settings-reduce-motion",
            "Reduce motion",
            a.reduce_motion,
            palette,
            |app, tx| {
                let mut next = app.appearance.clone();
                next.reduce_motion = !next.reduce_motion;
                app.set_appearance(next, Some(tx));
            },
        ),
        palette,
        body_style,
        note_style,
    );

    let look_section = col()
        .key("settings-section-look")
        .w_full()
        .gap(12.0)
        .child(
            text("Text and layout")
                .font(heading_style)
                .color(palette.fg),
        )
        .child(family_row)
        .child(font_row)
        .child(size_row)
        .child(density_row)
        .child(width_row)
        .child(motion_row);

    // 2. Theme section: 3-way Color Mode + diagonal split Theme picker grid
    let mode_row = setting_row(
        "Color mode",
        Some("Light, dark, or match your system."),
        segmented(
            "settings-color-mode",
            palette,
            [
                ("settings-mode-system", "System", ColorMode::System),
                ("settings-mode-light", "Light", ColorMode::Light),
                ("settings-mode-dark", "Dark", ColorMode::Dark),
            ],
            state.color_mode,
            label_style,
            move |app, _tx, next_mode| {
                app.set_color_mode(next_mode);
            },
        ),
        palette,
        body_style,
        note_style,
    );

    let theme_ids: Vec<String> = state.theme_list.themes.iter().map(|t| t.id.clone()).collect();
    let mut grid = row()
        .key("settings-theme-grid")
        .role("listbox")
        .label("Theme")
        .focus_group()
        .w_full()
        .flex_wrap()
        .gap(14.0)
        .on_key(move |app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_theme_grid_key(app, &theme_ids, ev, system_dark, tx)
        });

    let active = state.active_theme(system_dark);
    for summary in &state.theme_list.themes {
        let is_selected = summary.id == active.theme_id;
        grid = grid.child(theme_tile(
            summary,
            is_selected,
            palette,
            body_style,
            note_style,
            system_dark,
        ));
    }

    let mut theme_section = col()
        .key("settings-section-theme")
        .w_full()
        .gap(14.0)
        .child(text("Theme").font(heading_style).color(palette.fg))
        .child(mode_row)
        .child(grid)
        .child(
            text("More themes: put VS Code color theme files in the themes folder in Normie's data folder.")
                .font(note_style)
                .color(palette.fg3),
        );

    if !state.theme_list.problems.is_empty() {
        theme_section = theme_section.child(
            text(format!(
                "Ignored invalid theme file(s): {}",
                state.theme_list.problems.join("; ")
            ))
            .font(note_style)
            .color(palette.ansi[1]),
        );
    }

    col().w_full().gap(28.0).child(look_section).child(theme_section)
}

fn handle_theme_grid_key(
    app: &mut NormieApp,
    theme_ids: &[String],
    ev: &KeyEvent,
    system_dark: bool,
    tx: &mut Tx,
) -> bool {
    if theme_ids.is_empty() {
        return false;
    }
    let cols = 4isize;
    let cur = theme_ids
        .iter()
        .position(|id| id == &app.theme_id)
        .unwrap_or(0) as isize;
    let delta = match &ev.key {
        Key::Right => 1,
        Key::Left => -1,
        Key::Down => cols,
        Key::Up => -cols,
        _ => return false,
    };
    let next = (cur + delta).clamp(0, theme_ids.len() as isize - 1) as usize;
    if let Some(next_id) = theme_ids.get(next).cloned() {
        app.choose_theme(&next_id, app.color_mode, system_dark, Some(tx));
        return true;
    }
    false
}

fn setting_row(
    label: &str,
    note: Option<&str>,
    control: El,
    palette: &ThemePalette,
    body_style: TextStyle,
    note_style: TextStyle,
) -> El {
    let mut left = col().gap(2.0).child(text(label).font(body_style).color(palette.fg));
    if let Some(n) = note {
        left = left.child(text(n).font(note_style).color(palette.fg3));
    }
    row()
        .w_full()
        .min_h(32.0)
        .gap(16.0)
        .center_y()
        .justify_between()
        .child(left)
        .child(control)
}

fn segmented<T: Copy + PartialEq + 'static>(
    key: &'static str,
    palette: &ThemePalette,
    options: impl IntoIterator<Item = (&'static str, &'static str, T)>,
    current: T,
    label_style: TextStyle,
    on_pick: impl Fn(&mut NormieApp, &mut Tx, T) + Clone + 'static,
) -> El {
    let mut container = row()
        .key(key)
        .role("radiogroup")
        .padding(3.0)
        .gap(2.0)
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.line);

    for (item_key, label, value) in options {
        let selected = value == current;
        let cb = on_pick.clone();
        container = container.child(
            el().key(item_key)
                .role("radio")
                .label(label)
                .checked(selected)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(10.0)
                .py(4.0)
                .radius(6.0)
                .fill(if selected {
                    palette.paper
                } else {
                    Color::TRANSPARENT
                })
                .border(
                    1.0,
                    if selected {
                        palette.line2
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .on_press_tx(move |app: &mut NormieApp, tx: &mut Tx| {
                    cb(app, tx, value);
                })
                .child(
                    text(label)
                        .font(label_style)
                        .color(if selected { palette.fg } else { palette.fg2 }),
                ),
        );
    }
    container
}

fn size_segmented(current: u16, palette: &ThemePalette) -> El {
    let mut container = row()
        .key("settings-size")
        .role("radiogroup")
        .padding(3.0)
        .gap(2.0)
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.line);

    for size in Appearance::TEXT_SIZES {
        let selected = size == current;
        let (key, name) = match size {
            12 => ("settings-size-12", "Small"),
            13 => ("settings-size-13", "Default"),
            14 => ("settings-size-14", "Large"),
            15 => ("settings-size-15", "Larger"),
            _ => ("settings-size-16", "Largest"),
        };
        let glyph_style = TextStyle::new(f32::from(size), 500.0).family(Family::Sans);
        container = container.child(
            el().key(key)
                .role("radio")
                .label(name)
                .checked(selected)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .w(28.0)
                .h(26.0)
                .center()
                .radius(6.0)
                .fill(if selected {
                    palette.paper
                } else {
                    Color::TRANSPARENT
                })
                .border(
                    1.0,
                    if selected {
                        palette.line2
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .on_press_tx(move |app: &mut NormieApp, tx: &mut Tx| {
                    let mut next = app.appearance.clone();
                    next.size = size;
                    app.set_appearance(next, Some(tx));
                })
                .child(
                    text("A")
                        .font(glyph_style)
                        .color(if selected { palette.fg } else { palette.fg2 }),
                ),
        );
    }
    container
}

fn switch_control(
    key: &'static str,
    label: &'static str,
    checked: bool,
    palette: &ThemePalette,
    on_toggle: impl Fn(&mut NormieApp, &mut Tx) + 'static,
) -> El {
    let thumb_offset = if checked { 14.0 } else { 0.0 };
    row()
        .key(key)
        .role("switch")
        .label(label)
        .checked(checked)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w(34.0)
        .h(20.0)
        .padding(2.0)
        .radius(10.0)
        .fill(if checked { palette.accent } else { palette.line2 })
        .on_press_tx(on_toggle)
        .child(
            el().ml(thumb_offset)
                .size(16.0, 16.0)
                .radius(8.0)
                .fill(palette.paper),
        )
}

fn theme_tile(
    summary: &ThemeSummary,
    is_selected: bool,
    palette: &ThemePalette,
    body_style: TextStyle,
    note_style: TextStyle,
    system_dark: bool,
) -> El {
    let light_palette = summary.light.as_ref().map(variant_palette);
    let dark_palette = summary.dark.as_ref().map(variant_palette);

    let mut meta = match (&summary.light, &summary.dark) {
        (Some(_), Some(_)) => "Light & Dark".to_string(),
        (Some(_), None) => "Light only".to_string(),
        (None, Some(_)) => "Dark only".to_string(),
        (None, None) => String::new(),
    };
    if summary.source == ThemeSource::User {
        meta.push_str(" · yours");
    }

    let id = summary.id.clone();
    let preview_key = format!("theme-preview-{}", summary.id);
    let tile_key = format!("theme-tile-{}", summary.id);
    let border_color = if is_selected {
        palette.accent
    } else {
        palette.line
    };
    let border_width = if is_selected { 2.0 } else { 1.0 };

    let preview = el()
        .key(preview_key)
        .w(156.0)
        .h(98.0)
        .radius(8.0)
        .clip_rounded(8.0)
        .border(border_width, border_color)
        .shape_with(move |size, _scale| {
            build_theme_preview_shape(light_palette.as_ref(), dark_palette.as_ref(), size)
        });

    col()
        .key(tile_key)
        .role("option")
        .label(summary.name.clone())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w(168.0)
        .padding(6.0)
        .gap(8.0)
        .radius(10.0)
        .fill(if is_selected {
            palette.well
        } else {
            Color::TRANSPARENT
        })
        .on_press_tx(move |app: &mut NormieApp, tx: &mut Tx| {
            app.choose_theme(&id, app.color_mode, system_dark, Some(tx));
        })
        .child(preview)
        .child(
            col()
                .px(2.0)
                .gap(1.0)
                .child(
                    text(&summary.name)
                        .font(body_style)
                        .color(if is_selected { palette.fg } else { palette.fg2 })
                        .truncate(),
                )
                .child(text(meta).font(note_style).color(palette.fg3)),
        )
}

fn variant_palette(variant: &ThemeVariant) -> ThemePalette {
    let tokens = ThemeTokens::from_colors(&variant.colors, variant.theme_type);
    ThemePalette::from_tokens(
        &tokens,
        variant.theme_type == normie_core::themes::ThemeType::Dark,
    )
}

/// Builds the Rune [`Shape`] for a `Theme` preview tile (diagonal split when paired, single
/// look otherwise), matching `ThemeMini` in `SettingsPanel.tsx`.
pub fn build_theme_preview_shape(
    light: Option<&ThemePalette>,
    dark: Option<&ThemePalette>,
    size: [f32; 2],
) -> Shape {
    let [w, h] = size;
    if w <= 0.0 || h <= 0.0 {
        return Shape::new();
    }
    let mut shape = Shape::new();
    match (light, dark) {
        (Some(l), Some(d)) => {
            shape = draw_mini_variant(shape, l, w, h, false);
            shape = draw_mini_variant(shape, d, w, h, true);
        }
        (Some(sole), None) | (None, Some(sole)) => {
            shape = draw_mini_variant(shape, sole, w, h, false);
        }
        (None, None) => {}
    }
    shape
}

fn draw_mini_variant(
    mut shape: Shape,
    p: &ThemePalette,
    w: f32,
    h: f32,
    clip_lower_right: bool,
) -> Shape {
    let emit_poly = |s: Shape, poly: &[[f32; 2]], color: Color| -> Shape {
        if clip_lower_right {
            let clipped = clip_to_lower_right_triangle(poly, w, h);
            if clipped.len() >= 3 {
                s.fill(clipped, color)
            } else {
                s
            }
        } else {
            s.fill(poly.to_vec(), color)
        }
    };

    // Ground background
    shape = emit_poly(shape, &rect_poly(0.0, 0.0, w, h), p.ground);

    let pad = 10.0;
    let inner_w = (w - pad * 2.0).max(20.0);

    // Header row: 3 tab bars + active underline + 3 ANSI dots
    let head_y = 14.0;
    let tab_w = inner_w * 0.16;
    for i in 0..3 {
        let tx = pad + i as f32 * (tab_w + 6.0);
        let tab_color = if i == 0 { p.fg } else { p.fg3 };
        shape = emit_poly(shape, &rect_poly(tx, head_y, tab_w, 4.0), tab_color);
        if i == 0 {
            shape = emit_poly(shape, &rect_poly(tx, head_y + 6.0, tab_w, 2.0), p.accent);
        }
    }

    let dot_colors = [p.ansi[5], p.ansi[3], p.ansi[6]];
    for (idx, &dc) in dot_colors.iter().enumerate() {
        let cx = w - pad - 2.5 - (2 - idx) as f32 * 8.0;
        let cy = head_y + 2.0;
        shape = emit_poly(shape, &circle_poly(cx, cy, 2.5, 10), dc);
    }

    // 3 miniature inbox rows (row 0 selected)
    let row_h = 14.0;
    let row_gap = 4.0;
    let rows_top = 28.0;
    for r in 0..3 {
        let ry = rows_top + r as f32 * (row_h + row_gap);
        if r == 0 {
            shape = emit_poly(shape, &rect_poly(pad, ry, inner_w, row_h), p.sel);
            shape = emit_poly(shape, &circle_poly(pad + 7.0, ry + row_h * 0.5, 2.0, 8), p.accent);
        }
        let from_x = pad + 14.0;
        let from_w = (inner_w - 18.0) * 0.26;
        let bar_y = ry + (row_h - 4.0) * 0.5;
        shape = emit_poly(shape, &rect_poly(from_x, bar_y, from_w, 4.0), p.fg);

        let subj_x = from_x + from_w + 5.0;
        let avail_subj = (pad + inner_w - 5.0 - subj_x).max(4.0);
        let subj_w = if r == 2 { avail_subj * 0.45 } else { avail_subj };
        shape = emit_poly(shape, &rect_poly(subj_x, bar_y, subj_w, 4.0), p.fg3);
    }

    shape
}

fn rect_poly(x: f32, y: f32, w: f32, h: f32) -> [[f32; 2]; 4] {
    [[x, y], [x + w, y], [x + w, y + h], [x, y + h]]
}

fn circle_poly(cx: f32, cy: f32, r: f32, steps: usize) -> Vec<[f32; 2]> {
    (0..steps)
        .map(|i| {
            let angle = std::f32::consts::TAU * (i as f32) / (steps as f32);
            [cx + r * angle.cos(), cy + r * angle.sin()]
        })
        .collect()
}

/// Sutherland-Hodgman polygon clip against the lower-right triangle `x * h + y * w >= w * h`.
fn clip_to_lower_right_triangle(poly: &[[f32; 2]], w: f32, h: f32) -> Vec<[f32; 2]> {
    let signed = |p: [f32; 2]| p[0] * h + p[1] * w - w * h;
    let mut out = Vec::with_capacity(poly.len() + 2);
    if poly.is_empty() {
        return out;
    }
    let mut prev = poly[poly.len() - 1];
    let mut prev_d = signed(prev);
    for &curr in poly {
        let curr_d = signed(curr);
        let prev_in = prev_d >= 0.0;
        let curr_in = curr_d >= 0.0;
        if curr_in != prev_in {
            let denom = prev_d - curr_d;
            let t = if denom.abs() > f32::EPSILON {
                (prev_d / denom).clamp(0.0, 1.0)
            } else {
                0.5
            };
            out.push([
                prev[0] + (curr[0] - prev[0]) * t,
                prev[1] + (curr[1] - prev[1]) * t,
            ]);
        }
        if curr_in {
            out.push(curr);
        }
        prev = curr;
        prev_d = curr_d;
    }
    out
}
