//! Pure Rune `TextEdit` Composer overlay (Compose / Reply / Forward), address chips with
//! SQLite-backed Contacts autocomplete, `;trigger` / picker Snippets, and `Outbox` undo-send toast.

use crate::app::NormieApp;
use crate::attachments::{MAX_ATTACHMENT_BYTES, format_attachment_size};
use crate::ui::inbox::{is_compact_viewport, is_wide_touch_viewport};
use crate::ui::palette::is_palette_toggle_key;
use crate::ui::theme::ThemePalette;
use normie_core::current_epoch_ms;
use normie_core::domain::{
    Account, AccountId, Address, AttachmentPayload, DraftContent, OutboxItem, OutboxState,
    OutgoingMessage, current_address_entry, format_addresses, parse_addresses,
};
use normie_core::reply::{ReplyKind, ReplyPlan};
use normie_core::snippets::{Snippet, filter_snippets, match_expand_at};
use normie_core::store::Store;
use normie_core::when::describe_when_ms;
use rune::{
    Color, Cursor, Cx, El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el,
    row, text, text_input,
};

/// Which Composer field should receive initial focus on open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ComposerFocus {
    #[default]
    To,
    Body,
}

/// Identifies one of the three recipient address fields in the Composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressFieldKind {
    To,
    Cc,
    Bcc,
}

impl AddressFieldKind {
    const fn input_key(self) -> &'static str {
        match self {
            Self::To => "composer-to",
            Self::Cc => "composer-cc",
            Self::Bcc => "composer-bcc",
        }
    }

    const fn chip_prefix(self) -> &'static str {
        match self {
            Self::To => "to",
            Self::Cc => "cc",
            Self::Bcc => "bcc",
        }
    }

    const fn next_focus_key(self) -> &'static str {
        match self {
            Self::To => "composer-subject",
            Self::Cc => "composer-bcc",
            Self::Bcc => "composer-subject",
        }
    }
}

/// Interactive address-chip + autocomplete state for To, Cc, or Bcc.
#[derive(Debug, Clone, Default)]
pub struct AddressFieldState {
    pub chips: Vec<Address>,
    pub input: TextEdit,
    pub suggestions: Vec<Address>,
    pub selected_suggestion: usize,
}

impl AddressFieldState {
    /// Creates an empty address field.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses a saved draft header string into committed address chips plus any partial remainder.
    pub fn from_text(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::new();
        }
        let parsed = parse_addresses(trimmed);
        if parsed.invalid.is_empty() && !parsed.addresses.is_empty() {
            return Self::from_addresses(&parsed.addresses);
        }
        let cur = current_address_entry(trimmed);
        let mut field = if cur.head.is_empty() {
            Self::new()
        } else {
            let head_parsed = parse_addresses(&cur.head);
            if head_parsed.invalid.is_empty() {
                Self::from_addresses(&head_parsed.addresses)
            } else {
                Self::new()
            }
        };
        if field.chips.is_empty() && !cur.head.is_empty() {
            field.input = TextEdit::new(trimmed);
        } else {
            field.input = TextEdit::new(&cur.entry);
        }
        field
    }

    /// Initializes an address field with pre-populated address chips.
    pub fn from_addresses(addrs: &[Address]) -> Self {
        let mut chips = Vec::new();
        for addr in addrs {
            if !addr.address.trim().is_empty()
                && !chips
                    .iter()
                    .any(|c: &Address| c.address.eq_ignore_ascii_case(&addr.address))
            {
                chips.push(addr.clone());
            }
        }
        Self {
            chips,
            input: TextEdit::new(""),
            suggestions: Vec::new(),
            selected_suggestion: 0,
        }
    }

    /// Inserts `addr` as a chip (deduplicating case-insensitively), clearing pending input & suggestions.
    pub fn add_chip(&mut self, addr: Address) -> bool {
        let trimmed = addr.address.trim();
        if trimmed.is_empty() {
            return false;
        }
        let already = self
            .chips
            .iter()
            .any(|c| c.address.eq_ignore_ascii_case(trimmed));
        self.input.clear();
        self.suggestions.clear();
        self.selected_suggestion = 0;
        if already {
            return false;
        }
        self.chips.push(Address {
            name: addr.name.filter(|n| !n.trim().is_empty()),
            address: trimmed.to_string(),
        });
        true
    }

    /// Removes the chip at `index`, returning it if present.
    pub fn remove_chip_at(&mut self, index: usize) -> Option<Address> {
        if index < self.chips.len() {
            Some(self.chips.remove(index))
        } else {
            None
        }
    }

    /// Removes the last chip (used on `Backspace` when `input` is empty).
    pub fn remove_last_chip(&mut self) -> Option<Address> {
        self.chips.pop()
    }

    /// Commits any completed `,` or `;`-separated addresses in `input` into chips,
    /// leaving any trailing partial entry in `input`.
    pub fn commit_separators(&mut self) -> bool {
        let cur = current_address_entry(&self.input.text);
        if cur.head.is_empty() {
            return false;
        }
        let parsed = parse_addresses(&cur.head);
        if !parsed.invalid.is_empty() || parsed.addresses.is_empty() {
            return false;
        }
        for addr in parsed.addresses {
            let already = self
                .chips
                .iter()
                .any(|c| c.address.eq_ignore_ascii_case(&addr.address));
            if !already {
                self.chips.push(addr);
            }
        }
        self.input.replace_text(cur.entry);
        self.suggestions.clear();
        self.selected_suggestion = 0;
        true
    }

    /// Commits `input` into chip(s) when all typed entries parse cleanly as valid addresses.
    pub fn commit_input_if_valid(&mut self) -> bool {
        if self.input.text.trim().is_empty() {
            return false;
        }
        let parsed = parse_addresses(&self.input.text);
        if parsed.addresses.is_empty() || !parsed.invalid.is_empty() {
            return false;
        }
        for addr in parsed.addresses {
            self.add_chip(addr);
        }
        self.input.clear();
        self.suggestions.clear();
        self.selected_suggestion = 0;
        true
    }

    /// Moves the autocomplete dropdown selection by `delta`.
    pub fn move_suggestion(&mut self, delta: isize) {
        if self.suggestions.is_empty() {
            self.selected_suggestion = 0;
            return;
        }
        let max = (self.suggestions.len() - 1) as isize;
        let next = (self.selected_suggestion as isize + delta).clamp(0, max) as usize;
        self.selected_suggestion = next;
    }

    /// Picks the highlighted autocomplete suggestion and inserts it as a chip.
    pub fn pick_selected_suggestion(&mut self) -> bool {
        let idx = self
            .selected_suggestion
            .min(self.suggestions.len().saturating_sub(1));
        let Some(chosen) = self.suggestions.get(idx).cloned() else {
            return false;
        };
        self.add_chip(chosen);
        true
    }

    /// Dismisses any open autocomplete suggestions.
    pub fn dismiss_suggestions(&mut self) -> bool {
        if self.suggestions.is_empty() {
            return false;
        }
        self.suggestions.clear();
        self.selected_suggestion = 0;
        true
    }

    /// Refreshes SQLite contact suggestions for the active trailing entry in `input`.
    pub fn update_suggestions(&mut self, store: &Store, now_ms: i64) {
        let query = current_address_entry(&self.input.text).entry;
        if query.is_empty() || query.contains('<') {
            self.suggestions.clear();
            self.selected_suggestion = 0;
            return;
        }
        let matches = store
            .search_contacts(&query, 12, now_ms)
            .unwrap_or_default();
        let mut filtered: Vec<Address> = matches
            .into_iter()
            .filter(|cand| {
                !self
                    .chips
                    .iter()
                    .any(|c| c.address.eq_ignore_ascii_case(&cand.address))
            })
            .take(6)
            .collect();
        if filtered.len() == 1 && filtered[0].address.eq_ignore_ascii_case(&query) {
            filtered.clear();
        }
        self.suggestions = filtered;
        self.selected_suggestion = 0;
    }

    /// Collects committed chips plus any valid addresses typed in `input`.
    pub fn all_addresses(&self) -> Result<Vec<Address>, String> {
        let mut out = self.chips.clone();
        if !self.input.text.trim().is_empty() {
            let parsed = parse_addresses(&self.input.text);
            if !parsed.invalid.is_empty() {
                return Err(parsed.invalid.join(", "));
            }
            for addr in parsed.addresses {
                if !out
                    .iter()
                    .any(|c| c.address.eq_ignore_ascii_case(&addr.address))
                {
                    out.push(addr);
                }
            }
        }
        Ok(out)
    }

    /// Formats chips and any valid/pending input text as a comma-separated string.
    pub fn formatted(&self) -> String {
        match self.all_addresses() {
            Ok(list) => format_addresses(&list),
            Err(_) => {
                let head = format_addresses(&self.chips);
                let tail = self.input.text.trim();
                if head.is_empty() {
                    tail.to_string()
                } else if tail.is_empty() {
                    head
                } else {
                    format!("{head}, {tail}")
                }
            }
        }
    }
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
    pub to: AddressFieldState,
    pub cc: AddressFieldState,
    pub bcc: AddressFieldState,
    pub active_address_field: Option<AddressFieldKind>,
    pub show_copies: bool,
    pub subject: TextEdit,
    pub body: TextEdit,
    pub snippet_picker_open: bool,
    pub snippet_query: TextEdit,
    pub snippet_selected: usize,
    pub in_reply_to: Option<String>,
    pub references: Option<Vec<String>>,
    pub attachments: Vec<AttachmentPayload>,
    pub remind_at: Option<i64>,
    pub remind_shown_at: i64,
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
            to: AddressFieldState::new(),
            cc: AddressFieldState::new(),
            bcc: AddressFieldState::new(),
            active_address_field: Some(AddressFieldKind::To),
            show_copies: false,
            subject: TextEdit::new(""),
            body: TextEdit::new(""),
            snippet_picker_open: false,
            snippet_query: TextEdit::new(""),
            snippet_selected: 0,
            in_reply_to: None,
            references: None,
            attachments: Vec::new(),
            remind_at: None,
            remind_shown_at: current_epoch_ms(),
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
        let active_address_field = if initial_focus == ComposerFocus::To {
            Some(AddressFieldKind::To)
        } else {
            None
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
            to: AddressFieldState::from_text(&draft.to),
            cc: AddressFieldState::from_text(&draft.cc),
            bcc: AddressFieldState::from_text(&draft.bcc),
            active_address_field,
            show_copies,
            subject: TextEdit::new(&draft.subject),
            body: TextEdit::new(&draft.body),
            snippet_picker_open: false,
            snippet_query: TextEdit::new(""),
            snippet_selected: 0,
            in_reply_to: draft.in_reply_to.clone(),
            references: draft.references.clone(),
            attachments: draft.attachments.clone(),
            remind_at: None,
            remind_shown_at: current_epoch_ms(),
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
            to: AddressFieldState::from_addresses(&plan.to),
            cc: AddressFieldState::from_addresses(&plan.cc),
            bcc: AddressFieldState::from_addresses(&plan.bcc),
            active_address_field: if kind == ReplyKind::Forward {
                Some(AddressFieldKind::To)
            } else {
                None
            },
            show_copies,
            subject: TextEdit::new(plan.subject),
            body,
            snippet_picker_open: false,
            snippet_query: TextEdit::new(""),
            snippet_selected: 0,
            in_reply_to: plan.in_reply_to,
            references: plan.references,
            attachments: plan.attachments,
            remind_at: None,
            remind_shown_at: current_epoch_ms(),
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
            to: AddressFieldState::from_addresses(&msg.to),
            cc: AddressFieldState::from_addresses(&msg.cc),
            bcc: AddressFieldState::from_addresses(&msg.bcc),
            active_address_field: None,
            show_copies,
            subject: TextEdit::new(&msg.subject),
            body: TextEdit::new(&msg.body),
            snippet_picker_open: false,
            snippet_query: TextEdit::new(""),
            snippet_selected: 0,
            in_reply_to: msg.in_reply_to.clone(),
            references: msg.references.clone(),
            attachments: msg.attachments.clone(),
            remind_at: msg.remind_at,
            remind_shown_at: current_epoch_ms(),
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
            to: self.to.formatted(),
            cc: self.cc.formatted(),
            bcc: self.bcc.formatted(),
            subject: self.subject.text.clone(),
            body: self.body.text.clone(),
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
            attachments: self.attachments.clone(),
        }
    }

    /// Returns an immutable reference to the requested [`AddressFieldState`].
    pub fn address_field(&self, kind: AddressFieldKind) -> &AddressFieldState {
        match kind {
            AddressFieldKind::To => &self.to,
            AddressFieldKind::Cc => &self.cc,
            AddressFieldKind::Bcc => &self.bcc,
        }
    }

    /// Returns a mutable reference to the requested [`AddressFieldState`].
    pub fn address_field_mut(&mut self, kind: AddressFieldKind) -> &mut AddressFieldState {
        match kind {
            AddressFieldKind::To => &mut self.to,
            AddressFieldKind::Cc => &mut self.cc,
            AddressFieldKind::Bcc => &mut self.bcc,
        }
    }

    /// Dismisses open contact suggestions on the active address field (if any).
    pub fn dismiss_active_suggestions(&mut self) -> bool {
        let Some(kind) = self.active_address_field else {
            return false;
        };
        self.address_field_mut(kind).dismiss_suggestions()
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
        let mut invalid = Vec::new();
        let to = match self.to.all_addresses() {
            Ok(list) => list,
            Err(bad) => {
                invalid.push(bad);
                Vec::new()
            }
        };
        let cc = match self.cc.all_addresses() {
            Ok(list) => list,
            Err(bad) => {
                invalid.push(bad);
                Vec::new()
            }
        };
        let bcc = match self.bcc.all_addresses() {
            Ok(list) => list,
            Err(bad) => {
                invalid.push(bad);
                Vec::new()
            }
        };
        if !invalid.is_empty() {
            return Err(format!("Not an address: {}", invalid.join(", ")));
        }
        if to.is_empty() && cc.is_empty() && bcc.is_empty() {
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
            to,
            cc,
            bcc,
            subject: self.subject.text.clone(),
            body: self.body.text.clone(),
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
            attachments: self.attachments.clone(),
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
    is_compact: bool,
    palette: &ThemePalette,
    label_style: TextStyle,
    input: El,
) -> El {
    let mut r = row()
        .w_full()
        .px(if is_compact { 12.0 } else { 20.0 })
        .py(if is_compact { 2.0 } else { 7.0 })
        .gap(if is_compact { 8.0 } else { 10.0 })
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], palette.line);
    if is_compact {
        r = r.min_h(44.0);
    }
    r.child(
        text(label)
            .font(label_style)
            .color(palette.fg3)
            .w(if is_compact { 48.0 } else { 56.0 }),
    )
    .child(input)
}

/// Returns whether `ev` is `Cmd+Shift+H` (open `Reminder` picker in Composer).
pub fn is_cmd_shift_h(ev: &KeyEvent) -> bool {
    let key_is_h = matches!(ev.key, Key::Command('h' | 'H'))
        || matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("h"));
    let has_cmd = ev.mods.cmd || matches!(ev.key, Key::Command(_));
    has_cmd && ev.mods.shift && !ev.mods.ctrl && !ev.mods.alt && key_is_h
}

fn handle_address_input_key(
    app: &mut NormieApp,
    kind: AddressFieldKind,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    let Some(c) = app.composer.as_mut() else {
        return false;
    };
    let field = c.address_field_mut(kind);
    if !field.suggestions.is_empty() {
        match &ev.key {
            Key::Down => {
                field.move_suggestion(1);
                app.version = app.version.wrapping_add(1);
                return true;
            }
            Key::Up => {
                field.move_suggestion(-1);
                app.version = app.version.wrapping_add(1);
                return true;
            }
            Key::Enter | Key::Tab
                if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.shift =>
            {
                if field.pick_selected_suggestion() {
                    app.mark_composer_dirty(Some(tx));
                    tx.focus(kind.input_key(), false);
                    return true;
                }
            }
            Key::Escape if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt => {
                field.dismiss_suggestions();
                app.version = app.version.wrapping_add(1);
                return true;
            }
            _ => {}
        }
        return false;
    }

    match &ev.key {
        Key::Backspace
            if !ev.mods.cmd
                && !ev.mods.ctrl
                && !ev.mods.alt
                && !ev.mods.shift
                && field.input.text.is_empty() =>
        {
            if field.remove_last_chip().is_some() {
                app.mark_composer_dirty(Some(tx));
                return true;
            }
            false
        }
        Key::Enter | Key::Tab
            if !ev.mods.cmd
                && !ev.mods.ctrl
                && !ev.mods.alt
                && !ev.mods.shift
                && !field.input.text.trim().is_empty() =>
        {
            if field.commit_input_if_valid() {
                app.mark_composer_dirty(Some(tx));
                tx.focus(kind.input_key(), false);
                return true;
            }
            false
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn address_field_control(
    state: &NormieApp,
    composer: &ComposerState,
    kind: AddressFieldKind,
    label: &'static str,
    placeholder: &'static str,
    autofocus: bool,
    is_compact: bool,
    palette: &ThemePalette,
    body_style: TextStyle,
    label_style: TextStyle,
) -> El {
    let field = composer.address_field(kind);
    let prefix = kind.chip_prefix();

    let mut chips_and_input = row().grow(1.0).min_w(0.0).flex_wrap().gap(6.0).center_y();
    for (idx, chip) in field.chips.iter().enumerate() {
        let chip_label = chip.label().to_string();
        let mut remove_btn = el()
            .key(format!("composer-{prefix}-chip-remove-{idx}"))
            .role("button")
            .label(format!("Remove {}", chip.address))
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(if is_compact { 6.0 } else { 2.0 })
            .center()
            .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                if let Some(c) = app.composer.as_mut() {
                    c.address_field_mut(kind).remove_chip_at(idx);
                }
                app.mark_composer_dirty(Some(tx));
                tx.focus(kind.input_key(), false);
            })
            .child(text("×").font(label_style).color(palette.fg3));
        if is_compact {
            remove_btn = remove_btn.min_h(32.0).min_w(28.0);
        }
        chips_and_input = chips_and_input.child(
            row()
                .key(format!("composer-{prefix}-chip-{idx}"))
                .px(8.0)
                .py(2.0)
                .gap(5.0)
                .radius(5.0)
                .center_y()
                .fill(palette.well)
                .border(1.0, palette.line2)
                .child(text(chip_label).font(label_style).color(palette.fg))
                .child(remove_btn),
        );
    }

    let mut input_el = text_input(&field.input, body_style)
        .key(kind.input_key())
        .label(label)
        .min_w(if is_compact { 88.0 } else { 140.0 })
        .grow(1.0)
        .py(if is_compact { 8.0 } else { 4.0 })
        .color(palette.fg)
        .placeholder(
            if field.chips.is_empty() {
                placeholder
            } else {
                ""
            },
            palette.fg3,
        )
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(move |app: &mut NormieApp| &mut app.composer_mut().address_field_mut(kind).input)
        .on_focus_change(move |app: &mut NormieApp, focused, _tx| {
            let now_ms = current_epoch_ms();
            let store = app.store.clone();
            if let Some(c) = app.composer.as_mut()
                && focused
            {
                c.active_address_field = Some(kind);
                c.address_field_mut(kind).update_suggestions(&store, now_ms);
            }
        })
        .on_input_change(move |app: &mut NormieApp, tx: &mut Tx| {
            let now_ms = current_epoch_ms();
            let store = app.store.clone();
            if let Some(c) = app.composer.as_mut() {
                c.active_address_field = Some(kind);
                let f = c.address_field_mut(kind);
                f.commit_separators();
                f.update_suggestions(&store, now_ms);
            }
            app.mark_composer_dirty(Some(tx));
        })
        .on_input_key(move |app: &mut NormieApp, ev, tx| {
            handle_address_input_key(app, kind, ev, tx)
        })
        .on_submit(move |app: &mut NormieApp, tx: &mut Tx| {
            if let Some(c) = app.composer.as_mut()
                && !c.address_field_mut(kind).suggestions.is_empty()
                && c.address_field_mut(kind).pick_selected_suggestion()
            {
                app.mark_composer_dirty(Some(tx));
                tx.focus(kind.input_key(), false);
                return;
            }
            if kind == AddressFieldKind::To
                && let Some(c) = app.composer.as_ref()
                && c.show_copies
            {
                tx.focus("composer-cc", false);
                return;
            }
            tx.focus(kind.next_focus_key(), false);
        });

    if autofocus {
        input_el = input_el.autofocus();
    }
    let _ = state;
    chips_and_input.child(input_el)
}

fn suggestions_dropdown(
    composer: &ComposerState,
    kind: AddressFieldKind,
    is_compact: bool,
    palette: &ThemePalette,
    body_style: TextStyle,
    note_style: TextStyle,
) -> Option<El> {
    if composer.active_address_field != Some(kind) {
        return None;
    }
    let field = composer.address_field(kind);
    if field.suggestions.is_empty() {
        return None;
    }
    let selected = field
        .selected_suggestion
        .min(field.suggestions.len().saturating_sub(1));
    let mut list = col()
        .key("composer-suggestions")
        .role("listbox")
        .label("Contact suggestions")
        .w_full()
        .px(if is_compact { 12.0 } else { 20.0 })
        .py(4.0)
        .gap(2.0)
        .fill(palette.well)
        .border_sides([0.0, 0.0, 1.0, 0.0], palette.line);

    for (idx, addr) in field.suggestions.iter().enumerate() {
        let is_sel = idx == selected;
        let chosen = addr.clone();
        let mut item = row()
            .key(format!("composer-suggestion-{idx}"))
            .role("option")
            .label(format_addresses(std::slice::from_ref(addr)))
            .w_full()
            .px(10.0)
            .py(6.0)
            .gap(8.0)
            .radius(5.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .fill(if is_sel {
                palette.sel
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                if let Some(c) = app.composer.as_mut() {
                    c.address_field_mut(kind).add_chip(chosen.clone());
                }
                app.mark_composer_dirty(Some(tx));
                tx.focus(kind.input_key(), false);
            });
        if is_compact {
            item = item.min_h(44.0);
        }
        if let Some(name) = addr.name.as_deref().filter(|n| !n.trim().is_empty()) {
            item = item
                .child(text(name).font(body_style).color(palette.fg))
                .child(text(&addr.address).font(note_style).color(palette.fg3));
        } else {
            item = item.child(text(&addr.address).font(body_style).color(palette.fg));
        }
        list = list.child(item);
    }

    Some(list)
}

fn filtered_composer_snippets<'a>(
    snippets: &'a [Snippet],
    composer: &ComposerState,
) -> Vec<&'a Snippet> {
    filter_snippets(snippets, &composer.snippet_query.text)
}

fn snippet_picker_view(
    state: &NormieApp,
    composer: &ComposerState,
    is_compact: bool,
    palette: &ThemePalette,
    body_style: TextStyle,
    label_style: TextStyle,
    mono_style: TextStyle,
) -> El {
    let matches = filtered_composer_snippets(&state.snippets, composer);
    let selected = if matches.is_empty() {
        0
    } else {
        composer.snippet_selected.min(matches.len() - 1)
    };

    let search = text_input(&composer.snippet_query, body_style)
        .key("composer-snippet-search")
        .label("Filter snippets")
        .w_full()
        .px(10.0)
        .py(6.0)
        .radius(6.0)
        .fill(palette.well)
        .border(1.0, palette.line2)
        .color(palette.fg)
        .placeholder("Search snippets by name or ;trigger", palette.fg3)
        .caret(palette.accent, palette.sel)
        .single_line()
        .autofocus()
        .on_edit(|app: &mut NormieApp| &mut app.composer_mut().snippet_query)
        .on_input_change(|app: &mut NormieApp, _tx| {
            if let Some(c) = app.composer.as_mut() {
                c.snippet_selected = 0;
            }
        })
        .on_input_key(|app: &mut NormieApp, ev, tx| {
            let count = app
                .composer
                .as_ref()
                .map(|c| filtered_composer_snippets(&app.snippets, c).len())
                .unwrap_or(0);
            match &ev.key {
                Key::Down => {
                    if let Some(c) = app.composer.as_mut()
                        && count > 0
                    {
                        c.snippet_selected = (c.snippet_selected + 1).min(count - 1);
                    }
                    true
                }
                Key::Up => {
                    if let Some(c) = app.composer.as_mut() {
                        c.snippet_selected = c.snippet_selected.saturating_sub(1);
                    }
                    true
                }
                Key::Escape => {
                    if let Some(c) = app.composer.as_mut() {
                        c.snippet_picker_open = false;
                    }
                    tx.focus("composer-body", false);
                    true
                }
                _ => false,
            }
        })
        .on_submit(|app: &mut NormieApp, tx: &mut Tx| {
            let trigger = app.composer.as_ref().and_then(|c| {
                let items = filtered_composer_snippets(&app.snippets, c);
                items
                    .get(c.snippet_selected.min(items.len().saturating_sub(1)))
                    .map(|s| s.trigger.clone())
            });
            if let Some(trig) = trigger {
                app.insert_snippet_by_trigger(&trig, Some(tx));
            }
        });

    let mut list = col()
        .w_full()
        .max_h(160.0)
        .gap(2.0)
        .scroll(ScrollSpec::default());
    if matches.is_empty() {
        list = list.child(
            el().key("composer-snippet-empty")
                .w_full()
                .py(10.0)
                .center()
                .child(
                    text("No snippets configured (add in Settings → Mail or snippets.json)")
                        .font(label_style)
                        .color(palette.fg3),
                ),
        );
    } else {
        for (idx, s) in matches.iter().enumerate() {
            let is_sel = idx == selected;
            let trig = s.trigger.clone();
            let mut item = row()
                .key(format!("composer-snippet-item-{trig}"))
                .role("option")
                .label(format!("{} ;{}", s.name, s.trigger))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .w_full()
                .px(10.0)
                .py(6.0)
                .radius(5.0)
                .justify_between()
                .center_y()
                .fill(if is_sel {
                    palette.sel
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                    app.insert_snippet_by_trigger(&trig, Some(tx));
                })
                .child(text(&s.name).font(label_style).color(palette.fg))
                .child(
                    text(format!(";{}", s.trigger))
                        .font(mono_style)
                        .color(palette.fg3),
                );
            if is_compact {
                item = item.min_h(44.0);
            }
            list = list.child(item);
        }
    }

    col()
        .key("composer-snippet-picker")
        .w_full()
        .px(if is_compact { 12.0 } else { 20.0 })
        .py(10.0)
        .gap(8.0)
        .fill(palette.well)
        .border_sides([1.0, 0.0, 0.0, 0.0], palette.line)
        .child(search)
        .child(list)
}

fn handle_composer_preview_key(app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if app.when_picker.open {
        return false;
    }
    if app.palette.open {
        return false;
    }
    if is_palette_toggle_key(app, ev) {
        app.toggle_palette(Some(tx));
        return true;
    }
    if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && ev.key == Key::Escape {
        if let Some(c) = app.composer.as_mut() {
            if c.snippet_picker_open {
                c.snippet_picker_open = false;
                tx.focus("composer-body", false);
                return true;
            }
            if c.identity_picker_open {
                c.identity_picker_open = false;
                return true;
            }
            if c.dismiss_active_suggestions() {
                app.version = app.version.wrapping_add(1);
                return true;
            }
        }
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
pub fn view(
    state: &NormieApp,
    cx: &Cx<NormieApp>,
    composer: &ComposerState,
    palette: &ThemePalette,
) -> El {
    let base_size = f32::from(state.appearance.size);
    let title_style = TextStyle::new((base_size + 2.0).min(17.0), 600.0).family(Family::Sans);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Sans);
    let note_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 2.0).max(10.0), 500.0).family(Family::Mono);

    let is_compact = is_compact_viewport(cx);
    let [safe_top, safe_right, safe_bottom, safe_left] = cx.safe_area();
    let bottom_pad = safe_bottom.max(cx.keyboard_inset());
    let row_px = if is_compact { 12.0 } else { 20.0 };

    let identities = available_identities(&state.accounts);
    let identities_count = identities.len();
    let from_text = format_identity(&composer.from);

    let header = if is_compact {
        row()
            .key("composer-header")
            .w_full()
            .min_h(52.0)
            .px(row_px)
            .py(4.0)
            .gap(8.0)
            .center_y()
            .justify_between()
            .border_sides([0.0, 0.0, 1.0, 0.0], palette.line)
            .child(
                el().key("composer-close-btn")
                    .role("button")
                    .label("Cancel")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .min_h(44.0)
                    .min_w(44.0)
                    .px(10.0)
                    .center()
                    .radius(6.0)
                    .fill(palette.well)
                    .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                        app.close_composer(Some(tx));
                    })
                    .child(text("Cancel").font(label_style).color(palette.fg2)),
            )
            .child(
                text(&composer.title)
                    .font(title_style)
                    .color(palette.fg)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(
                el().key("composer-send-btn")
                    .role("button")
                    .label("Send")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .min_h(44.0)
                    .min_w(56.0)
                    .px(14.0)
                    .center()
                    .radius(6.0)
                    .fill(palette.accent)
                    .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                        app.send_composer(Some(tx));
                    })
                    .child(text("Send").font(bold_style).color(palette.accent_fg)),
            )
    } else {
        row()
            .key("composer-header")
            .w_full()
            .h(44.0)
            .px(20.0)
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
                    .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                        app.close_composer(Some(tx));
                    })
                    .child(text("Esc").font(mono_style).color(palette.fg2)),
            )
    };

    let mut from_control = row()
        .key("composer-from-btn")
        .grow(1.0)
        .min_w(0.0)
        .py(4.0)
        .center_y()
        .child(
            text(if identities_count > 1 {
                format!("{from_text} ▾")
            } else {
                from_text
            })
            .font(body_style)
            .color(palette.fg)
            .min_w(0.0)
            .truncate(),
        );
    if is_compact {
        from_control = from_control.min_h(44.0);
    }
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

    let to_input = address_field_control(
        state,
        composer,
        AddressFieldKind::To,
        "To",
        "Recipients",
        composer.initial_focus == ComposerFocus::To,
        is_compact,
        palette,
        body_style,
        label_style,
    );

    let mut to_row_inner = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(to_input);
    if !composer.show_copies {
        let mut copies_btn = el()
            .key("composer-copies-btn")
            .role("button")
            .label("Cc Bcc")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(8.0)
            .py(3.0)
            .radius(4.0)
            .center()
            .fill(palette.well)
            .on_press(|app: &mut NormieApp| {
                if let Some(c) = app.composer.as_mut() {
                    c.show_copies = true;
                }
            })
            .child(text("Cc Bcc").font(mono_style).color(palette.fg2));
        if is_compact {
            copies_btn = copies_btn.min_h(44.0).min_w(44.0);
        }
        to_row_inner = to_row_inner.child(copies_btn);
    }

    let mut fields = col().w_full().child(header_field_row(
        "From",
        is_compact,
        palette,
        label_style,
        from_control,
    ));

    if composer.identity_picker_open && identities_count > 1 {
        let mut picker = col()
            .key("composer-identity-picker")
            .w_full()
            .px(row_px)
            .py(6.0)
            .gap(4.0)
            .fill(palette.well)
            .border_sides([0.0, 0.0, 1.0, 0.0], palette.line);
        for (idx, (_, addr)) in identities.iter().enumerate() {
            let active = idx == composer.identity_index;
            let label = format_identity(addr);
            let mut opt = row()
                .key(format!("composer-identity-option-{idx}"))
                .role("button")
                .label(label.clone())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .w_full()
                .px(10.0)
                .py(5.0)
                .center_y()
                .radius(5.0)
                .fill(if active {
                    palette.sel
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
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
                    .color(if active { palette.fg } else { palette.fg2 }),
                );
            if is_compact {
                opt = opt.min_h(44.0);
            }
            picker = picker.child(opt);
        }
        fields = fields.child(picker);
    }

    fields = fields.child(header_field_row(
        "To",
        is_compact,
        palette,
        label_style,
        to_row_inner,
    ));
    if let Some(drop) = suggestions_dropdown(
        composer,
        AddressFieldKind::To,
        is_compact,
        palette,
        body_style,
        note_style,
    ) {
        fields = fields.child(drop);
    }

    if composer.show_copies {
        let cc_input = address_field_control(
            state,
            composer,
            AddressFieldKind::Cc,
            "Cc",
            "Cc recipients",
            false,
            is_compact,
            palette,
            body_style,
            label_style,
        );
        fields = fields.child(header_field_row(
            "Cc",
            is_compact,
            palette,
            label_style,
            cc_input,
        ));
        if let Some(drop) = suggestions_dropdown(
            composer,
            AddressFieldKind::Cc,
            is_compact,
            palette,
            body_style,
            note_style,
        ) {
            fields = fields.child(drop);
        }

        let bcc_input = address_field_control(
            state,
            composer,
            AddressFieldKind::Bcc,
            "Bcc",
            "Bcc recipients",
            false,
            is_compact,
            palette,
            body_style,
            label_style,
        );
        fields = fields.child(header_field_row(
            "Bcc",
            is_compact,
            palette,
            label_style,
            bcc_input,
        ));
        if let Some(drop) = suggestions_dropdown(
            composer,
            AddressFieldKind::Bcc,
            is_compact,
            palette,
            body_style,
            note_style,
        ) {
            fields = fields.child(drop);
        }
    }

    let subject_input = text_input(&composer.subject, body_style)
        .key("composer-subject")
        .label("Subject")
        .grow(1.0)
        .min_w(0.0)
        .py(if is_compact { 8.0 } else { 4.0 })
        .color(palette.fg)
        .placeholder("Subject", palette.fg3)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(|app: &mut NormieApp| &mut app.composer_mut().subject)
        .on_focus_change(|app: &mut NormieApp, focused, _tx| {
            if focused && let Some(c) = app.composer.as_mut() {
                c.active_address_field = None;
            }
        })
        .on_input_change(|app: &mut NormieApp, tx: &mut Tx| {
            app.mark_composer_dirty(Some(tx));
        })
        .on_submit(|_app: &mut NormieApp, tx| {
            tx.focus("composer-body", false);
        });
    fields = fields.child(header_field_row(
        "Subject",
        is_compact,
        palette,
        label_style,
        subject_input,
    ));

    let mut body_input = text_input(&composer.body, body_style)
        .key("composer-body")
        .label("Message body")
        .w_full()
        .min_h(if is_compact { 120.0 } else { 220.0 })
        .color(palette.fg)
        .placeholder(
            if is_compact || cfg!(target_os = "ios") {
                "Write in Markdown"
            } else {
                "Write in Markdown (;trigger ⇥ for snippets)"
            },
            palette.fg3,
        )
        .caret(palette.accent, palette.sel)
        .return_inserts_newline(true)
        .on_edit(|app: &mut NormieApp| &mut app.composer_mut().body)
        .on_focus_change(|app: &mut NormieApp, focused, _tx| {
            if focused && let Some(c) = app.composer.as_mut() {
                c.active_address_field = None;
            }
        })
        .on_input_change(|app: &mut NormieApp, tx: &mut Tx| {
            app.mark_composer_dirty(Some(tx));
        })
        .on_input_key(move |app: &mut NormieApp, ev, tx| {
            if is_compact || cfg!(target_os = "ios") {
                return false;
            }
            if ev.key != Key::Tab || ev.mods.shift || ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
                return false;
            }
            let Some(c) = app.composer.as_mut() else {
                return false;
            };
            let (anchor, focus) = c.body.range();
            if anchor != focus {
                return false;
            }
            let Some(m) = match_expand_at(&c.body.text, focus, &app.snippets) else {
                return false;
            };
            let replacement = m.snippet.text.clone();
            c.body.set_selection(m.start, m.end);
            c.body.insert(&replacement);
            app.mark_composer_dirty(Some(tx));
            true
        })
        .on_submit(|app: &mut NormieApp, tx: &mut Tx| {
            app.send_composer(Some(tx));
        });
    if is_compact {
        body_input = body_input.grow(1.0);
    }
    if composer.initial_focus == ComposerFocus::Body {
        body_input = body_input.autofocus();
    }

    let body_wrap = if is_compact {
        col()
            .key("composer-body-scroll")
            .w_full()
            .grow(1.0)
            .px(row_px)
            .py(10.0)
            .child(body_input)
    } else {
        col()
            .key("composer-body-scroll")
            .w_full()
            .h(260.0)
            .px(20.0)
            .py(12.0)
            .scroll(ScrollSpec::default())
            .child(body_input)
    };

    let attachments_strip = if composer.attachments.is_empty() && !composer.drop_hover {
        None
    } else {
        let mut strip = row()
            .key("composer-attachments")
            .w_full()
            .px(row_px)
            .py(8.0)
            .gap(8.0)
            .flex_wrap()
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], palette.line);
        for (idx, att) in composer.attachments.iter().enumerate() {
            let size_bytes = att
                .size_bytes
                .unwrap_or_else(|| ((att.content_base64.len() * 3) / 4) as u64);
            let size_label = format_attachment_size(size_bytes);
            let mut remove_att_btn = el()
                .key(format!("composer-attachment-remove-{idx}"))
                .role("button")
                .label(format!("Remove {}", att.filename))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(if is_compact { 8.0 } else { 4.0 })
                .py(1.0)
                .center()
                .radius(4.0)
                .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                    app.remove_composer_attachment(idx, Some(tx));
                })
                .child(text("×").font(label_style).color(palette.fg2));
            let mut chip = row()
                .key(format!("composer-attachment-{idx}"))
                .px(if is_compact { 10.0 } else { 8.0 })
                .py(if is_compact { 0.0 } else { 4.0 })
                .gap(6.0)
                .center_y()
                .radius(6.0)
                .fill(palette.well)
                .border(1.0, palette.line)
                .child(text(&att.filename).font(label_style).color(palette.fg))
                .child(text(size_label).font(mono_style).color(palette.fg3));
            if is_compact {
                remove_att_btn = remove_att_btn.min_h(44.0).min_w(44.0);
                chip = chip.min_h(44.0).max_w_full();
            }
            strip = strip.child(chip.child(remove_att_btn));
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

    let reminder_strip = composer.remind_at.map(|remind_at| {
        let when_label = describe_when_ms(remind_at, composer.remind_shown_at, true);
        let mut clear_btn = el()
            .key("composer-reminder-clear-btn")
            .role("button")
            .label("Remove the Reminder")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(6.0)
            .py(2.0)
            .center()
            .radius(4.0)
            .on_press(|app: &mut NormieApp| {
                if let Some(c) = app.composer.as_mut() {
                    c.remind_at = None;
                }
                app.version = app.version.wrapping_add(1);
            })
            .child(text("×").font(bold_style).color(palette.fg3));
        if is_compact {
            clear_btn = clear_btn.min_h(44.0).min_w(44.0);
        }
        row()
            .key("composer-reminder-line")
            .w_full()
            .px(row_px)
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
                .color(palette.fg2)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
            )
            .child(clear_btn)
    });

    let footer_btn = |key: &'static str, a11y_label: &'static str, active: bool| {
        let mut b = el()
            .key(key)
            .role("button")
            .label(a11y_label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(if is_compact { 8.0 } else { 10.0 })
            .py(if is_compact { 8.0 } else { 5.0 })
            .center()
            .radius(6.0)
            .fill(if active { palette.sel } else { palette.well })
            .border(1.0, if active { palette.accent } else { palette.line });
        if is_compact {
            b = b.min_h(44.0);
        }
        b
    };

    let footer = if is_compact {
        let actions = row()
            .w_full()
            .flex_wrap()
            .gap(6.0)
            .center_y()
            .child(
                footer_btn("composer-attach-btn", "Attach Files", false)
                    .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                        app.pick_composer_attachments(Some(tx));
                    })
                    .child(text("Files").font(label_style).color(palette.fg2)),
            )
            .child(
                footer_btn("composer-attach-photo-btn", "Attach Photos", false)
                    .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                        app.pick_composer_photos(Some(tx));
                    })
                    .child(text("Photos").font(label_style).color(palette.fg2)),
            )
            .child(
                footer_btn("composer-remind-btn", "Reminder…", false)
                    .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                        app.open_composer_reminder(Some(tx));
                    })
                    .child(text("Remind").font(label_style).color(palette.fg2)),
            )
            .child(
                footer_btn("composer-send-later-btn", "Send Later…", false)
                    .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                        app.open_composer_send_later(Some(tx));
                    })
                    .child(text("Later").font(label_style).color(palette.fg2)),
            )
            .child(
                footer_btn("composer-discard-btn", "Discard", false)
                    .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                        app.discard_composer(Some(tx));
                    })
                    .child(text("Discard").font(label_style).color(palette.fg2)),
            );
        let mut f = col()
            .key("composer-footer")
            .w_full()
            .px(row_px)
            .py(8.0)
            .gap(6.0)
            .fill(palette.ground)
            .border_sides([1.0, 0.0, 0.0, 0.0], palette.line)
            .child(actions);
        if let Some(err) = &composer.error {
            f = f.child(
                text(err)
                    .key("composer-error")
                    .w_full()
                    .font(label_style)
                    .color(palette.ansi[1])
                    .wrap(),
            );
        }
        f
    } else {
        let status_el = if let Some(err) = &composer.error {
            text(err)
                .key("composer-error")
                .w_full()
                .font(label_style)
                .color(palette.ansi[1])
                .wrap()
        } else {
            text(if cfg!(target_os = "ios") {
                "Markdown · ⌘↩ Send · ⌘⇧↩ Send Later · ⌘⇧H Reminder · ⌘⇧A Attach · Esc Draft"
            } else {
                "Markdown · ;snippet ⇥ · ⌘↩ Send · ⌘⇧↩ Send Later · ⌘⇧H Reminder · ⌘⇧A Attach · Esc Draft"
            })
            .w_full()
            .font(mono_style)
            .color(palette.fg3)
            .wrap()
        };
        let mut left_actions = row().gap(6.0).center_y().child(
            footer_btn("composer-attach-btn", "Attach", false)
                .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                    app.pick_composer_attachments(Some(tx));
                })
                .child(text("Attach").font(label_style).color(palette.fg2)),
        );
        if !cfg!(target_os = "ios") {
            left_actions = left_actions.child(
                footer_btn(
                    "composer-snippets-btn",
                    "Snippets",
                    composer.snippet_picker_open,
                )
                .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                    if let Some(c) = app.composer.as_mut() {
                        c.snippet_picker_open = !c.snippet_picker_open;
                        c.snippet_query.clear();
                        c.snippet_selected = 0;
                        if c.snippet_picker_open {
                            tx.focus("composer-snippet-search", false);
                        } else {
                            tx.focus("composer-body", false);
                        }
                    }
                })
                .child(text("Snippets").font(label_style).color(palette.fg2)),
            );
        }
        let footer_actions = row()
            .w_full()
            .gap(8.0)
            .center_y()
            .justify_between()
            .child(left_actions)
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        footer_btn("composer-discard-btn", "Discard", false)
                            .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                                app.discard_composer(Some(tx));
                            })
                            .child(text("Discard").font(label_style).color(palette.fg2)),
                    )
                    .child(
                        footer_btn("composer-remind-btn", "Reminder…", false)
                            .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                                app.open_composer_reminder(Some(tx));
                            })
                            .child(text("Reminder…").font(label_style).color(palette.fg2)),
                    )
                    .child(
                        footer_btn("composer-send-later-btn", "Send Later…", false)
                            .on_press(|app: &mut NormieApp, tx: &mut Tx| {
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
                            .py(5.0)
                            .radius(6.0)
                            .fill(palette.accent)
                            .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                                app.send_composer(Some(tx));
                            })
                            .child(text("Send").font(bold_style).color(palette.accent_fg)),
                    ),
            );

        col()
            .key("composer-footer")
            .w_full()
            .px(20.0)
            .py(10.0)
            .gap(8.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], palette.line)
            .child(footer_actions)
            .child(status_el)
    };

    if is_compact {
        let is_wide_touch = is_wide_touch_viewport(cx);
        let mut dialog = col()
            .key("composer-modal")
            .role("dialog")
            .label("Compose")
            .w_full()
            .h_full()
            .fill(palette.ground);
        if is_wide_touch {
            dialog = dialog.max_w(720.0);
        }
        if composer.drop_hover {
            dialog = dialog.border(2.0, palette.accent);
        }
        dialog = dialog
            .hit()
            .on_drop_hover(|app: &mut NormieApp, over, _| {
                if let Some(c) = app.composer.as_mut() {
                    c.drop_hover = over;
                }
            })
            .on_drop_files(|app: &mut NormieApp, paths, tx| {
                app.attach_composer_paths(paths, Some(tx));
            })
            .modal_tx(true, |app: &mut NormieApp, tx: &mut Tx| {
                app.close_composer(Some(tx));
            })
            .on_key_preview(handle_composer_preview_key)
            .child(header);

        let mut middle = col()
            .key("composer-scroll-body")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(fields)
            .child(body_wrap);
        if let Some(rem) = reminder_strip {
            middle = middle.child(rem);
        }
        if let Some(strip) = attachments_strip {
            middle = middle.child(strip);
        }
        dialog = dialog.child(middle).child(footer);

        let mut backdrop = col()
            .key("composer-backdrop")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .w_full()
            .h_full()
            .pt(safe_top.max(8.0))
            .pb(bottom_pad)
            .pl(safe_left)
            .pr(safe_right)
            .fill(palette.ground);
        if is_wide_touch {
            backdrop = backdrop.items_center();
        }
        backdrop.child(dialog)
    } else {
        let border_color = if composer.drop_hover {
            palette.accent
        } else {
            palette.line2
        };
        let modal_w = state.appearance.column_width_px().min(720.0);
        let mut dialog = col()
            .key("composer-modal")
            .role("dialog")
            .label("Compose")
            .w_full()
            .max_w(modal_w)
            .max_h_full()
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
            .modal_tx(true, |app: &mut NormieApp, tx: &mut Tx| {
                app.close_composer(Some(tx));
            })
            .on_key_preview(handle_composer_preview_key)
            .child(header)
            .child(fields)
            .child(body_wrap);
        if let Some(rem) = reminder_strip {
            dialog = dialog.child(rem);
        }
        if let Some(strip) = attachments_strip {
            dialog = dialog.child(strip);
        }
        if !cfg!(target_os = "ios") && composer.snippet_picker_open {
            dialog = dialog.child(snippet_picker_view(
                state,
                composer,
                is_compact,
                palette,
                body_style,
                label_style,
                mono_style,
            ));
        }
        dialog = dialog.child(footer);

        el().key("composer-backdrop")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .px(24.0)
            .py(24.0)
            .center()
            .fill(palette.scrim)
            .child(dialog)
    }
}

/// Renders the bottom `Outbox` undo-send toast/banner when messages are queued or failed.
pub fn outbox_toast_view(
    state: &NormieApp,
    cx: &Cx<NormieApp>,
    palette: &ThemePalette,
) -> Option<El> {
    let item = state.outbox_items.first()?;
    let is_compact = is_compact_viewport(cx);
    let [_, safe_right, safe_bottom, safe_left] = cx.safe_area();
    let bottom_pad = safe_bottom.max(cx.keyboard_inset());
    let base_size = f32::from(state.appearance.size);
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 2.0).max(10.0), 500.0).family(Family::Mono);

    let summary = outbox_status_text(item, state.outbox_clock_ms);
    let item_id = item.id;

    let mut summary_text = text(summary.clone()).font(label_style).color(palette.fg);
    if is_compact {
        summary_text = summary_text.grow(1.0).min_w(0.0).wrap();
    }

    let mut toast = row()
        .key("outbox-toast")
        .role("status")
        .label(summary)
        .px(if is_compact { 12.0 } else { 14.0 })
        .py(if is_compact { 8.0 } else { 9.0 })
        .gap(if is_compact { 8.0 } else { 12.0 })
        .center_y()
        .radius(8.0)
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .child(summary_text);

    if item.state != OutboxState::Sending {
        let mut undo_btn = el()
            .key("outbox-undo-btn")
            .role("button")
            .label("Undo Send")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(10.0)
            .py(if is_compact { 8.0 } else { 4.0 })
            .center()
            .radius(5.0)
            .fill(palette.sel)
            .border(1.0, palette.accent)
            .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                app.undo_outbox_send(Some(item_id), Some(tx));
            })
            .child(
                text(if is_compact { "Undo" } else { "Undo · ⌘Z" })
                    .font(mono_style)
                    .color(palette.accent),
            );
        if is_compact {
            undo_btn = undo_btn.min_h(44.0).min_w(44.0);
        }
        toast = toast.child(undo_btn);
    }

    let wrap = if is_compact {
        let (right_clearance, bottom_clearance) = if state.reader.is_none() {
            (78.0 + safe_right, 12.0 + bottom_pad)
        } else {
            (12.0 + safe_right, 60.0 + bottom_pad.max(8.0))
        };
        el().key("outbox-toast-wrap")
            .pin(
                Some(12.0 + safe_left),
                None,
                Some(right_clearance),
                Some(bottom_clearance),
            )
            .child(toast)
    } else {
        el().key("outbox-toast-wrap")
            .pin(None, Some(20.0), Some(16.0), None)
            .child(toast)
    };
    Some(wrap)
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
