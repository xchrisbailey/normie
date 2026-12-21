//! `l` fuzzy-searchable `Label` picker modal overlay.

use crate::app::NormieApp;
use crate::commands::token_of_key_event;
use crate::ui::inbox::{is_compact_viewport, is_wide_touch_viewport};
use crate::ui::list_nav::{ListNavDirection, list_nav_direction, step_selection_clamped};
use crate::ui::theme::ThemePalette;
use normie_core::domain::{AccountId, SNOOZED_LABEL};
use normie_core::keymap::{PaletteItem, rank_items};
use rune::{
    Color, Cursor, Cx, El, Family, Haptic, HapticOutcome, Key, KeyEvent, ScrollSpec, TextEdit,
    TextStyle, Tx, col, el, row, text, text_input,
};

/// State for the `l` `Label` picker overlay.
#[derive(Debug, Clone)]
pub struct LabelPickerState {
    pub open: bool,
    pub thread_key: String,
    pub account_id: AccountId,
    pub moves: bool,
    pub available: Vec<String>,
    pub applied: Vec<String>,
    pub query: TextEdit,
    pub selected: usize,
}

impl Default for LabelPickerState {
    fn default() -> Self {
        Self {
            open: false,
            thread_key: String::new(),
            account_id: String::new(),
            moves: false,
            available: Vec::new(),
            applied: Vec::new(),
            query: TextEdit::new(""),
            selected: 0,
        }
    }
}

/// An option displayed in the `Label` picker list (existing `Label` or create-new action).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelPickerItem {
    pub label: String,
    pub applied: bool,
    pub is_create: bool,
}

fn is_creatable_label_name(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('\\')
        || trimmed.eq_ignore_ascii_case("INBOX")
        || trimmed == SNOOZED_LABEL
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !lower.starts_with("[gmail]/") && !lower.starts_with("[google mail]/")
}

/// Returns fuzzy-filtered `Label` items plus an optional create-new option for the typed query.
pub fn filtered_items(state: &LabelPickerState) -> Vec<LabelPickerItem> {
    let palette_items: Vec<PaletteItem> = state
        .available
        .iter()
        .map(|name| PaletteItem {
            id: name.clone(),
            name: name.clone(),
            hint: None,
            keywords: None,
        })
        .collect();

    let ranked = rank_items(&state.query.text, &palette_items, 50);
    let mut out: Vec<LabelPickerItem> = ranked
        .into_iter()
        .map(|item| {
            let applied = state.applied.iter().any(|a| a == &item.name);
            LabelPickerItem {
                label: item.name,
                applied,
                is_create: false,
            }
        })
        .collect();

    let trimmed = state.query.text.trim();
    if is_creatable_label_name(trimmed)
        && !state
            .available
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(trimmed))
    {
        out.push(LabelPickerItem {
            label: trimmed.to_string(),
            applied: false,
            is_create: true,
        });
    }

    out
}

/// Moves the `Label` picker selection one row in `direction` within the filtered list.
pub fn move_selection(app: &mut NormieApp, direction: ListNavDirection) {
    let count = filtered_items(&app.label_picker).len();
    step_selection_clamped(&mut app.label_picker.selected, count, direction);
}

/// Applies/toggles/creates `item` on the target `Thread` and closes the `Label` picker.
pub fn apply_label_item(
    app: &mut NormieApp,
    item: &LabelPickerItem,
    mut tx: Option<&mut Tx>,
) -> bool {
    let on = if app.label_picker.moves {
        true
    } else {
        !item.applied
    };
    let target_key = app.label_picker.thread_key.clone();
    let label = item.label.clone();
    app.close_overlays(tx.as_deref_mut());
    let applied = if target_key.is_empty() {
        app.apply_label_to_selected(&label, on, tx.as_deref_mut())
    } else {
        app.apply_label_to_key(&target_key, &label, on, tx.as_deref_mut())
    };
    if applied && let Some(tx_ref) = tx {
        tx_ref.haptic(Haptic::Notify(HapticOutcome::Success));
    }
    applied
}

/// Executes the currently highlighted item in the `Label` picker.
pub fn execute_selected(app: &mut NormieApp, tx: Option<&mut Tx>) -> bool {
    let items = filtered_items(&app.label_picker);
    if items.is_empty() {
        return false;
    }
    let idx = app.label_picker.selected.min(items.len() - 1);
    let item = items[idx].clone();
    apply_label_item(app, &item, tx)
}

fn is_label_toggle_key(app: &NormieApp, ev: &KeyEvent) -> bool {
    let Some(token) = token_of_key_event(ev) else {
        return false;
    };
    app.actions
        .iter()
        .find(|a| a.id == "thread.label")
        .is_some_and(|a| a.keys.iter().any(|k| k == &token))
}

fn handle_nav_key(app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx, allow_jk: bool) -> bool {
    if ev.key == Key::Escape || (allow_jk && is_label_toggle_key(app, ev)) {
        app.close_overlays(Some(tx));
        return true;
    }
    if let Some(direction) = list_nav_direction(ev, allow_jk) {
        move_selection(app, direction);
        return true;
    }
    if allow_jk && ev.key == Key::Enter {
        return execute_selected(app, Some(tx));
    }
    false
}

/// Renders the `l` `Label` picker modal overlay.
pub fn view(state: &NormieApp, cx: &Cx<NormieApp>, palette: &ThemePalette) -> El {
    let is_compact = is_compact_viewport(cx);
    let is_narrow = is_compact && !is_wide_touch_viewport(cx);
    let [safe_top, safe_right, safe_bottom, safe_left] = cx.safe_area();
    let bottom_pad = safe_bottom.max(cx.keyboard_inset());
    let base_size = f32::from(state.appearance.size);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let badge_style = TextStyle::new((base_size - 2.0).max(10.0), 500.0).family(Family::Mono);

    let moves = state.label_picker.moves;
    let placeholder = if moves {
        "Move to Label or create…"
    } else {
        "Apply or create Label…"
    };
    let dialog_title = if moves { "Move to" } else { "Apply Label" };
    let max_list_h = if is_compact {
        (cx.window_size().1 - safe_top - bottom_pad - 180.0).clamp(110.0, 260.0)
    } else {
        320.0
    };

    let items = filtered_items(&state.label_picker);
    let selected = if items.is_empty() {
        0
    } else {
        state.label_picker.selected.min(items.len() - 1)
    };

    let mut input = text_input(&state.label_picker.query, body_style)
        .key("label-picker-input")
        .label(placeholder)
        .w_full()
        .px(12.0)
        .py(if is_compact { 12.0 } else { 10.0 })
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.line2)
        .color(palette.fg)
        .placeholder(placeholder, palette.fg3)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(|app: &mut NormieApp| &mut app.label_picker.query)
        .on_input_change(|app: &mut NormieApp, _tx| {
            app.label_picker.selected = 0;
        })
        .on_submit(|app: &mut NormieApp, tx: &mut Tx| {
            execute_selected(app, Some(tx));
        })
        .on_input_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_nav_key(app, ev, tx, false)
        });
    if is_compact {
        input = input.min_h(44.0);
    } else {
        input = input.autofocus();
    }

    let mut list = col()
        .key("label-picker-list")
        .role("listbox")
        .label("Labels")
        .w_full()
        .max_h(max_list_h)
        .gap(2.0)
        .focusable(true)
        .scroll(ScrollSpec::default())
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_nav_key(app, ev, tx, true)
        });

    if items.is_empty() {
        list = list.child(
            el().key("label-picker-empty")
                .w_full()
                .px(8.0)
                .py(16.0)
                .center()
                .child(
                    text("No Labels yet — type a name to create one")
                        .font(body_style)
                        .color(palette.fg3)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    } else {
        for (i, item) in items.iter().enumerate() {
            let is_sel = i == selected;
            let item_clone = item.clone();
            let row_key = if item.is_create {
                "label-picker-create".to_string()
            } else {
                format!("label-picker-item-{}", item.label)
            };
            let caption = if item.is_create {
                format!("Create \"{}\"", item.label)
            } else {
                item.label.clone()
            };

            let mut left = row().grow(1.0).min_w(0.0).gap(8.0).center_y();
            if item.applied {
                left = left.child(text("✓").font(bold_style).color(palette.accent));
            }
            left = left.child(
                text(caption)
                    .font(if is_sel || item.applied {
                        bold_style
                    } else {
                        body_style
                    })
                    .color(if item.is_create {
                        palette.accent
                    } else {
                        palette.fg
                    })
                    .min_w(0.0)
                    .truncate(),
            );

            let mut item_row = row()
                .key(row_key)
                .role("button")
                .label(item.label.clone())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .w_full()
                .px(12.0)
                .py(if is_compact { 10.0 } else { 8.0 })
                .radius(6.0)
                .justify_between()
                .center_y()
                .fill(if is_sel {
                    palette.sel
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                    apply_label_item(app, &item_clone, Some(tx));
                })
                .child(left);
            if is_compact {
                item_row = item_row.min_h(44.0);
            }

            let hint = if item.is_create {
                Some("New")
            } else if item.applied && !moves {
                Some("Applied")
            } else {
                None
            };
            if let Some(hint_text) = hint {
                item_row = item_row.child(
                    el().px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .fill(palette.well)
                        .border(1.0, palette.line)
                        .child(text(hint_text).font(badge_style).color(palette.fg2)),
                );
            }
            list = list.child(item_row);
        }
    }

    let mut header_row = row()
        .w_full()
        .center_y()
        .justify_between()
        .child(text(dialog_title).font(bold_style).color(palette.fg));
    if is_compact {
        header_row = header_row.child(
            el().key("label-picker-close-btn")
                .role("button")
                .label("Close")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .min_w(44.0)
                .min_h(44.0)
                .px(12.0)
                .center()
                .radius(8.0)
                .fill(palette.well)
                .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                    app.close_overlays(Some(tx));
                })
                .child(text("Close").font(badge_style).color(palette.fg2)),
        );
    }

    let mut dialog = col()
        .key("label-picker-modal")
        .role("dialog")
        .label(dialog_title)
        .w_full()
        .max_h_full()
        .px(14.0)
        .py(14.0)
        .gap(10.0)
        .radius(if is_compact { 14.0 } else { 12.0 })
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .modal_tx(true, |app: &mut NormieApp, tx: &mut Tx| {
            app.close_overlays(Some(tx));
        })
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_nav_key(app, ev, tx, true)
        });
    if !is_narrow {
        dialog = dialog.max_w(460.0);
    }
    if is_compact {
        dialog = dialog.child(header_row);
    }
    dialog = dialog.child(input).child(list);

    let mut backdrop = col()
        .key("label-picker-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.45,
        });
    if is_narrow {
        backdrop = backdrop
            .pt(safe_top.max(8.0))
            .pb(bottom_pad)
            .pl(safe_left)
            .pr(safe_right)
            .justify_end()
            .items_center();
    } else {
        backdrop = backdrop
            .pt(safe_top + if is_compact { 8.0 } else { 20.0 })
            .pb(bottom_pad + if is_compact { 8.0 } else { 20.0 })
            .pl(safe_left + if is_compact { 12.0 } else { 20.0 })
            .pr(safe_right + if is_compact { 12.0 } else { 20.0 })
            .center();
    }
    backdrop.child(dialog)
}
