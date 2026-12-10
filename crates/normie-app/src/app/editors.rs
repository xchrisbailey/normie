//! Interactive editor form state for Settings: `Split`s, `Snippet`s, and `Identity` rows.

use super::*;

/// Tri-state boolean rule filter used by the Settings `Splits` editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TriRule {
    #[default]
    Any,
    Only,
    Exclude,
}

impl TriRule {
    pub fn from_option(v: Option<bool>) -> Self {
        match v {
            None => Self::Any,
            Some(true) => Self::Only,
            Some(false) => Self::Exclude,
        }
    }

    pub fn to_option(self) -> Option<bool> {
        match self {
            Self::Any => None,
            Self::Only => Some(true),
            Self::Exclude => Some(false),
        }
    }
}

/// Interactive create/edit form state for the Settings `Splits` tab.
#[derive(Debug, Clone)]
pub struct SplitEditorState {
    pub editing_id: Option<String>,
    pub name: TextEdit,
    pub id: TextEdit,
    pub from: TextEdit,
    pub label: TextEdit,
    pub account: Option<String>,
    pub newsletter: TriRule,
    pub vip: TriRule,
    pub notify: bool,
    pub error: Option<String>,
}

impl Default for SplitEditorState {
    fn default() -> Self {
        Self {
            editing_id: None,
            name: TextEdit::new(""),
            id: TextEdit::new(""),
            from: TextEdit::new(""),
            label: TextEdit::new(""),
            account: None,
            newsletter: TriRule::Any,
            vip: TriRule::Any,
            notify: false,
            error: None,
        }
    }
}

impl SplitEditorState {
    /// Resets the form back to blank "Create Split" mode.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Populates the form to edit an existing [`SplitEntry`].
    pub fn load_entry(&mut self, entry: &SplitEntry) {
        self.editing_id = Some(entry.id.clone());
        let display_name = entry
            .name
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| SplitEntry::default_name_for(&entry.id).to_string());
        self.name = TextEdit::new(&display_name);
        self.id = TextEdit::new(&entry.id);
        self.from = TextEdit::new(
            entry
                .from
                .as_ref()
                .map_or_else(String::new, StringOrList::to_csv),
        );
        self.label = TextEdit::new(
            entry
                .label
                .as_ref()
                .map_or_else(String::new, StringOrList::to_csv),
        );
        self.account = entry.account.clone();
        self.newsletter = TriRule::from_option(entry.newsletter);
        self.vip = TriRule::from_option(entry.vip);
        let default_notify = entry.id == "important";
        self.notify = entry.notify.unwrap_or(default_notify);
        self.error = None;
    }

    /// Converts current form values into a [`SplitEntry`].
    pub fn to_entry(&self) -> Result<SplitEntry, String> {
        let trimmed_name = self.name.text.trim();
        if let Some(ref orig_id) = self.editing_id
            && SplitEntry::is_built_in_id(orig_id)
        {
            let default_name = SplitEntry::default_name_for(orig_id);
            let name_opt = if trimmed_name.is_empty() || trimmed_name == default_name {
                None
            } else {
                Some(trimmed_name.to_string())
            };
            let notify_opt = if orig_id == "accounts" && !self.notify {
                None
            } else {
                Some(self.notify)
            };
            return Ok(SplitEntry {
                id: orig_id.clone(),
                name: name_opt,
                notify: notify_opt,
                from: None,
                account: None,
                label: None,
                newsletter: None,
                vip: None,
            });
        }

        if trimmed_name.is_empty() {
            return Err("Split needs a name.".to_string());
        }
        let raw_id = self.id.text.trim();
        let resolved_id = if let Some(ref orig_id) = self.editing_id {
            if raw_id.is_empty() {
                orig_id.clone()
            } else {
                raw_id.to_ascii_lowercase()
            }
        } else if raw_id.is_empty() {
            slugify_split_id(trimmed_name)
        } else {
            raw_id.to_ascii_lowercase()
        };

        if !is_valid_split_id(&resolved_id) {
            return Err("Split id must use lowercase letters, digits, and '-'.".to_string());
        }
        if SplitEntry::is_built_in_id(&resolved_id) {
            return Err(format!(
                "\"{resolved_id}\" is a reserved built-in Split id."
            ));
        }

        Ok(SplitEntry {
            id: resolved_id,
            name: Some(trimmed_name.to_string()),
            notify: if self.notify { Some(true) } else { None },
            from: StringOrList::from_csv(&self.from.text),
            account: self.account.clone().filter(|s| !s.trim().is_empty()),
            label: StringOrList::from_csv(&self.label.text),
            newsletter: self.newsletter.to_option(),
            vip: self.vip.to_option(),
        })
    }
}

/// Interactive create/edit form state for the Settings `Snippets` section.
#[derive(Debug, Clone)]
pub struct SnippetEditorState {
    pub editing_trigger: Option<String>,
    pub trigger: TextEdit,
    pub name: TextEdit,
    pub text: TextEdit,
    pub error: Option<String>,
}

impl Default for SnippetEditorState {
    fn default() -> Self {
        Self {
            editing_trigger: None,
            trigger: TextEdit::new(""),
            name: TextEdit::new(""),
            text: TextEdit::new(""),
            error: None,
        }
    }
}

impl SnippetEditorState {
    /// Resets the form back to blank "New Snippet" mode.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Populates the form to edit an existing [`Snippet`].
    pub fn load_snippet(&mut self, snippet: &Snippet) {
        self.editing_trigger = Some(snippet.trigger.clone());
        self.trigger = TextEdit::new(&snippet.trigger);
        self.name = TextEdit::new(&snippet.name);
        self.text = TextEdit::new(&snippet.text);
        self.error = None;
    }

    /// Validates and builds a [`Snippet`] from current form fields.
    pub fn to_snippet(&self) -> Result<Snippet, String> {
        let trigger = self.trigger.text.trim().to_string();
        if trigger.is_empty() {
            return Err("Snippet needs a trigger.".to_string());
        }
        if !is_valid_trigger(&trigger) {
            return Err(
                "Trigger must use letters, digits, '-' and '_' only (starting with a letter or digit)."
                    .to_string(),
            );
        }
        if self.text.text.is_empty() {
            return Err("Snippet needs text.".to_string());
        }
        let raw_name = self.name.text.trim();
        let name = if raw_name.is_empty() {
            trigger.clone()
        } else {
            raw_name.to_string()
        };
        Ok(Snippet {
            trigger,
            name,
            text: self.text.text.clone(),
        })
    }
}

/// One editable `Identity` row inside Settings -> Accounts.
#[derive(Debug, Clone)]
pub struct IdentityRowEdit {
    pub name: TextEdit,
    pub address: TextEdit,
}

/// Form state for managing multiple [`Identity`] entries on one [`Account`].
#[derive(Debug, Clone)]
pub struct IdentityEditorState {
    pub account_id: AccountId,
    pub account_email: String,
    pub rows: Vec<IdentityRowEdit>,
    pub error: Option<String>,
}

impl IdentityEditorState {
    /// Initializes editor rows from `account.identities` (or `account.email` when empty).
    pub fn for_account(account: &Account) -> Self {
        let rows = account
            .effective_identities()
            .into_iter()
            .map(|ident| IdentityRowEdit {
                name: TextEdit::new(ident.name.unwrap_or_default()),
                address: TextEdit::new(ident.address),
            })
            .collect();
        Self {
            account_id: account.id.clone(),
            account_email: account.email.clone(),
            rows,
            error: None,
        }
    }

    /// Appends a new blank `Identity` row inheriting the default row's display name.
    pub fn add_row(&mut self) {
        let default_name = self
            .rows
            .first()
            .map(|r| r.name.text.clone())
            .unwrap_or_default();
        self.rows.push(IdentityRowEdit {
            name: TextEdit::new(default_name),
            address: TextEdit::new(""),
        });
        self.error = None;
    }

    /// Removes row `index` while keeping at least one `Identity` row.
    pub fn remove_row(&mut self, index: usize) {
        if self.rows.len() <= 1 || index >= self.rows.len() {
            return;
        }
        self.rows.remove(index);
        self.error = None;
    }

    /// Moves row `index` to index `0`, marking it as the Account's default `Identity`.
    pub fn make_default(&mut self, index: usize) {
        if index == 0 || index >= self.rows.len() {
            return;
        }
        let chosen = self.rows.remove(index);
        self.rows.insert(0, chosen);
        self.error = None;
    }

    /// Validates all rows and produces normalized [`Identity`] values.
    pub fn to_identities(&self) -> Result<Vec<Identity>, String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for row in &self.rows {
            let addr = row.address.text.trim();
            let name = row.name.text.trim();
            if addr.is_empty() && name.is_empty() {
                continue;
            }
            if addr.is_empty() {
                return Err("Enter an email address for each Identity.".to_string());
            }
            let parsed = parse_addresses(addr);
            if !parsed.invalid.is_empty()
                || parsed.addresses.len() != 1
                || !parsed.addresses[0].address.eq_ignore_ascii_case(addr)
            {
                return Err(format!("Not an email address: {addr}"));
            }
            let normalized_addr = parsed.addresses[0].address.clone();
            if !seen.insert(normalized_addr.to_ascii_lowercase()) {
                return Err(format!("Duplicate Identity address: {normalized_addr}"));
            }
            out.push(Identity {
                account_id: self.account_id.clone(),
                address: normalized_addr,
                name: (!name.is_empty()).then(|| name.to_string()),
            });
        }
        if out.is_empty() {
            return Err("Keep at least one Identity.".to_string());
        }
        Ok(out)
    }
}
