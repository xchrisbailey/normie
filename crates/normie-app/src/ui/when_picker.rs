//! Shared natural-language `WhenPicker` modal overlay for `Snooze`, `Reminder`, and `Send Later`.

use crate::app::NormieApp;
use crate::ui::inbox::{is_compact_viewport, is_wide_touch_viewport};
use crate::ui::list_nav::{ListNavDirection, list_nav_direction, step_selection_clamped};
use crate::ui::theme::ThemePalette;
use normie_core::when::{describe_when_ms, parse_when_ms, suggestions_ms};
use rune::{
    Color, Cursor, Cx, El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el,
    row, text, text_input,
};

/// Target workflow for [`WhenPickerState`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WhenPickerMode {
    Snooze {
        thread_key: String,
    },
    #[default]
    SendLater,
    Reminder,
    ThreadReminder {
        account_id: String,
        thread_key: String,
        message_id: String,
    },
}

/// A rendered choice row inside `WhenPicker`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhenChoice {
    pub label: String,
    pub at_ms: i64,
}

/// Interactive state for the `WhenPicker` modal overlay.
#[derive(Debug, Clone)]
pub struct WhenPickerState {
    pub open: bool,
    pub mode: WhenPickerMode,
    pub query: TextEdit,
    pub selected: usize,
    pub now_ms: i64,
}

impl Default for WhenPickerState {
    fn default() -> Self {
        Self {
            open: false,
            mode: WhenPickerMode::default(),
            query: TextEdit::new(""),
            selected: 0,
            now_ms: 1_700_000_000_000,
        }
    }
}

impl WhenPickerState {
    /// Opens `WhenPicker` for `mode` anchored at `now_ms`.
    pub fn open_mode(&mut self, mode: WhenPickerMode, now_ms: i64) {
        self.open = true;
        self.mode = mode;
        self.query.clear();
        self.selected = 0;
        self.now_ms = now_ms;
    }

    /// Closes `WhenPicker` and clears its query.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected = 0;
    }

    /// Returns the modal title for the active mode.
    pub fn title(&self) -> &'static str {
        match &self.mode {
            WhenPickerMode::Snooze { .. } => "Snooze until",
            WhenPickerMode::SendLater => "Send at",
            WhenPickerMode::Reminder | WhenPickerMode::ThreadReminder { .. } => {
                "Reminder if no reply by"
            }
        }
    }

    /// Computes the available schedule choices for the current `query` and `now_ms`.
    pub fn choices(&self, hour12: bool) -> Vec<WhenChoice> {
        let trimmed = self.query.text.trim();
        if trimmed.is_empty() {
            return suggestions_ms(self.now_ms)
                .into_iter()
                .map(|s| WhenChoice {
                    label: format!(
                        "{} · {}",
                        s.label,
                        describe_when_ms(s.at_ms, self.now_ms, hour12)
                    ),
                    at_ms: s.at_ms,
                })
                .collect();
        }
        match parse_when_ms(trimmed, self.now_ms) {
            Some(at_ms) => vec![WhenChoice {
                label: describe_when_ms(at_ms, self.now_ms, hour12),
                at_ms,
            }],
            None => Vec::new(),
        }
    }
}

/// Moves the `WhenPicker` highlight one row in `direction` within the current choices.
pub fn move_selection(app: &mut NormieApp, direction: ListNavDirection) {
    let count = app.when_picker.choices(true).len();
    step_selection_clamped(&mut app.when_picker.selected, count, direction);
}

fn handle_when_picker_key(
    app: &mut NormieApp,
    ev: &KeyEvent,
    tx: &mut Tx,
    allow_enter: bool,
) -> bool {
    if ev.key == Key::Escape {
        app.close_when_picker(Some(tx));
        return true;
    }
    if let Some(direction) = list_nav_direction(ev, false) {
        move_selection(app, direction);
        return true;
    }
    if allow_enter && ev.key == Key::Enter {
        return app.confirm_when_picker(Some(tx));
    }
    false
}

/// Renders the shared `WhenPicker` modal overlay.
pub fn view(state: &NormieApp, cx: &Cx<NormieApp>, palette: &ThemePalette) -> El {
    let is_compact = is_compact_viewport(cx);
    let is_narrow = is_compact && !is_wide_touch_viewport(cx);
    let [safe_top, safe_right, safe_bottom, safe_left] = cx.safe_area();
    let bottom_pad = safe_bottom.max(cx.keyboard_inset());
    let base_size = f32::from(state.appearance.size);
    let title_style = TextStyle::new((base_size + 1.0).min(16.0), 600.0).family(Family::Sans);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 2.0).max(10.0), 500.0).family(Family::Mono);

    let title = state.when_picker.title();
    let show_send_later_note = matches!(state.when_picker.mode, WhenPickerMode::SendLater)
        && (is_compact || cfg!(target_os = "ios"));
    let max_list_h = if is_compact {
        let reserved = if show_send_later_note { 220.0 } else { 190.0 };
        (cx.window_size().1 - safe_top - bottom_pad - reserved).clamp(96.0, 260.0)
    } else {
        300.0
    };
    let choices = state.when_picker.choices(true);
    let selected = if choices.is_empty() {
        0
    } else {
        state.when_picker.selected.min(choices.len() - 1)
    };

    let mut close_btn = el()
        .key("when-picker-close-btn")
        .role("button")
        .label("Close")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .center()
        .radius(if is_compact { 8.0 } else { 4.0 })
        .fill(palette.well)
        .on_press(|app: &mut NormieApp, tx: &mut Tx| {
            app.close_when_picker(Some(tx));
        });
    if is_compact {
        close_btn = close_btn
            .min_w(44.0)
            .min_h(44.0)
            .px(12.0)
            .child(text("Close").font(mono_style).color(palette.fg2));
    } else {
        close_btn = close_btn
            .px(8.0)
            .py(3.0)
            .child(text("Esc").font(mono_style).color(palette.fg2));
    }

    let header = row()
        .w_full()
        .center_y()
        .justify_between()
        .child(
            text(title)
                .key("when-picker-title")
                .font(title_style)
                .color(palette.fg),
        )
        .child(close_btn);

    let mut input = text_input(&state.when_picker.query, body_style)
        .key("when-picker-input")
        .label(title)
        .w_full()
        .px(12.0)
        .py(if is_compact { 12.0 } else { 10.0 })
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.line2)
        .color(palette.fg)
        .placeholder(
            format!("{title}: tomorrow 9, monday, in 2 hours…"),
            palette.fg3,
        )
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(|app: &mut NormieApp| &mut app.when_picker.query)
        .on_input_change(|app: &mut NormieApp, _tx| {
            app.when_picker.selected = 0;
            app.when_picker.now_ms = normie_core::current_epoch_ms();
        })
        .on_submit(|app: &mut NormieApp, tx: &mut Tx| {
            app.confirm_when_picker(Some(tx));
        })
        .on_input_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_when_picker_key(app, ev, tx, false)
        });
    if is_compact {
        input = input.min_h(44.0);
    } else {
        input = input.autofocus();
    }

    let mut list = col()
        .key("when-picker-list")
        .role("listbox")
        .label("Schedule choices")
        .w_full()
        .max_h(max_list_h)
        .min_h(0.0)
        .gap(2.0)
        .focusable(true)
        .scroll(ScrollSpec::default())
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_when_picker_key(app, ev, tx, true)
        });

    if is_compact {
        list = list.autofocus();
    }

    if choices.is_empty() {
        list = list.child(
            el().key("when-picker-empty")
                .w_full()
                .py(16.0)
                .center()
                .child(
                    text("Try “tomorrow 9”, “fri 2pm”, “dec 3” or “in 3 hours”")
                        .font(body_style)
                        .color(palette.fg3),
                ),
        );
    } else {
        for (i, choice) in choices.iter().enumerate() {
            let is_sel = i == selected;
            let at_ms = choice.at_ms;
            let mut item_row = row()
                .key(format!("when-picker-choice-{i}"))
                .role("button")
                .label(choice.label.clone())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .w_full()
                .px(12.0)
                .py(if is_compact { 10.0 } else { 8.0 })
                .radius(6.0)
                .center_y()
                .fill(if is_sel {
                    palette.sel
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                    app.pick_when_picker(at_ms, Some(tx));
                })
                .child(
                    text(&choice.label)
                        .font(if is_sel { bold_style } else { body_style })
                        .color(palette.fg)
                        .min_w(0.0)
                        .wrap(),
                );
            if is_compact {
                item_row = item_row.min_h(44.0);
            }
            list = list.child(item_row);
        }
    }

    let mut dialog = col()
        .key("when-picker-modal")
        .role("dialog")
        .label(title)
        .w_full()
        .max_h_full()
        .px(14.0)
        .py(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .modal_tx(true, |app: &mut NormieApp, tx: &mut Tx| {
            app.close_when_picker(Some(tx));
        })
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_when_picker_key(app, ev, tx, true)
        })
        .child(header)
        .child(input);
    if !is_narrow {
        dialog = dialog.max_w(480.0);
    }
    if show_send_later_note {
        dialog = dialog.child(
            text("Sends on next refresh or when Normie opens")
                .key("when-picker-send-later-note")
                .font(label_style)
                .color(palette.fg3)
                .w_full()
                .wrap(),
        );
    }
    let dialog = dialog.child(list);

    let mut backdrop = col()
        .key("when-picker-backdrop")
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
