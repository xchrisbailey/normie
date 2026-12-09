//! `Cmd+K` fuzzy-searchable Command Palette modal overlay.

use crate::app::NormieApp;
use crate::commands::{dispatch_command, token_of_key_event};
use crate::ui::theme::ThemePalette;
use normie_core::keymap::{PaletteItem, action_items, rank_items};
use rune::{
    Color, El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text,
    text_input,
};

/// State for the `Cmd+K` Command Palette overlay.
#[derive(Debug, Clone)]
pub struct PaletteState {
    pub open: bool,
    pub query: TextEdit,
    pub selected: usize,
}

impl Default for PaletteState {
    fn default() -> Self {
        Self {
            open: false,
            query: TextEdit::new(""),
            selected: 0,
        }
    }
}

/// Prefix for snippet insertion items shown in the Command Palette while Composer is open.
pub const SNIPPET_ITEM_PREFIX: &str = "snippet:";

/// Returns filtered & ranked [`PaletteItem`]s for the current query and context.
pub fn filtered_items(app: &NormieApp) -> Vec<PaletteItem> {
    if app.composer.is_some() {
        let items: Vec<PaletteItem> = app
            .snippets
            .iter()
            .map(|s| PaletteItem {
                id: format!("{SNIPPET_ITEM_PREFIX}{}", s.trigger),
                name: format!("Snippet: {}", s.name),
                hint: Some(format!(";{}", s.trigger)),
                keywords: Some(format!(
                    "{} {}",
                    s.trigger,
                    s.text.chars().take(60).collect::<String>()
                )),
            })
            .collect();
        return rank_items(&app.palette.query.text, &items, 50);
    }
    let mut items = action_items(&app.actions, app.active_context());
    for d in &app.drafts {
        let subj = d.subject.trim();
        let title = if subj.is_empty() {
            "(no subject)"
        } else {
            subj
        };
        items.push(PaletteItem {
            id: format!("draft:{}", d.id),
            name: format!("Draft: {title}"),
            keywords: Some(format!("draft {}", d.to)),
            hint: (!d.to.trim().is_empty()).then(|| d.to.clone()),
        });
    }
    rank_items(&app.palette.query.text, &items, 50)
}

/// Moves the Command Palette selection by `delta` within the filtered list.
pub fn move_selection(app: &mut NormieApp, delta: isize) {
    let count = filtered_items(app).len();
    if count == 0 {
        app.palette.selected = 0;
        return;
    }
    let current = app.palette.selected.min(count - 1) as isize;
    app.palette.selected = (current + delta).clamp(0, (count - 1) as isize) as usize;
}

/// Executes the currently selected Command Palette item and closes the palette.
pub fn execute_selected(app: &mut NormieApp, tx: Option<&mut Tx>) -> bool {
    let items = filtered_items(app);
    if items.is_empty() {
        return false;
    }
    let idx = app.palette.selected.min(items.len() - 1);
    let id = items[idx].id.clone();
    run_palette_item(app, &id, tx)
}

fn run_palette_item(app: &mut NormieApp, id: &str, tx: Option<&mut Tx>) -> bool {
    app.palette.open = false;
    app.palette.query.clear();
    app.palette.selected = 0;
    if let Some(trigger) = id.strip_prefix(SNIPPET_ITEM_PREFIX) {
        return app.insert_snippet_by_trigger(trigger, tx);
    }
    dispatch_command(app, id, tx)
}

pub(crate) fn is_palette_toggle_key(app: &NormieApp, ev: &KeyEvent) -> bool {
    let Some(token) = token_of_key_event(ev) else {
        return false;
    };
    app.actions
        .iter()
        .find(|a| a.id == "palette.open")
        .is_some_and(|a| a.keys.iter().any(|k| k == &token))
}

fn handle_palette_nav_key(app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx, allow_jk: bool) -> bool {
    if ev.key == Key::Escape || is_palette_toggle_key(app, ev) {
        app.close_overlays(Some(tx));
        return true;
    }
    match &ev.key {
        Key::Down => {
            move_selection(app, 1);
            true
        }
        Key::Up => {
            move_selection(app, -1);
            true
        }
        Key::Command(ch) if *ch == 'n' || *ch == 'j' => {
            move_selection(app, 1);
            true
        }
        Key::Command(ch) if *ch == 'p' || *ch == 'k' => {
            move_selection(app, -1);
            true
        }
        Key::Text(t) if ev.mods.ctrl && (t == "n" || t == "j") => {
            move_selection(app, 1);
            true
        }
        Key::Text(t) if ev.mods.ctrl && (t == "p" || t == "k") => {
            move_selection(app, -1);
            true
        }
        Key::Text(t) if allow_jk && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && t == "j" => {
            move_selection(app, 1);
            true
        }
        Key::Text(t) if allow_jk && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && t == "k" => {
            move_selection(app, -1);
            true
        }
        Key::Enter if allow_jk => execute_selected(app, Some(tx)),
        _ => false,
    }
}

/// Renders the `Cmd+K` Command Palette modal overlay.
pub fn view(state: &NormieApp, palette: &ThemePalette) -> El {
    let base_size = f32::from(state.appearance.size);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let kbd_style = TextStyle::new((base_size - 2.0).max(10.0), 500.0).family(Family::Mono);

    let items = filtered_items(state);
    let selected = if items.is_empty() {
        0
    } else {
        state.palette.selected.min(items.len() - 1)
    };

    let input = text_input(&state.palette.query, body_style)
        .key("palette-input")
        .label("Type a command")
        .w_full()
        .px(12.0)
        .py(10.0)
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.line2)
        .color(palette.fg)
        .placeholder("Type a command", palette.fg3)
        .caret(palette.accent, palette.sel)
        .single_line()
        .autofocus()
        .on_edit(|app: &mut NormieApp| &mut app.palette.query)
        .on_input_change(|app: &mut NormieApp, _tx| {
            app.palette.selected = 0;
        })
        .on_submit(|app: &mut NormieApp, tx| {
            execute_selected(app, Some(tx));
        })
        .on_input_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_palette_nav_key(app, ev, tx, false)
        });

    let mut list = col()
        .key("palette-list")
        .role("listbox")
        .label("Commands")
        .w_full()
        .max_h(360.0)
        .gap(2.0)
        .focusable(true)
        .scroll(ScrollSpec::default())
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_palette_nav_key(app, ev, tx, true)
        });

    if items.is_empty() {
        list = list.child(
            el().key("palette-empty")
                .w_full()
                .py(16.0)
                .center()
                .child(text("No matches").font(body_style).color(palette.fg3)),
        );
    } else {
        for (i, item) in items.iter().enumerate() {
            let is_sel = i == selected;
            let action_id = item.id.clone();
            let mut item_row = row()
                .key(format!("palette-item-{}", item.id))
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(6.0)
                .justify_between()
                .center_y()
                .fill(if is_sel {
                    palette.sel
                } else {
                    Color::TRANSPARENT
                })
                .on_press_tx(move |app: &mut NormieApp, tx| {
                    run_palette_item(app, &action_id, Some(tx));
                })
                .child(
                    text(&item.name)
                        .font(if is_sel { bold_style } else { body_style })
                        .color(palette.fg),
                );
            if let Some(hint) = &item.hint {
                item_row = item_row.child(
                    el().px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .fill(palette.well)
                        .border(1.0, palette.line)
                        .child(text(hint).font(kbd_style).color(palette.fg2)),
                );
            }
            list = list.child(item_row);
        }
    }

    let dialog = col()
        .key("palette-modal")
        .role("dialog")
        .label("Command Palette")
        .w(520.0)
        .px(14.0)
        .py(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .modal_tx(true, |app: &mut NormieApp, tx| {
            app.close_overlays(Some(tx));
        })
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_palette_nav_key(app, ev, tx, true)
        })
        .child(input)
        .child(list);

    el().key("palette-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.45,
        })
        .child(dialog)
}
