//! Pure Rune `TextEdit` Composer overlay (Compose / Reply / Forward) and `Outbox` undo-send toast.

use crate::app::NormieApp;
use crate::ui::theme::ThemePalette;
use normie_core::domain::{
    Account, AccountId, Address, OutboxItem, OutboxState, OutgoingMessage, format_addresses,
    parse_addresses,
};
use normie_core::when::describe_when_ms;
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

/// Which Composer field should receive initial focus on open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ComposerFocus {
    #[default]
    To,
    Body,
}

/// Interactive pure-Rune `TextEdit` Composer state.
#[derive(Debug, Clone)]
pub struct ComposerState {
    pub title: String,
    pub account_id: AccountId,
    pub from: Address,
    pub identity_index: usize,
    pub to: TextEdit,
    pub cc: TextEdit,
    pub bcc: TextEdit,
    pub show_copies: bool,
    pub subject: TextEdit,
    pub body: TextEdit,
    pub in_reply_to: Option<String>,
    pub references: Option<Vec<String>>,
    pub remind_at: Option<i64>,
    pub remind_shown_at: i64,
    pub error: Option<String>,
    pub initial_focus: ComposerFocus,
}

/// Available `(account_id, Address)` identity pairs derived from configured [`Account`]s.
pub fn available_identities(accounts: &[Account]) -> Vec<(AccountId, Address)> {
    let mut out = Vec::new();
    for acct in accounts {
        if acct.identities.is_empty() {
            out.push((
                acct.id.clone(),
                Address {
                    name: None,
                    address: acct.email.clone(),
                },
            ));
        } else {
            for ident in &acct.identities {
                out.push((
                    acct.id.clone(),
                    Address {
                        name: ident.name.clone(),
                        address: ident.address.clone(),
                    },
                ));
            }
        }
    }
    out
}

impl ComposerState {
    /// Starts a blank Compose message using the first available [`Account`]/[`Identity`].
    pub fn new_blank(accounts: &[Account]) -> Self {
        let identities = available_identities(accounts);
        let (account_id, from) = identities.first().cloned().unwrap_or_else(|| {
            (
                String::new(),
                Address {
                    name: None,
                    address: String::new(),
                },
            )
        });
        Self {
            title: "New Message".to_string(),
            account_id,
            from,
            identity_index: 0,
            to: TextEdit::new(""),
            cc: TextEdit::new(""),
            bcc: TextEdit::new(""),
            show_copies: false,
            subject: TextEdit::new(""),
            body: TextEdit::new(""),
            in_reply_to: None,
            references: None,
            remind_at: None,
            remind_shown_at: current_epoch_ms(),
            error: None,
            initial_focus: ComposerFocus::To,
        }
    }

    /// Reopens a cancelled/failed [`OutgoingMessage`] from the `Outbox` inside the Composer.
    pub fn from_outgoing(msg: &OutgoingMessage, accounts: &[Account]) -> Self {
        let identities = available_identities(accounts);
        let identity_index = identities
            .iter()
            .position(|(aid, addr)| {
                aid == &msg.account_id && addr.address.eq_ignore_ascii_case(&msg.from.address)
            })
            .unwrap_or(0);
        let show_copies = !msg.cc.is_empty() || !msg.bcc.is_empty();
        Self {
            title: "New Message".to_string(),
            account_id: msg.account_id.clone(),
            from: msg.from.clone(),
            identity_index,
            to: TextEdit::new(format_addresses(&msg.to)),
            cc: TextEdit::new(format_addresses(&msg.cc)),
            bcc: TextEdit::new(format_addresses(&msg.bcc)),
            show_copies,
            subject: TextEdit::new(&msg.subject),
            body: TextEdit::new(&msg.body),
            in_reply_to: msg.in_reply_to.clone(),
            references: msg.references.clone(),
            remind_at: msg.remind_at,
            remind_shown_at: current_epoch_ms(),
            error: None,
            initial_focus: ComposerFocus::Body,
        }
    }

    /// Cycles to the next configured sending [`Identity`] when multiple exist.
    pub fn cycle_identity(&mut self, accounts: &[Account]) {
        let identities = available_identities(accounts);
        if identities.len() <= 1 {
            return;
        }
        let next = (self.identity_index + 1) % identities.len();
        self.identity_index = next;
        let (aid, addr) = identities[next].clone();
        self.account_id = aid;
        self.from = addr;
    }

    /// Validates all fields and builds an [`OutgoingMessage`] ready for the `Outbox`.
    pub fn to_outgoing(&self) -> Result<OutgoingMessage, String> {
        if self.account_id.trim().is_empty() || self.from.address.trim().is_empty() {
            return Err("Add an Account before sending.".to_string());
        }
        let to_parsed = parse_addresses(&self.to.text);
        let cc_parsed = parse_addresses(&self.cc.text);
        let bcc_parsed = parse_addresses(&self.bcc.text);
        let mut invalid = Vec::new();
        invalid.extend(to_parsed.invalid);
        invalid.extend(cc_parsed.invalid);
        invalid.extend(bcc_parsed.invalid);
        if !invalid.is_empty() {
            return Err(format!("Not an address: {}", invalid.join(", ")));
        }
        if to_parsed.addresses.is_empty()
            && cc_parsed.addresses.is_empty()
            && bcc_parsed.addresses.is_empty()
        {
            return Err("Add at least one recipient.".to_string());
        }
        Ok(OutgoingMessage {
            account_id: self.account_id.clone(),
            from: self.from.clone(),
            to: to_parsed.addresses,
            cc: cc_parsed.addresses,
            bcc: bcc_parsed.addresses,
            subject: self.subject.text.clone(),
            body: self.body.text.clone(),
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
            attachments: Vec::new(),
            remind_at: self.remind_at,
        })
    }
}

fn format_identity(from: &Address) -> String {
    if from.address.is_empty() {
        return "No Account".to_string();
    }
    match &from.name {
        Some(name) if !name.trim().is_empty() => format!("{} <{}>", name.trim(), from.address),
        _ => from.address.clone(),
    }
}

fn header_field_row(
    label: &'static str,
    palette: &ThemePalette,
    label_style: TextStyle,
    input: El,
) -> El {
    row()
        .w_full()
        .px(16.0)
        .py(6.0)
        .gap(12.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], palette.line)
        .child(text(label).font(label_style).color(palette.fg3).w(60.0))
        .child(input)
}

/// Returns whether `ev` is `Cmd+Shift+H` (open `Reminder` picker in Composer).
pub fn is_cmd_shift_h(ev: &KeyEvent) -> bool {
    let key_is_h = matches!(ev.key, Key::Command('h' | 'H'))
        || matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("h"));
    let has_cmd = ev.mods.cmd || matches!(ev.key, Key::Command(_));
    has_cmd && ev.mods.shift && !ev.mods.ctrl && !ev.mods.alt && key_is_h
}

fn handle_composer_preview_key(app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if app.when_picker.open {
        return false;
    }
    if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && ev.key == Key::Escape {
        app.close_composer(Some(tx));
        return true;
    }
    if ev.mods.cmd && ev.mods.shift && !ev.mods.ctrl && !ev.mods.alt && ev.key == Key::Enter {
        return app.open_composer_send_later(Some(tx));
    }
    if is_cmd_shift_h(ev) {
        return app.open_composer_reminder(Some(tx));
    }
    if ev.mods.cmd && !ev.mods.shift && !ev.mods.ctrl && !ev.mods.alt && ev.key == Key::Enter {
        app.send_composer(Some(tx));
        return true;
    }
    false
}

/// Renders the pure Rune `TextEdit` Composer modal overlay.
pub fn view(state: &NormieApp, composer: &ComposerState, palette: &ThemePalette) -> El {
    let base_size = f32::from(state.appearance.size);
    let title_style = TextStyle::new((base_size + 2.0).min(17.0), 600.0).family(Family::Sans);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 2.0).max(10.0), 500.0).family(Family::Mono);

    let identities_count = available_identities(&state.accounts).len();
    let from_text = format_identity(&composer.from);

    let header = row()
        .key("composer-header")
        .w_full()
        .h(44.0)
        .px(16.0)
        .center_y()
        .justify_between()
        .border_sides([0.0, 0.0, 1.0, 0.0], palette.line)
        .child(text(&composer.title).font(title_style).color(palette.fg))
        .child(
            el().key("composer-close-btn")
                .role("button")
                .label("Close Composer")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(palette.well)
                .on_press_tx(|app: &mut NormieApp, tx| {
                    app.close_composer(Some(tx));
                })
                .child(text("Esc").font(mono_style).color(palette.fg2)),
        );

    let mut from_control = el()
        .key("composer-from-btn")
        .grow(1.0)
        .py(4.0)
        .child(text(from_text).font(body_style).color(palette.fg));
    if identities_count > 1 {
        from_control = from_control
            .role("button")
            .label("Switch sending Identity")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .on_press(|app: &mut NormieApp| {
                let accounts = app.accounts.clone();
                if let Some(c) = app.composer.as_mut() {
                    c.cycle_identity(&accounts);
                }
            });
    }

    let mut to_input = text_input(&composer.to, body_style)
        .key("composer-to")
        .label("To")
        .grow(1.0)
        .py(4.0)
        .color(palette.fg)
        .placeholder("Recipients", palette.fg3)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(|app: &mut NormieApp| &mut app.composer_mut().to)
        .on_submit(|_app: &mut NormieApp, tx| {
            tx.focus("composer-subject", false);
        });
    if composer.initial_focus == ComposerFocus::To {
        to_input = to_input.autofocus();
    }

    let mut to_row_inner = row().grow(1.0).gap(8.0).center_y().child(to_input);
    if !composer.show_copies {
        to_row_inner = to_row_inner.child(
            el().key("composer-copies-btn")
                .role("button")
                .label("Cc Bcc")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(8.0)
                .py(3.0)
                .radius(4.0)
                .fill(palette.well)
                .on_press(|app: &mut NormieApp| {
                    if let Some(c) = app.composer.as_mut() {
                        c.show_copies = true;
                    }
                })
                .child(text("Cc Bcc").font(mono_style).color(palette.fg2)),
        );
    }

    let mut fields = col()
        .w_full()
        .child(header_field_row("From", palette, label_style, from_control))
        .child(header_field_row("To", palette, label_style, to_row_inner));

    if composer.show_copies {
        let cc_input = text_input(&composer.cc, body_style)
            .key("composer-cc")
            .label("Cc")
            .grow(1.0)
            .py(4.0)
            .color(palette.fg)
            .placeholder("Cc recipients", palette.fg3)
            .caret(palette.accent, palette.sel)
            .single_line()
            .on_edit(|app: &mut NormieApp| &mut app.composer_mut().cc)
            .on_submit(|_app: &mut NormieApp, tx| {
                tx.focus("composer-bcc", false);
            });
        let bcc_input = text_input(&composer.bcc, body_style)
            .key("composer-bcc")
            .label("Bcc")
            .grow(1.0)
            .py(4.0)
            .color(palette.fg)
            .placeholder("Bcc recipients", palette.fg3)
            .caret(palette.accent, palette.sel)
            .single_line()
            .on_edit(|app: &mut NormieApp| &mut app.composer_mut().bcc)
            .on_submit(|_app: &mut NormieApp, tx| {
                tx.focus("composer-subject", false);
            });
        fields = fields
            .child(header_field_row("Cc", palette, label_style, cc_input))
            .child(header_field_row("Bcc", palette, label_style, bcc_input));
    }

    let subject_input = text_input(&composer.subject, body_style)
        .key("composer-subject")
        .label("Subject")
        .grow(1.0)
        .py(4.0)
        .color(palette.fg)
        .placeholder("Subject", palette.fg3)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(|app: &mut NormieApp| &mut app.composer_mut().subject)
        .on_submit(|_app: &mut NormieApp, tx| {
            tx.focus("composer-body", false);
        });
    fields = fields.child(header_field_row(
        "Subject",
        palette,
        label_style,
        subject_input,
    ));

    let mut body_input = text_input(&composer.body, body_style)
        .key("composer-body")
        .label("Message body")
        .w_full()
        .min_h(220.0)
        .color(palette.fg)
        .placeholder("Write in Markdown", palette.fg3)
        .caret(palette.accent, palette.sel)
        .return_inserts_newline(true)
        .on_edit(|app: &mut NormieApp| &mut app.composer_mut().body)
        .on_submit(|app: &mut NormieApp, tx| {
            app.send_composer(Some(tx));
        });
    if composer.initial_focus == ComposerFocus::Body {
        body_input = body_input.autofocus();
    }

    let body_wrap = el()
        .key("composer-body-scroll")
        .w_full()
        .h(260.0)
        .px(16.0)
        .py(12.0)
        .scroll(ScrollSpec::default())
        .child(body_input);

    let status_el = if let Some(err) = &composer.error {
        text(err)
            .key("composer-error")
            .font(label_style)
            .color(Color {
                r: 0.94,
                g: 0.35,
                b: 0.35,
                a: 1.0,
            })
            .grow(1.0)
    } else {
        text("Markdown · ⌘↩ Send · ⌘⇧↩ Send later · ⌘⇧H Remind · Esc Close")
            .font(mono_style)
            .color(palette.fg3)
            .grow(1.0)
    };

    let footer = row()
        .key("composer-footer")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .center_y()
        .justify_between()
        .border_sides([1.0, 0.0, 0.0, 0.0], palette.line)
        .child(status_el)
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    el().key("composer-discard-btn")
                        .role("button")
                        .label("Discard")
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .px(12.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.line)
                        .on_press_tx(|app: &mut NormieApp, tx| {
                            app.close_composer(Some(tx));
                        })
                        .child(text("Discard").font(label_style).color(palette.fg2)),
                )
                .child(
                    el().key("composer-remind-btn")
                        .role("button")
                        .label("Remind Me…")
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .px(12.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.line)
                        .on_press_tx(|app: &mut NormieApp, tx| {
                            app.open_composer_reminder(Some(tx));
                        })
                        .child(text("Remind Me…").font(label_style).color(palette.fg2)),
                )
                .child(
                    el().key("composer-send-later-btn")
                        .role("button")
                        .label("Send Later…")
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .px(12.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.line)
                        .on_press_tx(|app: &mut NormieApp, tx| {
                            app.open_composer_send_later(Some(tx));
                        })
                        .child(text("Send Later…").font(label_style).color(palette.fg2)),
                )
                .child(
                    el().key("composer-send-btn")
                        .role("button")
                        .label("Send")
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .px(14.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(palette.accent)
                        .on_press_tx(|app: &mut NormieApp, tx| {
                            app.send_composer(Some(tx));
                        })
                        .child(text("Send").font(bold_style).color(palette.paper)),
                ),
        );

    let mut dialog = col()
        .key("composer-modal")
        .role("dialog")
        .label("Compose")
        .w(680.0)
        .radius(12.0)
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .modal_tx(true, |app: &mut NormieApp, tx| {
            app.close_composer(Some(tx));
        })
        .on_key_preview(handle_composer_preview_key)
        .child(header)
        .child(fields)
        .child(body_wrap);

    if let Some(remind_at) = composer.remind_at {
        let when_label = describe_when_ms(remind_at, composer.remind_shown_at, true);
        let reminder_line = row()
            .key("composer-reminder-line")
            .w_full()
            .px(16.0)
            .py(8.0)
            .gap(8.0)
            .center_y()
            .justify_between()
            .border_sides([1.0, 0.0, 0.0, 0.0], palette.line)
            .fill(palette.well)
            .child(
                text(format!(
                    "⏰ Back in the Inbox {when_label} if nobody replies"
                ))
                .font(label_style)
                .color(palette.fg2),
            )
            .child(
                el().key("composer-reminder-clear-btn")
                    .role("button")
                    .label("Remove the Reminder")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .px(6.0)
                    .py(2.0)
                    .radius(4.0)
                    .on_press(|app: &mut NormieApp| {
                        if let Some(c) = app.composer.as_mut() {
                            c.remind_at = None;
                        }
                        app.version = app.version.wrapping_add(1);
                    })
                    .child(text("×").font(bold_style).color(palette.fg3)),
            );
        dialog = dialog.child(reminder_line);
    }

    dialog = dialog.child(footer);

    el().key("composer-backdrop")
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

/// Renders the bottom `Outbox` undo-send toast/banner when messages are queued or failed.
pub fn outbox_toast_view(state: &NormieApp, palette: &ThemePalette) -> Option<El> {
    let item = state.outbox_items.first()?;
    let base_size = f32::from(state.appearance.size);
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 2.0).max(10.0), 500.0).family(Family::Mono);

    let summary = outbox_status_text(item, state.outbox_clock_ms);
    let item_id = item.id;

    let mut toast = row()
        .key("outbox-toast")
        .role("status")
        .label(summary.clone())
        .px(14.0)
        .py(9.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .child(text(summary).font(label_style).color(palette.fg));

    if item.state != OutboxState::Sending {
        toast = toast.child(
            el().key("outbox-undo-btn")
                .role("button")
                .label("Undo Send")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(10.0)
                .py(4.0)
                .radius(5.0)
                .fill(palette.sel)
                .border(1.0, palette.accent)
                .on_press_tx(move |app: &mut NormieApp, tx| {
                    app.undo_outbox_send(Some(item_id), Some(tx));
                })
                .child(text("Undo · ⌘Z").font(mono_style).color(palette.accent)),
        );
    }

    Some(
        el().key("outbox-toast-wrap")
            .pin(None, Some(20.0), Some(16.0), None)
            .child(toast),
    )
}

/// Computes the human-readable `Outbox` toast label for `item` at `now_ms`.
pub fn outbox_status_text(item: &OutboxItem, now_ms: i64) -> String {
    let target = item
        .message
        .to
        .first()
        .or_else(|| item.message.cc.first())
        .or_else(|| item.message.bcc.first())
        .map(|a| a.label())
        .unwrap_or("recipient");
    match item.state {
        OutboxState::Queued => {
            if item.send_at > now_ms {
                if item.send_at - now_ms > 60_000 {
                    let when = describe_when_ms(item.send_at, now_ms, true);
                    format!("Scheduled to {target} · {when}")
                } else {
                    let secs = ((item.send_at - now_ms + 999) / 1000).max(1);
                    format!("Sending to {target} in {secs}s…")
                }
            } else {
                format!("Sending to {target}…")
            }
        }
        OutboxState::Sending => format!("Sending to {target}…"),
        OutboxState::Failed => {
            let err = item.last_error.as_deref().unwrap_or("send failed");
            format!("Failed to send to {target}: {err}")
        }
    }
}
