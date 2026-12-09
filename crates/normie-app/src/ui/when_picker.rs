//! Shared natural-language `WhenPicker` modal overlay for `Snooze`, `Reminder`, and `Send Later`.

use crate::app::NormieApp;
use crate::ui::theme::ThemePalette;
use normie_core::when::{describe_when_ms, parse_when_ms, suggestions_ms};
use rune::{
    Color, Cursor, El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row,
    text, text_input,
};
use std::time::{SystemTime, UNIX_EPOCH};

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_700_000_000_000)
}

/// Target workflow for [`WhenPickerState`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WhenPickerMode {
    Snooze {
        thread_key: String,
    },
    #[default]
    SendLater,
    Reminder,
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
            WhenPickerMode::Reminder => "Remind me if no reply by",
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

/// Moves the `WhenPicker` highlight by `delta` within the current choices.
pub fn move_selection(app: &mut NormieApp, delta: isize) {
    let count = app.when_picker.choices(true).len();
    if count == 0 {
        app.when_picker.selected = 0;
        return;
    }
    let current = app.when_picker.selected.min(count - 1) as isize;
    app.when_picker.selected = (current + delta).clamp(0, (count - 1) as isize) as usize;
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
        Key::Enter if allow_enter => app.confirm_when_picker(Some(tx)),
        _ => false,
    }
}

/// Renders the shared `WhenPicker` modal overlay.
pub fn view(state: &NormieApp, palette: &ThemePalette) -> El {
    let base_size = f32::from(state.appearance.size);
    let title_style = TextStyle::new((base_size + 1.0).min(16.0), 600.0).family(Family::Sans);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 2.0).max(10.0), 500.0).family(Family::Mono);

    let title = state.when_picker.title();
    let choices = state.when_picker.choices(true);
    let selected = if choices.is_empty() {
        0
    } else {
        state.when_picker.selected.min(choices.len() - 1)
    };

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
        .child(
            el().key("when-picker-close-btn")
                .role("button")
                .label("Close")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(8.0)
                .py(3.0)
                .radius(4.0)
                .fill(palette.well)
                .on_press_tx(|app: &mut NormieApp, tx| {
                    app.close_when_picker(Some(tx));
                })
                .child(text("Esc").font(mono_style).color(palette.fg2)),
        );

    let input = text_input(&state.when_picker.query, body_style)
        .key("when-picker-input")
        .label(title)
        .w_full()
        .px(12.0)
        .py(10.0)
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
        .autofocus()
        .on_edit(|app: &mut NormieApp| &mut app.when_picker.query)
        .on_input_change(|app: &mut NormieApp, _tx| {
            app.when_picker.selected = 0;
            app.when_picker.now_ms = current_epoch_ms();
        })
        .on_submit(|app: &mut NormieApp, tx| {
            app.confirm_when_picker(Some(tx));
        })
        .on_input_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_when_picker_key(app, ev, tx, false)
        });

    let mut list = col()
        .key("when-picker-list")
        .role("listbox")
        .label("Schedule choices")
        .w_full()
        .max_h(300.0)
        .gap(2.0)
        .focusable(true)
        .scroll(ScrollSpec::default())
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_when_picker_key(app, ev, tx, true)
        });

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
            let item_row = row()
                .key(format!("when-picker-choice-{i}"))
                .role("button")
                .label(choice.label.clone())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(6.0)
                .center_y()
                .fill(if is_sel {
                    palette.sel
                } else {
                    Color::TRANSPARENT
                })
                .on_press_tx(move |app: &mut NormieApp, tx| {
                    app.pick_when_picker(at_ms, Some(tx));
                })
                .child(
                    text(&choice.label)
                        .font(if is_sel { bold_style } else { body_style })
                        .color(palette.fg),
                );
            list = list.child(item_row);
        }
    }

    let dialog = col()
        .key("when-picker-modal")
        .role("dialog")
        .label(title)
        .w(480.0)
        .px(14.0)
        .py(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .modal_tx(true, |app: &mut NormieApp, tx| {
            app.close_when_picker(Some(tx));
        })
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_when_picker_key(app, ev, tx, true)
        })
        .child(header)
        .child(input)
        .child(list);

    el().key("when-picker-backdrop")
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
