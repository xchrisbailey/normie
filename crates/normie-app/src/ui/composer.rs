//! Pure Rune `TextEdit` Composer overlay (Compose / Reply / Forward) and `Outbox` undo-send toast.

use crate::app::NormieApp;
use crate::attachments::{MAX_ATTACHMENT_BYTES, format_attachment_size};
use crate::ui::theme::ThemePalette;
use normie_core::domain::{
    Account, AccountId, Address, AttachmentPayload, DraftContent, OutboxItem, OutboxState,
    OutgoingMessage, format_addresses, parse_addresses,
};
use normie_core::reply::{ReplyKind, ReplyPlan};
use rune::{
    Color, Cursor, El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row,
    text, text_input,
};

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
    pub draft_id: Option<i64>,
    pub dirty: bool,
    pub autosave_due_clock: Option<f64>,
    pub account_id: AccountId,
    pub from: Address,
    pub identity_index: usize,
    pub identity_picker_open: bool,
    pub to: TextEdit,
    pub cc: TextEdit,
    pub bcc: TextEdit,
    pub show_copies: bool,
    pub subject: TextEdit,
    pub body: TextEdit,
    pub in_reply_to: Option<String>,
    pub references: Option<Vec<String>>,
    pub attachments: Vec<AttachmentPayload>,
    pub drop_hover: bool,
    pub error: Option<String>,
    pub initial_focus: ComposerFocus,
}

/// Available `(account_id, Address)` identity pairs derived from configured [`Account`]s.
pub fn available_identities(accounts: &[Account]) -> Vec<(AccountId, Address)> {
    let mut out = Vec::new();
    for acct in accounts {
        for ident in acct.effective_identities() {
            out.push((acct.id.clone(), ident.to_address()));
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
            draft_id: None,
            dirty: false,
            autosave_due_clock: None,
            account_id,
            from,
            identity_index: 0,
            identity_picker_open: false,
            to: TextEdit::new(""),
            cc: TextEdit::new(""),
            bcc: TextEdit::new(""),
            show_copies: false,
            subject: TextEdit::new(""),
            body: TextEdit::new(""),
            in_reply_to: None,
            references: None,
            attachments: Vec::new(),
            drop_hover: false,
            error: None,
            initial_focus: ComposerFocus::To,
        }
    }

    /// Reopens a saved [`DraftContent`] from SQLite inside the Composer.
    pub fn from_draft(id: i64, draft: &DraftContent, accounts: &[Account]) -> Self {
        let identities = available_identities(accounts);
        let identity_index = draft
            .from
            .as_ref()
            .and_then(|from| {
                identities.iter().position(|(aid, addr)| {
                    aid == &draft.account_id && addr.address.eq_ignore_ascii_case(&from.address)
                })
            })
            .or_else(|| {
                identities
                    .iter()
                    .position(|(aid, _)| aid == &draft.account_id)
            })
            .unwrap_or(0);
        let from = draft
            .from
            .clone()
            .or_else(|| identities.get(identity_index).map(|(_, addr)| addr.clone()))
            .unwrap_or(Address {
                name: None,
                address: String::new(),
            });
        let show_copies = !draft.cc.trim().is_empty() || !draft.bcc.trim().is_empty();
        let initial_focus = if draft.to.trim().is_empty() {
            ComposerFocus::To
        } else {
            ComposerFocus::Body
        };
        Self {
            title: "Draft".to_string(),
            draft_id: Some(id),
            dirty: false,
            autosave_due_clock: None,
            account_id: draft.account_id.clone(),
            from,
            identity_index,
            identity_picker_open: false,
            to: TextEdit::new(&draft.to),
            cc: TextEdit::new(&draft.cc),
            bcc: TextEdit::new(&draft.bcc),
            show_copies,
            subject: TextEdit::new(&draft.subject),
            body: TextEdit::new(&draft.body),
            in_reply_to: draft.in_reply_to.clone(),
            references: draft.references.clone(),
            attachments: draft.attachments.clone(),
            drop_hover: false,
            error: None,
            initial_focus,
        }
    }

    /// Populates Composer state from a planned Reply, Reply All, or Forward.
    pub fn from_reply_plan(
        kind: ReplyKind,
        account: Option<&Account>,
        plan: ReplyPlan,
        accounts: &[Account],
    ) -> Self {
        let identities = available_identities(accounts);
        let default_pair = account
            .map(|acct| (acct.id.clone(), acct.default_identity_address()))
            .or_else(|| identities.first().cloned())
            .unwrap_or_else(|| {
                (
                    String::new(),
                    Address {
                        name: None,
                        address: String::new(),
                    },
                )
            });
        let account_id = default_pair.0;
        let from = plan.from.unwrap_or(default_pair.1);
        let identity_index = identities
            .iter()
            .position(|(aid, addr)| {
                aid == &account_id && addr.address.eq_ignore_ascii_case(&from.address)
            })
            .or_else(|| identities.iter().position(|(aid, _)| aid == &account_id))
            .unwrap_or(0);

        let title = match kind {
            ReplyKind::Reply => "Reply",
            ReplyKind::ReplyAll => "Reply All",
            ReplyKind::Forward => "Forward",
        }
        .to_string();

        let show_copies = !plan.cc.is_empty() || !plan.bcc.is_empty();
        let mut body = TextEdit::new(plan.body);
        body.anchor = 0;
        body.focus = 0;

        Self {
            title,
            draft_id: None,
            dirty: false,
            autosave_due_clock: None,
            account_id,
            from,
            identity_index,
            identity_picker_open: false,
            to: TextEdit::new(format_addresses(&plan.to)),
            cc: TextEdit::new(format_addresses(&plan.cc)),
            bcc: TextEdit::new(format_addresses(&plan.bcc)),
            show_copies,
            subject: TextEdit::new(plan.subject),
            body,
            in_reply_to: plan.in_reply_to,
            references: plan.references,
            attachments: plan.attachments,
            drop_hover: false,
            error: None,
            initial_focus: if kind == ReplyKind::Forward {
                ComposerFocus::To
            } else {
                ComposerFocus::Body
            },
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
            draft_id: None,
            dirty: false,
            autosave_due_clock: None,
            account_id: msg.account_id.clone(),
            from: msg.from.clone(),
            identity_index,
            identity_picker_open: false,
            to: TextEdit::new(format_addresses(&msg.to)),
            cc: TextEdit::new(format_addresses(&msg.cc)),
            bcc: TextEdit::new(format_addresses(&msg.bcc)),
            show_copies,
            subject: TextEdit::new(&msg.subject),
            body: TextEdit::new(&msg.body),
            in_reply_to: msg.in_reply_to.clone(),
            references: msg.references.clone(),
            attachments: msg.attachments.clone(),
            drop_hover: false,
            error: None,
            initial_focus: ComposerFocus::Body,
        }
    }

    /// Serializes current Composer edits into a [`DraftContent`] for SQLite persistence.
    pub fn to_draft_content(&self) -> DraftContent {
        DraftContent {
            account_id: self.account_id.clone(),
            from: (!self.from.address.trim().is_empty()).then(|| self.from.clone()),
            to: self.to.text.clone(),
            cc: self.cc.text.clone(),
            bcc: self.bcc.text.clone(),
            subject: self.subject.text.clone(),
            body: self.body.text.clone(),
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
            attachments: self.attachments.clone(),
        }
    }

    /// Selects a specific sending [`Identity`] index from [`available_identities`].
    pub fn select_identity(&mut self, index: usize, accounts: &[Account]) {
        let identities = available_identities(accounts);
        if let Some((aid, addr)) = identities.get(index) {
            self.identity_index = index;
            self.account_id = aid.clone();
            self.from = addr.clone();
        }
        self.identity_picker_open = false;
    }

    /// Cycles to the next configured sending [`Identity`] when multiple exist.
    pub fn cycle_identity(&mut self, accounts: &[Account]) {
        let identities = available_identities(accounts);
        if identities.len() <= 1 {
            return;
        }
        let next = (self.identity_index + 1) % identities.len();
        self.select_identity(next, accounts);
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
        let total_attachment_bytes: usize = self
            .attachments
            .iter()
            .map(|a| a.size_bytes.unwrap_or(0) as usize)
            .sum();
        if total_attachment_bytes > MAX_ATTACHMENT_BYTES {
            return Err(format!(
                "Attachments come to {}; the limit is 25 MB.",
                format_attachment_size(total_attachment_bytes as u64)
            ));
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
            attachments: self.attachments.clone(),
            remind_at: None,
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

fn handle_composer_preview_key(app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && ev.key == Key::Escape {
        if let Some(c) = app.composer.as_mut()
            && c.identity_picker_open
        {
            c.identity_picker_open = false;
            return true;
        }
        app.close_composer(Some(tx));
        return true;
    }
    if ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.shift && ev.key == Key::Enter {
        app.send_composer(Some(tx));
        return true;
    }
    if ev.mods.cmd && ev.mods.shift && !ev.mods.ctrl && !ev.mods.alt && ev.key == Key::Backspace {
        app.discard_composer(Some(tx));
        return true;
    }
    let is_attach = (ev.mods.cmd || matches!(ev.key, Key::Command(_)))
        && ev.mods.shift
        && !ev.mods.ctrl
        && !ev.mods.alt
        && (matches!(ev.key, Key::Command(c) if c.eq_ignore_ascii_case(&'a'))
            || matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("a")));
    if is_attach {
        app.pick_composer_attachments(Some(tx));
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

    let identities = available_identities(&state.accounts);
    let identities_count = identities.len();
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

    let mut from_control = el().key("composer-from-btn").grow(1.0).py(4.0).child(
        text(if identities_count > 1 {
            format!("{from_text} ▾")
        } else {
            from_text
        })
        .font(body_style)
        .color(palette.fg),
    );
    if identities_count > 1 {
        from_control = from_control
            .role("button")
            .label("Switch sending Identity")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .on_press(|app: &mut NormieApp| {
                if let Some(c) = app.composer.as_mut() {
                    c.identity_picker_open = !c.identity_picker_open;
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
        .on_input_change(|app: &mut NormieApp, tx| {
            app.mark_composer_dirty(Some(tx));
        })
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

    let mut fields =
        col()
            .w_full()
            .child(header_field_row("From", palette, label_style, from_control));

    if composer.identity_picker_open && identities_count > 1 {
        let mut picker = col()
            .key("composer-identity-picker")
            .w_full()
            .px(16.0)
            .py(6.0)
            .gap(4.0)
            .fill(palette.well)
            .border_sides([0.0, 0.0, 1.0, 0.0], palette.line);
        for (idx, (_, addr)) in identities.iter().enumerate() {
            let active = idx == composer.identity_index;
            let label = format_identity(addr);
            picker = picker.child(
                el().key(format!("composer-identity-option-{idx}"))
                    .role("button")
                    .label(label.clone())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .px(10.0)
                    .py(5.0)
                    .radius(5.0)
                    .fill(if active {
                        palette.sel
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press_tx(move |app: &mut NormieApp, tx| {
                        let accounts = app.accounts.clone();
                        if let Some(c) = app.composer.as_mut() {
                            c.select_identity(idx, &accounts);
                        }
                        app.mark_composer_dirty(Some(tx));
                    })
                    .child(
                        text(if active {
                            format!("✓ {label}")
                        } else {
                            label
                        })
                        .font(label_style)
                        .color(if active {
                            palette.fg
                        } else {
                            palette.fg2
                        }),
                    ),
            );
        }
        fields = fields.child(picker);
    }

    fields = fields.child(header_field_row("To", palette, label_style, to_row_inner));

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
            .on_input_change(|app: &mut NormieApp, tx| {
                app.mark_composer_dirty(Some(tx));
            })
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
            .on_input_change(|app: &mut NormieApp, tx| {
                app.mark_composer_dirty(Some(tx));
            })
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
        .on_input_change(|app: &mut NormieApp, tx| {
            app.mark_composer_dirty(Some(tx));
        })
        .on_submit(|_app: &mut NormieApp, tx| {
            tx.focus("composer-body", false);
        });
    fields = fields.child(header_field_row(
        "Subject",
        palette,
        label_style,
        subject_input,
    ));

    if !composer.attachments.is_empty() {
        let names = composer
            .attachments
            .iter()
            .map(|a| a.filename.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        fields = fields.child(header_field_row(
            "Files",
            palette,
            label_style,
            text(names)
                .key("composer-attachments")
                .font(mono_style)
                .color(palette.fg2)
                .grow(1.0),
        ));
    }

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
        .on_input_change(|app: &mut NormieApp, tx| {
            app.mark_composer_dirty(Some(tx));
        })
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

    let attachments_strip = if composer.attachments.is_empty() && !composer.drop_hover {
        None
    } else {
        let mut strip = row()
            .key("composer-attachments")
            .w_full()
            .px(16.0)
            .py(8.0)
            .gap(8.0)
            .wrap()
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], palette.line);
        for (idx, att) in composer.attachments.iter().enumerate() {
            let size_bytes = att
                .size_bytes
                .unwrap_or_else(|| ((att.content_base64.len() * 3) / 4) as u64);
            let size_label = format_attachment_size(size_bytes);
            strip = strip.child(
                row()
                    .key(format!("composer-attachment-{idx}"))
                    .px(8.0)
                    .py(4.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .fill(palette.well)
                    .border(1.0, palette.line)
                    .child(text(&att.filename).font(label_style).color(palette.fg))
                    .child(text(size_label).font(mono_style).color(palette.fg3))
                    .child(
                        el().key(format!("composer-attachment-remove-{idx}"))
                            .role("button")
                            .label(format!("Remove {}", att.filename))
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .px(4.0)
                            .py(1.0)
                            .radius(4.0)
                            .on_press_tx(move |app: &mut NormieApp, tx| {
                                app.remove_composer_attachment(idx, Some(tx));
                            })
                            .child(text("×").font(label_style).color(palette.fg2)),
                    ),
            );
        }
        if composer.drop_hover {
            strip = strip.child(
                text("Drop files to attach")
                    .key("composer-drop-hint")
                    .font(mono_style)
                    .color(palette.accent),
            );
        }
        Some(strip)
    };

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
        text("Markdown · ⌘↩ Send · ⌘⇧A Attach · Esc Draft")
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
                    el().key("composer-attach-btn")
                        .role("button")
                        .label("Attach")
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .px(10.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.line)
                        .on_press_tx(|app: &mut NormieApp, tx| {
                            app.pick_composer_attachments(Some(tx));
                        })
                        .child(text("Attach").font(label_style).color(palette.fg2)),
                )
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
                            app.discard_composer(Some(tx));
                        })
                        .child(text("Discard").font(label_style).color(palette.fg2)),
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

    let border_color = if composer.drop_hover {
        palette.accent
    } else {
        palette.line2
    };
    let mut dialog = col()
        .key("composer-modal")
        .role("dialog")
        .label("Compose")
        .w(680.0)
        .radius(12.0)
        .fill(palette.paper)
        .border(if composer.drop_hover { 2.0 } else { 1.0 }, border_color)
        .hit()
        .on_drop_hover(|app: &mut NormieApp, over, _| {
            if let Some(c) = app.composer.as_mut() {
                c.drop_hover = over;
            }
        })
        .on_drop_files(|app: &mut NormieApp, paths, tx| {
            app.attach_composer_paths(paths, Some(tx));
        })
        .modal_tx(true, |app: &mut NormieApp, tx| {
            app.close_composer(Some(tx));
        })
        .on_key_preview(handle_composer_preview_key)
        .child(header)
        .child(fields)
        .child(body_wrap);
    if let Some(strip) = attachments_strip {
        dialog = dialog.child(strip);
    }
    let dialog = dialog.child(footer);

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
                let secs = ((item.send_at - now_ms + 999) / 1000).max(1);
                format!("Sending to {target} in {secs}s…")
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
