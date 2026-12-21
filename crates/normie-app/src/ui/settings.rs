//! Settings panel shell, Appearance controls, and diagonal split `Theme` preview tiles.

use crate::app::{NormieApp, TriRule};
#[cfg(target_os = "macos")]
use crate::shell::login_item_note;
use crate::ui::add_account::{self, AddAccountMode};
use crate::ui::icons;
use crate::ui::theme::ThemePalette;
use crate::ui::toasts::ToastKind;
#[cfg(target_os = "macos")]
use crate::updater::{UpdateState, update_note};
use normie_core::config::{Appearance, ColorMode, ColumnWidth, Density, FontChoice, FontFamily};
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::splits::SplitEntry;
use normie_core::themes::{ThemeSource, ThemeSummary, ThemeTokens, ThemeVariant};
use normie_sync::accounts::{PasswordAccountSettings, PasswordProvider};
use normie_sync::sync_engine::AccountSyncStatus;
#[cfg(target_os = "macos")]
use rune::login_item::LoginItemStatus;
use rune::{
    Color, Cursor, Cx, El, Family, Key, KeyEvent, ScrollSpec, Shape, TextEdit, TextStyle, Tx, col,
    el, row, text, text_input,
};

/// Active tab inside the Settings panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    Accounts,
    Splits,
    #[default]
    Appearance,
    #[cfg(not(target_os = "ios"))]
    Mail,
    #[cfg(target_os = "macos")]
    General,
}

impl SettingsTab {
    const ALL: &[Self] = &[
        Self::Accounts,
        Self::Splits,
        Self::Appearance,
        #[cfg(not(target_os = "ios"))]
        Self::Mail,
        #[cfg(target_os = "macos")]
        Self::General,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Accounts => "Accounts",
            Self::Splits => "Splits",
            Self::Appearance => "Appearance",
            #[cfg(not(target_os = "ios"))]
            Self::Mail => "Mail",
            #[cfg(target_os = "macos")]
            Self::General => "General",
        }
    }

    const fn key(self) -> &'static str {
        match self {
            Self::Accounts => "settings-tab-accounts",
            Self::Splits => "settings-tab-splits",
            Self::Appearance => "settings-tab-appearance",
            #[cfg(not(target_os = "ios"))]
            Self::Mail => "settings-tab-mail",
            #[cfg(target_os = "macos")]
            Self::General => "settings-tab-general",
        }
    }
}

/// Builds the Settings panel view centered at the configured zen column width.
pub fn view(
    state: &NormieApp,
    cx: &Cx<NormieApp>,
    palette: &ThemePalette,
    system_dark: bool,
    titlebar_inset: f32,
) -> El {
    let base_size = f32::from(state.appearance.size);
    let title_style = TextStyle::new((base_size + 3.0).min(18.0), 600.0).family(Family::Sans);
    let heading_style = TextStyle::new(base_size + 1.0, 600.0).family(Family::Sans);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let label_style = TextStyle::new(base_size, 500.0).family(Family::Sans);
    let note_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);
    let col_w = state.appearance.column_width_px();
    let [safe_top, safe_right, safe_bottom, safe_left] = cx.safe_area();
    let bottom_pad = safe_bottom.max(cx.keyboard_inset());
    let is_compact = crate::ui::inbox::is_compact_viewport(cx) || cx.window_size().0 < 600.0;
    let show_width = !is_compact || crate::ui::inbox::is_wide_touch_viewport(cx);
    let side_pad = if is_compact { 12.0 } else { 24.0 };
    let top_drag_h = if titlebar_inset > 0.0 {
        40.0_f32
    } else {
        16.0_f32
    }
    .max(safe_top);

    let mut close_btn = row()
        .key("settings-close-btn")
        .role("button")
        .label("Close Settings")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .px(if is_compact { 12.0 } else { 8.0 })
        .py(if is_compact { 10.0 } else { 5.0 })
        .gap(4.0)
        .center_y()
        .radius(6.0)
        .fill(palette.well)
        .border(1.0, palette.line)
        .on_press(|app: &mut NormieApp| {
            app.close_settings();
        })
        .child(icons::svg_icon(&icons::BACK_ICON, 15.0, palette.fg2))
        .child(text("Back").font(label_style).color(palette.fg));
    if is_compact {
        close_btn = close_btn.min_h(44.0).min_w(44.0);
    }

    let mut header_row = row()
        .w_full()
        .max_w(col_w)
        .min_h(if is_compact { 44.0 } else { 36.0 })
        .gap(12.0)
        .center_y()
        .justify_between()
        .child(
            row()
                .gap(12.0)
                .center_y()
                .child(close_btn)
                .child(text("Settings").font(title_style).color(palette.fg)),
        );
    if !is_compact {
        header_row = header_row.child(text("Esc to close").font(note_style).color(palette.fg3));
    }

    let header = col()
        .key("settings-header")
        .w_full()
        .pt(top_drag_h)
        .pb(10.0)
        .window_drag()
        .items_center()
        .fill(palette.ground)
        .border_sides([0.0, 0.0, 1.0, 0.0], palette.line)
        .child(header_row);

    let mut tabs = row()
        .key("settings-tabs")
        .role("tablist")
        .w_full()
        .max_w(col_w)
        .py(8.0)
        .gap(if is_compact { 4.0 } else { 6.0 })
        .fill(palette.ground)
        .border_sides([0.0, 0.0, 1.0, 0.0], palette.line);
    if is_compact {
        tabs = tabs.scroll_x();
    }

    for &tab in SettingsTab::ALL {
        let active = state.settings_tab == tab;
        let mut tab_el = el()
            .key(tab.key())
            .role("tab")
            .label(tab.label())
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(12.0)
            .py(if is_compact { 10.0 } else { 6.0 })
            .center()
            .radius(6.0)
            .fill(if active {
                palette.sel
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |app: &mut NormieApp| {
                app.settings_tab = tab;
            })
            .child(text(tab.label()).font(label_style).color(if active {
                palette.fg
            } else {
                palette.fg2
            }));
        if is_compact {
            tab_el = tab_el.min_h(44.0).min_w(44.0);
        }
        tabs = tabs.child(tab_el);
    }

    let styles = SettingsStyles {
        heading: heading_style,
        body: body_style,
        label: label_style,
        note: note_style,
    };
    let body_content = match state.settings_tab {
        SettingsTab::Appearance => {
            appearance_tab(state, is_compact, show_width, palette, system_dark, styles)
        }
        SettingsTab::Accounts => accounts_tab(
            state,
            is_compact,
            palette,
            heading_style,
            body_style,
            label_style,
            note_style,
        ),
        SettingsTab::Splits => splits_tab(
            state,
            is_compact,
            palette,
            heading_style,
            body_style,
            label_style,
            note_style,
        ),
        #[cfg(not(target_os = "ios"))]
        SettingsTab::Mail => mail_tab(
            state,
            palette,
            heading_style,
            body_style,
            label_style,
            note_style,
        ),
        #[cfg(target_os = "macos")]
        SettingsTab::General => general_tab(
            state,
            palette,
            heading_style,
            body_style,
            label_style,
            note_style,
        ),
    };

    let body = col()
        .key("settings-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(
            col().w_full().items_center().py(24.0).child(
                col()
                    .key("settings-body")
                    .w_full()
                    .max_w(col_w)
                    .gap(28.0)
                    .child(body_content),
            ),
        );

    let pad_left = if is_compact {
        crate::ui::inbox::edge_pad(safe_left, side_pad)
    } else {
        side_pad + safe_left
    };
    let pad_right = if is_compact {
        crate::ui::inbox::edge_pad(safe_right, side_pad)
    } else {
        side_pad + safe_right
    };
    let mut panel = col()
        .key("settings-panel")
        .w_full()
        .h_full()
        .pl(pad_left)
        .pr(pad_right)
        .pb(bottom_pad)
        .items_center()
        .fill(palette.ground)
        .child(header)
        .child(tabs)
        .child(body);
    if state.add_account.open {
        panel = panel.child(add_account::view(state, cx, palette));
    }
    panel
}

/// Redacts bearer tokens and credential key-value pairs before rendering or copying sync errors.
fn redact_sync_error(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        let bearer_pos = lower.find("bearer ");
        let key_pos = [
            "access_token=",
            "refresh_token=",
            "client_secret=",
            "password=",
        ]
        .iter()
        .filter_map(|pat| lower.find(pat).map(|pos| (pos, pat.len())))
        .min_by_key(|(pos, _)| *pos);

        enum Hit {
            Bearer(usize),
            KeyVal(usize, usize),
        }
        let next = match (bearer_pos, key_pos) {
            (Some(b), Some((k, klen))) => {
                if b <= k {
                    Some(Hit::Bearer(b))
                } else {
                    Some(Hit::KeyVal(k, klen))
                }
            }
            (Some(b), None) => Some(Hit::Bearer(b)),
            (None, Some((k, klen))) => Some(Hit::KeyVal(k, klen)),
            (None, None) => None,
        };

        let Some(hit) = next else {
            out.push_str(rest);
            break;
        };
        let (prefix_end, after_prefix) = match hit {
            Hit::Bearer(pos) => (pos + "Bearer ".len(), &rest[pos + "Bearer ".len()..]),
            Hit::KeyVal(pos, len) => (pos + len, &rest[pos + len..]),
        };
        out.push_str(&rest[..prefix_end]);
        out.push_str("<redacted>");
        let tok_len = after_prefix
            .find(|c: char| c.is_whitespace() || matches!(c, '&' | ',' | ';' | '"' | '\''))
            .unwrap_or(after_prefix.len());
        rest = &after_prefix[tok_len..];
    }
    out
}

fn account_kind_label(state: &NormieApp, acct: &Account) -> &'static str {
    match acct.kind {
        AccountKind::Gmail => "Gmail",
        AccountKind::Fake => "Fake",
        AccountKind::Imap => {
            let is_icloud = state
                .account_records
                .iter()
                .find(|r| r.id == acct.id)
                .and_then(|r| r.settings.as_ref())
                .and_then(|v| serde_json::from_value::<PasswordAccountSettings>(v.clone()).ok())
                .is_some_and(|s| s.provider == PasswordProvider::Icloud);
            if is_icloud { "iCloud" } else { "IMAP" }
        }
    }
}

fn accounts_tab(
    state: &NormieApp,
    is_compact: bool,
    palette: &ThemePalette,
    heading_style: TextStyle,
    body_style: TextStyle,
    label_style: TextStyle,
    note_style: TextStyle,
) -> El {
    let mut root = col()
        .key("settings-accounts-tab")
        .w_full()
        .gap(20.0)
        .child(text("Accounts").font(heading_style).color(palette.fg));

    if state.accounts.is_empty() {
        root = root.child(
            text("No Accounts yet.")
                .key("settings-accounts-empty")
                .font(note_style)
                .color(palette.fg3),
        );
    } else {
        let mut list = col()
            .key("settings-accounts-list")
            .role("list")
            .label("Accounts")
            .w_full()
            .gap(8.0);
        for acct in &state.accounts {
            let acct_id = acct.id.clone();
            let kind_label = account_kind_label(state, acct);
            let confirming = state.removing_account_id.as_deref() == Some(acct.id.as_str());

            let default_addr = acct.default_identity_address();
            let default_display = match &default_addr.name {
                Some(n) if !n.trim().is_empty() => {
                    format!("{} <{}>", n.trim(), default_addr.address)
                }
                _ => default_addr.address.clone(),
            };
            let idents_count = acct.effective_identities().len();
            let idents_summary = if idents_count > 1 {
                format!("Default: {default_display} ({idents_count} identities)")
            } else {
                format!("From: {default_display}")
            };

            let mut info = col()
                .gap(2.0)
                .min_w(0.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(text(&acct.email).font(label_style).color(palette.fg))
                        .child(text(kind_label).font(note_style).color(palette.fg3)),
                )
                .child(text(idents_summary).font(note_style).color(palette.fg3));
            info = if is_compact {
                info.w_full()
            } else {
                info.grow(1.0)
            };
            let account_error: Option<String> = if acct.status == AccountStatus::NeedsSignIn {
                Some(redact_sync_error(
                    state
                        .sign_in_errors
                        .get(&acct.id)
                        .map(String::as_str)
                        .unwrap_or("Needs sign-in"),
                ))
            } else if let Some(AccountSyncStatus::Error(msg)) = state.sync_states.get(&acct.id) {
                Some(redact_sync_error(msg))
            } else {
                None
            };
            if let Some(ref err_text) = account_error {
                info = info.child(
                    text(err_text)
                        .key(format!("settings-account-error-{}", acct.id))
                        .font(note_style)
                        .color(palette.ansi[1])
                        .min_w(0.0)
                        .wrap(),
                );
            }

            let actions = if confirming {
                let id_cancel = acct_id.clone();
                let id_confirm = acct_id.clone();
                let cancel_btn = action_pill(
                    format!("settings-account-remove-cancel-{id_cancel}"),
                    "Cancel",
                    format!("Cancel removing {}", acct.email),
                    true,
                    palette,
                    note_style,
                    |app| {
                        app.removing_account_id = None;
                    },
                )
                .min_h(if is_compact { 44.0 } else { 0.0 })
                .min_w(if is_compact { 44.0 } else { 0.0 });
                let confirm_btn = el()
                    .key(format!("settings-account-remove-confirm-{id_confirm}"))
                    .role("button")
                    .label(format!("Remove {} forever", acct.email))
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .min_h(if is_compact { 44.0 } else { 0.0 })
                    .min_w(if is_compact { 44.0 } else { 0.0 })
                    .px(10.0)
                    .py(if is_compact { 10.0 } else { 5.0 })
                    .center()
                    .radius(6.0)
                    .fill(palette.ansi[1])
                    .on_press(move |app: &mut NormieApp| {
                        app.remove_account(&id_confirm);
                    })
                    .child(
                        text("Remove forever")
                            .font(note_style)
                            .color(palette.accent_fg),
                    );
                if is_compact {
                    col()
                        .w_full()
                        .gap(8.0)
                        .child(
                            text("Its mail on this device is deleted; the server keeps it.")
                                .font(note_style)
                                .color(palette.fg2)
                                .wrap(),
                        )
                        .child(
                            row()
                                .gap(8.0)
                                .center_y()
                                .child(cancel_btn)
                                .child(confirm_btn),
                        )
                } else {
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(
                            text("Its mail on this device is deleted; the server keeps it.")
                                .font(note_style)
                                .color(palette.fg2)
                                .wrap(),
                        )
                        .child(cancel_btn)
                        .child(confirm_btn)
                }
            } else {
                let mut row_actions = row().gap(6.0).center_y();
                if is_compact {
                    row_actions = row_actions.flex_wrap();
                }
                if acct.status == AccountStatus::NeedsSignIn {
                    let id_reauth = acct_id.clone();
                    row_actions = row_actions.child(
                        el().key(format!("settings-account-reauth-{id_reauth}"))
                            .role("button")
                            .label(format!("Sign in to {} again", acct.email))
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .min_h(if is_compact { 44.0 } else { 0.0 })
                            .min_w(if is_compact { 44.0 } else { 0.0 })
                            .px(10.0)
                            .py(if is_compact { 10.0 } else { 5.0 })
                            .center()
                            .radius(6.0)
                            .fill(palette.sel)
                            .border(1.0, palette.accent)
                            .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                                app.retry_sign_in(&id_reauth, Some(tx));
                            })
                            .child(text("Sign in again").font(note_style).color(palette.accent)),
                    );
                }
                if !is_compact && !cfg!(target_os = "ios") {
                    let id_idents = acct_id.clone();
                    row_actions = row_actions.child(
                        action_pill_tx(
                            format!("account-identities-btn-{id_idents}"),
                            "Identities…",
                            format!("Identities for {}", acct.email),
                            true,
                            palette,
                            note_style,
                            move |app, tx| {
                                app.open_identity_editor(&id_idents);
                                tx.scroll_to_bottom_instant("settings-scroll");
                            },
                        )
                        .min_h(0.0)
                        .min_w(0.0),
                    );
                }
                if let Some(ref err_text) = account_error {
                    let id_copy = acct_id.clone();
                    let diag = format!(
                        "Normie sync error ({kind_label}, {}): {err_text}",
                        acct.email
                    );
                    row_actions = row_actions.child(
                        action_pill_tx(
                            format!("settings-account-copy-error-{id_copy}"),
                            "Copy error",
                            format!("Copy sync error for {}", acct.email),
                            true,
                            palette,
                            note_style,
                            move |app, tx| {
                                tx.copy(diag.clone());
                                app.push_toast(ToastKind::Note, "Copied sync error".to_string());
                            },
                        )
                        .min_h(if is_compact { 44.0 } else { 0.0 })
                        .min_w(if is_compact { 44.0 } else { 0.0 }),
                    );
                }
                let id_rem = acct_id.clone();
                row_actions.child(
                    action_pill(
                        format!("settings-account-remove-{id_rem}"),
                        "Remove…",
                        format!("Remove {}", acct.email),
                        true,
                        palette,
                        note_style,
                        move |app| {
                            app.removing_account_id = Some(id_rem.clone());
                        },
                    )
                    .min_h(if is_compact { 44.0 } else { 0.0 })
                    .min_w(if is_compact { 44.0 } else { 0.0 }),
                )
            };

            let card_el = if is_compact {
                col()
                    .key(format!("settings-account-{}", acct.id))
                    .w_full()
                    .px(14.0)
                    .py(10.0)
                    .radius(8.0)
                    .gap(10.0)
                    .fill(palette.paper)
                    .border(1.0, palette.line)
                    .child(info)
                    .child(actions)
            } else {
                row()
                    .key(format!("settings-account-{}", acct.id))
                    .w_full()
                    .px(14.0)
                    .py(10.0)
                    .radius(8.0)
                    .center_y()
                    .justify_between()
                    .gap(12.0)
                    .fill(palette.paper)
                    .border(1.0, palette.line)
                    .child(info)
                    .child(actions)
            };
            list = list.child(card_el);
        }
        root = root.child(list);
    }

    let gmail_btn = action_pill(
        "settings-add-gmail".to_string(),
        "Gmail…",
        "Add Gmail Account".to_string(),
        true,
        palette,
        label_style,
        |app| {
            app.open_add_account(AddAccountMode::Gmail);
        },
    )
    .min_h(if is_compact { 44.0 } else { 0.0 });
    let icloud_btn = action_pill(
        "settings-add-icloud".to_string(),
        "iCloud…",
        "Add iCloud Account".to_string(),
        true,
        palette,
        label_style,
        |app| {
            app.open_add_account(AddAccountMode::Icloud);
        },
    )
    .min_h(if is_compact { 44.0 } else { 0.0 });
    let imap_btn = action_pill(
        "settings-add-imap".to_string(),
        "Other IMAP…",
        "Add IMAP Account".to_string(),
        true,
        palette,
        label_style,
        |app| {
            app.open_add_account(AddAccountMode::Imap);
        },
    )
    .min_h(if is_compact { 44.0 } else { 0.0 });

    let add_bar = if is_compact {
        col()
            .key("settings-accounts-add")
            .w_full()
            .gap(8.0)
            .child(text("Add an Account").font(body_style).color(palette.fg2))
            .child(icloud_btn.w_full())
            .child(imap_btn.w_full())
            .child(gmail_btn.w_full())
    } else {
        row()
            .key("settings-accounts-add")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(text("Add an Account").font(body_style).color(palette.fg2))
            .child(gmail_btn)
            .child(icloud_btn)
            .child(imap_btn)
    };

    root = root.child(add_bar);
    if !is_compact
        && !cfg!(target_os = "ios")
        && let Some(ed) = &state.identity_editor
    {
        root = root.child(identity_editor_panel(
            ed,
            is_compact,
            palette,
            heading_style,
            body_style,
            label_style,
            note_style,
        ));
    }
    root
}

#[cfg(not(target_os = "ios"))]
fn mail_tab(
    state: &NormieApp,
    palette: &ThemePalette,
    heading_style: TextStyle,
    body_style: TextStyle,
    label_style: TextStyle,
    note_style: TextStyle,
) -> El {
    let mono_style = TextStyle::new((f32::from(state.appearance.size) - 2.0).max(10.0), 500.0)
        .family(Family::Mono);
    let mut list_col = col()
        .key("settings-snippets-list")
        .w_full()
        .gap(8.0)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .justify_between()
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(text("Snippets").font(heading_style).color(palette.fg))
                        .child(
                            text("Reusable text in snippets.json. Type ;trigger then Tab in the Composer, or open the Snippet picker.")
                                .font(note_style)
                                .color(palette.fg3)
                                .wrap(),
                        ),
                )
                .child(action_pill_tx(
                    "snippet-new-btn".to_string(),
                    "+ New Snippet",
                    "New Snippet".to_string(),
                    true,
                    palette,
                    label_style,
                    |app, tx| {
                        app.snippet_editor.reset();
                        tx.scroll_to_bottom_instant("settings-scroll");
                    },
                )),
        );

    if state.snippets.is_empty() {
        list_col = list_col.child(
            el().key("settings-snippets-empty")
                .w_full()
                .px(12.0)
                .py(14.0)
                .radius(8.0)
                .fill(palette.paper)
                .border(1.0, palette.line)
                .child(
                    text("No Snippets yet. Create one below or edit snippets.json directly.")
                        .font(note_style)
                        .color(palette.fg3)
                        .wrap(),
                ),
        );
    } else {
        for s in &state.snippets {
            let trig = s.trigger.clone();
            let trig_edit = s.clone();
            let trig_del = trig.clone();
            let is_editing = state
                .snippet_editor
                .editing_trigger
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case(&trig));
            let preview_line = s.text.lines().next().unwrap_or("").trim();

            list_col = list_col.child(
                row()
                    .key(format!("snippet-row-{trig}"))
                    .w_full()
                    .px(12.0)
                    .py(10.0)
                    .gap(10.0)
                    .radius(8.0)
                    .center_y()
                    .justify_between()
                    .fill(if is_editing {
                        palette.sel
                    } else {
                        palette.paper
                    })
                    .border(
                        1.0,
                        if is_editing {
                            palette.accent
                        } else {
                            palette.line
                        },
                    )
                    .child(
                        col()
                            .gap(2.0)
                            .grow(1.0)
                            .min_w(0.0)
                            .child(
                                row()
                                    .gap(8.0)
                                    .center_y()
                                    .child(text(&s.name).font(label_style).color(palette.fg))
                                    .child(
                                        el().px(6.0).py(1.0).radius(4.0).fill(palette.well).child(
                                            text(format!(";{trig}"))
                                                .font(mono_style)
                                                .color(palette.fg2),
                                        ),
                                    ),
                            )
                            .child(
                                text(preview_line)
                                    .font(note_style)
                                    .color(palette.fg3)
                                    .truncate(),
                            ),
                    )
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(action_pill_tx(
                                format!("snippet-edit-{trig}"),
                                "Edit",
                                format!("Edit snippet {trig}"),
                                true,
                                palette,
                                note_style,
                                move |app, tx| {
                                    app.snippet_editor.load_snippet(&trig_edit);
                                    tx.scroll_to_bottom_instant("settings-scroll");
                                },
                            ))
                            .child(action_pill(
                                format!("snippet-delete-{trig}"),
                                "Delete",
                                format!("Delete snippet {trig}"),
                                true,
                                palette,
                                note_style,
                                move |app| {
                                    if app
                                        .snippet_editor
                                        .editing_trigger
                                        .as_deref()
                                        .is_some_and(|e| e.eq_ignore_ascii_case(&trig_del))
                                    {
                                        app.snippet_editor.reset();
                                    }
                                    let _ = app.delete_snippet(&trig_del);
                                },
                            )),
                    ),
            );
        }
    }

    let ed = &state.snippet_editor;
    let form_title = match &ed.editing_trigger {
        Some(t) => format!("Edit Snippet (;{t})"),
        None => "Create Snippet".to_string(),
    };
    let save_label = if ed.editing_trigger.is_some() {
        "Save Snippet"
    } else {
        "Create Snippet"
    };

    let mut form = col()
        .key("settings-snippet-form")
        .w_full()
        .padding(16.0)
        .gap(10.0)
        .radius(10.0)
        .fill(palette.paper)
        .border(1.0, palette.line)
        .child(text(form_title).font(heading_style).color(palette.fg))
        .child(
            col()
                .gap(4.0)
                .child(
                    text("Trigger (typed after ;)")
                        .font(note_style)
                        .color(palette.fg2),
                )
                .child(field_input(
                    "snippet-form-trigger",
                    &ed.trigger,
                    "thanks",
                    palette,
                    body_style,
                    |app| &mut app.snippet_editor.trigger,
                )),
        )
        .child(
            col()
                .gap(4.0)
                .child(text("Name (optional)").font(note_style).color(palette.fg2))
                .child(field_input(
                    "snippet-form-name",
                    &ed.name,
                    "Thanks so much",
                    palette,
                    body_style,
                    |app| &mut app.snippet_editor.name,
                )),
        )
        .child(
            col()
                .gap(4.0)
                .child(text("Text").font(note_style).color(palette.fg2))
                .child(
                    text_input(&ed.text, body_style)
                        .key("snippet-form-text")
                        .label("Snippet text")
                        .w_full()
                        .min_h(90.0)
                        .px(10.0)
                        .py(7.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.line2)
                        .color(palette.fg)
                        .placeholder("Thanks so much!", palette.fg3)
                        .caret(palette.accent, palette.sel)
                        .return_inserts_newline(true)
                        .on_edit(|app: &mut NormieApp| &mut app.snippet_editor.text),
                ),
        );

    if let Some(ref err) = ed.error {
        form = form.child(
            text(err)
                .key("snippet-form-error")
                .font(note_style)
                .color(palette.ansi[1])
                .wrap(),
        );
    }

    let mut form_actions = row().gap(8.0).child(
        el().key("snippet-form-save")
            .role("button")
            .label(save_label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(14.0)
            .py(7.0)
            .radius(6.0)
            .fill(palette.accent)
            .on_press(|app: &mut NormieApp| {
                let orig = app.snippet_editor.editing_trigger.clone();
                let res = app
                    .snippet_editor
                    .to_snippet()
                    .and_then(|snippet| app.save_snippet(orig.as_deref(), snippet));
                match res {
                    Ok(()) => app.snippet_editor.reset(),
                    Err(err) => app.snippet_editor.error = Some(err),
                }
            })
            .child(text(save_label).font(label_style).color(palette.accent_fg)),
    );
    if ed.editing_trigger.is_some() {
        form_actions = form_actions.child(action_pill(
            "snippet-form-cancel".to_string(),
            "Cancel",
            "Cancel editing Snippet".to_string(),
            true,
            palette,
            label_style,
            |app| {
                app.snippet_editor.reset();
            },
        ));
    }
    form = form.child(form_actions);

    let mut root = col()
        .key("settings-snippets-section")
        .w_full()
        .gap(20.0)
        .child(list_col)
        .child(form);
    if !state.snippet_problems.is_empty() {
        root = root.child(
            text(format!(
                "snippets.json notes: {}",
                state.snippet_problems.join("; ")
            ))
            .font(note_style)
            .color(palette.ansi[1])
            .wrap(),
        );
    }
    root
}

fn identity_editor_panel(
    ed: &crate::app::IdentityEditorState,
    is_compact: bool,
    palette: &ThemePalette,
    heading_style: TextStyle,
    body_style: TextStyle,
    label_style: TextStyle,
    note_style: TextStyle,
) -> El {
    let min_touch = if is_compact { 44.0 } else { 0.0 };
    let mut editor = col()
        .key("identity-editor")
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .radius(10.0)
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .child(
            col()
                .gap(4.0)
                .child(
                    text(format!("Identities for {}", ed.account_email))
                        .font(heading_style)
                        .color(palette.fg)
                        .wrap(),
                )
                .child(
                    text("The first Identity is the default for new mail. The server must allow sending as each address.")
                        .font(note_style)
                        .color(palette.fg3)
                        .wrap(),
                ),
        );

    let can_remove = ed.rows.len() > 1;
    for (idx, row_edit) in ed.rows.iter().enumerate() {
        let is_default = idx == 0;
        let default_btn = el()
            .key(format!("identity-default-{idx}"))
            .role("button")
            .label(if is_default {
                "Default Identity"
            } else {
                "Make Default Identity"
            })
            .focusable(true)
            .cursor(if is_default {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .min_h(min_touch)
            .min_w(min_touch)
            .px(if is_compact { 10.0 } else { 8.0 })
            .py(if is_compact { 10.0 } else { 5.0 })
            .center()
            .radius(5.0)
            .fill(if is_default {
                palette.sel
            } else {
                palette.well
            })
            .border(
                1.0,
                if is_default {
                    palette.accent
                } else {
                    palette.line
                },
            )
            .on_press(move |app: &mut NormieApp| {
                if let Some(ed) = app.identity_editor.as_mut() {
                    ed.make_default(idx);
                }
            })
            .child(
                text(if is_default { "Default" } else { "Set default" })
                    .font(note_style)
                    .color(if is_default {
                        palette.accent
                    } else {
                        palette.fg2
                    }),
            );

        let mut name_input = text_input(&row_edit.name, body_style)
            .key(format!("identity-name-{idx}"))
            .label("Identity display name")
            .min_h(min_touch)
            .px(10.0)
            .py(if is_compact { 10.0 } else { 6.0 })
            .radius(6.0)
            .fill(palette.well)
            .border(1.0, palette.line2)
            .color(palette.fg)
            .placeholder("Name", palette.fg3)
            .caret(palette.accent, palette.sel)
            .single_line()
            .on_edit(move |app: &mut NormieApp| {
                &mut app
                    .identity_editor
                    .as_mut()
                    .expect("identity_editor active")
                    .rows[idx]
                    .name
            });
        if is_compact {
            name_input = name_input.w_full();
        } else {
            name_input = name_input.w(180.0);
        }

        let mut address_input = text_input(&row_edit.address, body_style)
            .key(format!("identity-address-{idx}"))
            .label("Identity email address")
            .min_h(min_touch)
            .px(10.0)
            .py(if is_compact { 10.0 } else { 6.0 })
            .radius(6.0)
            .fill(palette.well)
            .border(1.0, palette.line2)
            .color(palette.fg)
            .placeholder("address@example.com", palette.fg3)
            .caret(palette.accent, palette.sel)
            .single_line()
            .on_edit(move |app: &mut NormieApp| {
                &mut app
                    .identity_editor
                    .as_mut()
                    .expect("identity_editor active")
                    .rows[idx]
                    .address
            });
        if is_compact {
            address_input = address_input.w_full();
        } else {
            address_input = address_input.grow(1.0);
        }

        let remove_btn = action_pill(
            format!("identity-remove-{idx}"),
            "×",
            format!("Remove Identity {}", idx + 1),
            can_remove,
            palette,
            label_style,
            move |app| {
                if let Some(ed) = app.identity_editor.as_mut() {
                    ed.remove_row(idx);
                }
            },
        )
        .min_h(min_touch)
        .min_w(min_touch);

        let row_el = if is_compact {
            col()
                .key(format!("identity-row-{idx}"))
                .w_full()
                .gap(6.0)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(default_btn)
                        .child(remove_btn),
                )
                .child(name_input)
                .child(address_input)
        } else {
            row()
                .key(format!("identity-row-{idx}"))
                .w_full()
                .gap(8.0)
                .center_y()
                .child(default_btn)
                .child(name_input)
                .child(address_input)
                .child(remove_btn)
        };
        editor = editor.child(row_el);
    }

    editor = editor.child(
        row().w_full().child(
            action_pill(
                "identity-add-btn".to_string(),
                "+ Add Identity",
                "Add Identity".to_string(),
                true,
                palette,
                label_style,
                |app| {
                    if let Some(ed) = app.identity_editor.as_mut() {
                        ed.add_row();
                    }
                },
            )
            .min_h(min_touch)
            .min_w(min_touch),
        ),
    );

    if let Some(ref err) = ed.error {
        editor = editor.child(
            text(err)
                .key("identity-editor-error")
                .font(note_style)
                .color(palette.ansi[1])
                .wrap(),
        );
    }

    editor.child(
        row()
            .w_full()
            .justify_end()
            .gap(8.0)
            .child(
                action_pill(
                    "identity-cancel-btn".to_string(),
                    "Cancel",
                    "Cancel editing Identities".to_string(),
                    true,
                    palette,
                    label_style,
                    |app| {
                        app.identity_editor = None;
                    },
                )
                .min_h(min_touch)
                .min_w(min_touch),
            )
            .child(
                el().key("identity-save-btn")
                    .role("button")
                    .label("Save Identities")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .min_h(min_touch)
                    .min_w(min_touch)
                    .px(14.0)
                    .py(if is_compact { 10.0 } else { 6.0 })
                    .center()
                    .radius(6.0)
                    .fill(palette.accent)
                    .on_press(|app: &mut NormieApp| {
                        let _ = app.save_identity_editor();
                    })
                    .child(text("Save").font(label_style).color(palette.accent_fg)),
            ),
    )
}

#[cfg(target_os = "macos")]
fn general_tab(
    state: &NormieApp,
    palette: &ThemePalette,
    heading_style: TextStyle,
    body_style: TextStyle,
    label_style: TextStyle,
    note_style: TextStyle,
) -> El {
    let login_note = login_item_note(state.login_item_status, state.login_item_note.as_deref());
    let mut login_controls = row().gap(10.0).center_y();
    if state.login_item_status == LoginItemStatus::RequiresApproval {
        login_controls = login_controls.child(action_pill(
            "settings-login-open-system".to_string(),
            "Open System Settings…",
            "Open Login Items in System Settings".to_string(),
            true,
            palette,
            label_style,
            |app| {
                app.open_login_item_settings();
            },
        ));
    }
    login_controls = login_controls.child(switch_control_sized(
        false,
        "settings-launch-at-login",
        "Launch at login",
        state.login_item_status.is_enabled(),
        palette,
        |app, _tx| {
            app.toggle_launch_at_login();
        },
    ));

    let root = col().gap(24.0).child(
        col()
            .gap(12.0)
            .child(text("Startup").font(heading_style).color(palette.fg))
            .child(setting_row(
                "Launch at login",
                Some(&login_note),
                login_controls,
                palette,
                body_style,
                note_style,
            )),
    );

    let running_version = &state.updater.config().current_version;
    let status_text = state
        .update_note
        .clone()
        .unwrap_or_else(|| update_note(&state.update_state, running_version));

    let (btn_key, btn_label, is_install) = match &state.update_state {
        UpdateState::ReadyToRestart { .. } => {
            ("settings-update-install", "Restart to Update", true)
        }
        UpdateState::ManualDownload { .. } => ("settings-update-download", "Download update", true),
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
        .fill(if is_install {
            palette.sel
        } else {
            palette.well
        })
        .border(
            1.0,
            if is_install {
                palette.accent
            } else {
                palette.line
            },
        )
        .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
            if is_install {
                app.install_or_download_update(Some(tx));
            } else {
                app.check_for_updates(Some(tx));
            }
        })
        .child(text(btn_label).font(label_style).color(if is_install {
            palette.accent
        } else {
            palette.fg
        }));

    root.child(
        col()
            .gap(12.0)
            .child(text("Updates").font(heading_style).color(palette.fg))
            .child(setting_row(
                &format!("Normie {running_version}"),
                Some(&status_text),
                action_btn,
                palette,
                body_style,
                note_style,
            )),
    )
}

fn describe_split_entry(entry: &SplitEntry) -> String {
    if SplitEntry::is_built_in_id(&entry.id) {
        return match entry.id.as_str() {
            "inbox" => "Built-in · All awake Threads (always first)".to_string(),
            "accounts" => "Built-in · One tab per Account".to_string(),
            _ => "Built-in".to_string(),
        };
    }
    let mut parts = Vec::new();
    if let Some(ref from) = entry.from {
        parts.push(format!("from {}", from.to_csv()));
    }
    if let Some(ref acct) = entry.account {
        parts.push(format!("account {acct}"));
    }
    if let Some(ref lbl) = entry.label {
        parts.push(format!("label {}", lbl.to_csv()));
    }
    match entry.newsletter {
        Some(true) => parts.push("newsletters only".to_string()),
        Some(false) => parts.push("exclude newsletters".to_string()),
        None => {}
    }
    match entry.vip {
        Some(true) => parts.push("VIP only".to_string()),
        Some(false) => parts.push("exclude VIP".to_string()),
        None => {}
    }
    if parts.is_empty() {
        "All awake Threads".to_string()
    } else {
        parts.join(" · ")
    }
}

fn action_pill_tx(
    key: String,
    label: &str,
    a11y: String,
    enabled: bool,
    palette: &ThemePalette,
    note_style: TextStyle,
    on_press: impl Fn(&mut NormieApp, &mut Tx) + 'static,
) -> El {
    let mut btn = el()
        .key(key)
        .role("button")
        .label(a11y)
        .focusable(enabled)
        .disabled(!enabled)
        .cursor(if enabled {
            Cursor::Pointer
        } else {
            Cursor::Default
        })
        .px(8.0)
        .py(4.0)
        .radius(5.0)
        .fill(palette.well)
        .border(1.0, palette.line)
        .child(
            text(label)
                .font(note_style)
                .color(if enabled { palette.fg } else { palette.fg3 }),
        );
    if enabled {
        btn = btn.on_press(on_press);
    }
    btn
}

fn action_pill(
    key: String,
    label: &str,
    a11y: String,
    enabled: bool,
    palette: &ThemePalette,
    note_style: TextStyle,
    on_press: impl Fn(&mut NormieApp) + 'static,
) -> El {
    action_pill_tx(
        key,
        label,
        a11y,
        enabled,
        palette,
        note_style,
        move |app, _tx| {
            on_press(app);
        },
    )
}

fn field_input_sized(
    is_compact: bool,
    key: &'static str,
    edit: &TextEdit,
    placeholder: &'static str,
    palette: &ThemePalette,
    body_style: TextStyle,
    selector: fn(&mut NormieApp) -> &mut TextEdit,
) -> El {
    let mut inp = text_input(edit, body_style)
        .key(key)
        .label(placeholder)
        .w_full()
        .px(10.0)
        .py(if is_compact { 10.0 } else { 7.0 })
        .radius(6.0)
        .fill(palette.well)
        .border(1.0, palette.line2)
        .color(palette.fg)
        .placeholder(placeholder, palette.fg3)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(selector);
    if is_compact {
        inp = inp.min_h(44.0);
    }
    inp
}

#[cfg(not(target_os = "ios"))]
fn field_input(
    key: &'static str,
    edit: &TextEdit,
    placeholder: &'static str,
    palette: &ThemePalette,
    body_style: TextStyle,
    selector: fn(&mut NormieApp) -> &mut TextEdit,
) -> El {
    field_input_sized(false, key, edit, placeholder, palette, body_style, selector)
}

fn splits_tab(
    state: &NormieApp,
    is_compact: bool,
    palette: &ThemePalette,
    heading_style: TextStyle,
    body_style: TextStyle,
    label_style: TextStyle,
    note_style: TextStyle,
) -> El {
    let is_mobile = is_compact || cfg!(target_os = "ios");
    let min_touch = if is_compact { 44.0 } else { 0.0 };
    let mut header_row = row().w_full().gap(12.0).justify_between().center_y().child(
        col()
            .grow(1.0)
            .min_w(0.0)
            .gap(2.0)
            .child(text("Splits").font(heading_style).color(palette.fg))
            .child(
                text(if is_mobile {
                    "Choose which Splits notify you and their tab order."
                } else {
                    "Tabs over the Unified Inbox, saved to splits.json."
                })
                .font(note_style)
                .color(palette.fg3)
                .wrap(),
            ),
    );
    if !is_mobile {
        header_row = header_row.child(
            action_pill_tx(
                "split-new-btn".to_string(),
                "+ New Split",
                "New Split".to_string(),
                true,
                palette,
                label_style,
                |app, tx| {
                    app.split_editor.reset();
                    tx.scroll_to_bottom_instant("settings-scroll");
                },
            )
            .min_h(min_touch)
            .min_w(min_touch)
            .center(),
        );
    }
    let mut list_col = col()
        .key("settings-splits-list")
        .w_full()
        .gap(8.0)
        .child(header_row);

    let min_movable = usize::from(state.split_entries.first().is_some_and(|e| e.id == "inbox"));
    let last_idx = state.split_entries.len().saturating_sub(1);

    for (idx, entry) in state.split_entries.iter().enumerate() {
        let id = entry.id.clone();
        let display_name = entry
            .name
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| SplitEntry::default_name_for(&entry.id).to_string());
        let is_inbox = entry.id == "inbox";
        let can_up = !is_inbox && idx > min_movable;
        let can_down = !is_inbox && idx < last_idx;
        let can_delete = !is_inbox;
        let is_editing = state.split_editor.editing_id.as_deref() == Some(entry.id.as_str());
        let notify_on = entry.notify.unwrap_or(entry.id == "important");

        let mut meta = describe_split_entry(entry);
        if notify_on {
            meta.push_str(" · Notify");
        }

        let id_notify = id.clone();
        let id_up = id.clone();
        let id_down = id.clone();
        let entry_edit = entry.clone();
        let id_del = id.clone();

        let notify_toggle = switch_control_sized(
            is_compact,
            format!("split-notify-{id}"),
            format!("Notify on new mail in {display_name}"),
            notify_on,
            palette,
            move |app, _tx| {
                app.toggle_split_notify(&id_notify);
            },
        );

        let info_col = col()
            .gap(2.0)
            .grow(1.0)
            .min_w(0.0)
            .child(
                text(display_name.clone())
                    .font(label_style)
                    .color(palette.fg)
                    .wrap(),
            )
            .child(text(meta).font(note_style).color(palette.fg3).wrap());

        let up_btn = action_pill(
            format!("split-up-{id}"),
            "↑",
            format!("Move {display_name} up"),
            can_up,
            palette,
            note_style,
            move |app| {
                app.move_split(&id_up, -1);
            },
        )
        .min_h(min_touch)
        .min_w(min_touch)
        .center();
        let down_btn = action_pill(
            format!("split-down-{id}"),
            "↓",
            format!("Move {display_name} down"),
            can_down,
            palette,
            note_style,
            move |app| {
                app.move_split(&id_down, 1);
            },
        )
        .min_h(min_touch)
        .min_w(min_touch)
        .center();
        let edit_btn = action_pill_tx(
            format!("split-edit-{id}"),
            "Edit",
            format!("Edit {display_name}"),
            true,
            palette,
            note_style,
            move |app, tx| {
                app.split_editor.load_entry(&entry_edit);
                tx.scroll_to_bottom_instant("settings-scroll");
            },
        )
        .min_h(min_touch)
        .min_w(min_touch)
        .center();
        let del_btn = action_pill(
            format!("split-delete-{id}"),
            "Delete",
            format!("Delete {display_name}"),
            can_delete,
            palette,
            note_style,
            move |app| {
                if app.split_editor.editing_id.as_deref() == Some(id_del.as_str()) {
                    app.split_editor.reset();
                }
                app.delete_split(&id_del);
            },
        )
        .min_h(min_touch)
        .min_w(min_touch)
        .center();

        let card_el = if is_compact {
            col()
                .key(format!("split-row-{id}"))
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(10.0)
                .radius(8.0)
                .fill(if is_editing {
                    palette.sel
                } else {
                    palette.paper
                })
                .border(
                    1.0,
                    if is_editing {
                        palette.accent
                    } else {
                        palette.line
                    },
                )
                .child(
                    row()
                        .w_full()
                        .gap(10.0)
                        .center_y()
                        .justify_between()
                        .child(info_col)
                        .child(
                            row()
                                .gap(6.0)
                                .center_y()
                                .child(text("Notify").font(note_style).color(palette.fg3))
                                .child(notify_toggle),
                        ),
                )
                .child({
                    let mut actions = row()
                        .w_full()
                        .flex_wrap()
                        .gap(6.0)
                        .center_y()
                        .child(up_btn)
                        .child(down_btn);
                    if !is_mobile {
                        actions = actions.child(edit_btn).child(del_btn);
                    }
                    actions
                })
        } else {
            row()
                .key(format!("split-row-{id}"))
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(10.0)
                .radius(8.0)
                .center_y()
                .justify_between()
                .fill(if is_editing {
                    palette.sel
                } else {
                    palette.paper
                })
                .border(
                    1.0,
                    if is_editing {
                        palette.accent
                    } else {
                        palette.line
                    },
                )
                .child(info_col)
                .child({
                    let mut actions = row()
                        .gap(6.0)
                        .center_y()
                        .child(notify_toggle)
                        .child(up_btn)
                        .child(down_btn);
                    if !is_mobile {
                        actions = actions.child(edit_btn).child(del_btn);
                    }
                    actions
                })
        };
        list_col = list_col.child(card_el);
    }

    list_col = list_col.child(
        row()
            .key("split-row-snoozed")
            .w_full()
            .px(12.0)
            .py(10.0)
            .radius(8.0)
            .center_y()
            .justify_between()
            .fill(palette.paper)
            .border(1.0, palette.line)
            .child(
                col()
                    .gap(2.0)
                    .child(text("Snoozed").font(label_style).color(palette.fg2))
                    .child(
                        text("Built-in · Snoozed Threads (always last)")
                            .font(note_style)
                            .color(palette.fg3)
                            .wrap(),
                    ),
            ),
    );

    let ed = &state.split_editor;
    let is_editing_builtin = ed
        .editing_id
        .as_deref()
        .is_some_and(SplitEntry::is_built_in_id);
    let form_title = match &ed.editing_id {
        Some(id) => format!("Edit Split ({id})"),
        None => "Create Split".to_string(),
    };

    let mut form = col()
        .key("settings-split-form")
        .w_full()
        .padding(16.0)
        .gap(10.0)
        .radius(10.0)
        .fill(palette.paper)
        .border(1.0, palette.line)
        .child(text(form_title).font(heading_style).color(palette.fg))
        .child(
            col()
                .gap(4.0)
                .child(text("Name").font(note_style).color(palette.fg2))
                .child(field_input_sized(
                    is_compact,
                    "split-form-name",
                    &ed.name,
                    "Work, Clients, Travel…",
                    palette,
                    body_style,
                    |app| &mut app.split_editor.name,
                )),
        );

    if !is_editing_builtin {
        form = form
            .child(
                col()
                    .gap(4.0)
                    .child(
                        text("From (sender addresses or @domains, comma-separated)")
                            .font(note_style)
                            .color(palette.fg2)
                            .wrap(),
                    )
                    .child(field_input_sized(
                        is_compact,
                        "split-form-from",
                        &ed.from,
                        "@acme.com, boss@elsewhere.com",
                        palette,
                        body_style,
                        |app| &mut app.split_editor.from,
                    )),
            )
            .child(
                col()
                    .gap(4.0)
                    .child(
                        text("Label (Label names, comma-separated)")
                            .font(note_style)
                            .color(palette.fg2)
                            .wrap(),
                    )
                    .child(field_input_sized(
                        is_compact,
                        "split-form-label",
                        &ed.label,
                        "Receipts, Travel",
                        palette,
                        body_style,
                        |app| &mut app.split_editor.label,
                    )),
            );

        if !state.accounts.is_empty() {
            let mut acct_bar = row().key("split-form-account").flex_wrap().gap(6.0);
            let any_acct = ed.account.is_none();
            acct_bar = acct_bar.child(
                action_pill(
                    "split-form-account-any".to_string(),
                    "Any Account",
                    "Any Account".to_string(),
                    true,
                    palette,
                    note_style,
                    |app| {
                        app.split_editor.account = None;
                    },
                )
                .min_h(min_touch)
                .min_w(min_touch)
                .center()
                .fill(if any_acct { palette.sel } else { palette.well }),
            );

            for acct in &state.accounts {
                let selected = ed.account.as_deref() == Some(acct.id.as_str())
                    || ed.account.as_deref() == Some(acct.email.as_str());
                let acct_id = acct.id.clone();
                let acct_email = acct.email.clone();
                acct_bar = acct_bar.child(
                    action_pill(
                        format!("split-form-account-{}", acct.id),
                        &acct.email,
                        format!("Account {acct_email}"),
                        true,
                        palette,
                        note_style,
                        move |app| {
                            app.split_editor.account = Some(acct_id.clone());
                        },
                    )
                    .min_h(min_touch)
                    .min_w(min_touch)
                    .center()
                    .fill(if selected { palette.sel } else { palette.well }),
                );
            }
            form = form.child(
                col()
                    .gap(4.0)
                    .child(text("Account").font(note_style).color(palette.fg2))
                    .child(acct_bar),
            );
        }

        form = form
            .child(setting_row_responsive(
                is_compact,
                "Newsletter",
                None,
                segmented_responsive(
                    is_compact,
                    "split-form-newsletter",
                    palette,
                    [
                        ("split-form-newsletter-any", "Any", TriRule::Any),
                        ("split-form-newsletter-yes", "Only", TriRule::Only),
                        ("split-form-newsletter-no", "Exclude", TriRule::Exclude),
                    ],
                    ed.newsletter,
                    label_style,
                    |app, _tx, val| {
                        app.split_editor.newsletter = val;
                    },
                ),
                palette,
                body_style,
                note_style,
            ))
            .child(setting_row_responsive(
                is_compact,
                "VIP",
                None,
                segmented_responsive(
                    is_compact,
                    "split-form-vip",
                    palette,
                    [
                        ("split-form-vip-any", "Any", TriRule::Any),
                        ("split-form-vip-yes", "Only", TriRule::Only),
                        ("split-form-vip-no", "Exclude", TriRule::Exclude),
                    ],
                    ed.vip,
                    label_style,
                    |app, _tx, val| {
                        app.split_editor.vip = val;
                    },
                ),
                palette,
                body_style,
                note_style,
            ));
    } else {
        form = form.child(
            text("Built-in Split rules are fixed; you can rename it or toggle notifications.")
                .font(note_style)
                .color(palette.fg3)
                .wrap(),
        );
    }

    form = form.child(setting_switch_row(
        is_compact,
        "Notify on new mail",
        None,
        switch_control_sized(
            is_compact,
            "split-form-notify",
            "Notify on new mail",
            ed.notify,
            palette,
            |app, _tx| {
                app.split_editor.notify = !app.split_editor.notify;
            },
        ),
        palette,
        body_style,
        note_style,
    ));

    if let Some(ref err) = ed.error {
        form = form.child(
            text(err)
                .key("split-form-error")
                .font(note_style)
                .color(palette.ansi[1])
                .wrap(),
        );
    }

    let save_label = if ed.editing_id.is_some() {
        "Save Split"
    } else {
        "Create Split"
    };
    let mut form_actions = row().gap(8.0).child(
        el().key("split-form-save")
            .role("button")
            .label(save_label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .min_h(min_touch)
            .min_w(min_touch)
            .px(14.0)
            .py(if is_compact { 10.0 } else { 7.0 })
            .center()
            .radius(6.0)
            .fill(palette.accent)
            .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                let res = app.split_editor.to_entry().and_then(|entry| {
                    if let Some(orig) = app.split_editor.editing_id.clone() {
                        app.update_split(&orig, entry)
                    } else {
                        app.create_split(entry)
                    }
                });
                match res {
                    Ok(()) => {
                        app.split_editor.reset();
                        tx.scroll_to_instant("settings-scroll", 0.0, 0.0);
                    }
                    Err(err) => app.split_editor.error = Some(err),
                }
            })
            .child(text(save_label).font(label_style).color(palette.accent_fg)),
    );
    if ed.editing_id.is_some() {
        form_actions = form_actions.child(
            action_pill(
                "split-form-cancel".to_string(),
                "Cancel",
                "Cancel editing Split".to_string(),
                true,
                palette,
                label_style,
                |app| {
                    app.split_editor.reset();
                },
            )
            .min_h(min_touch)
            .min_w(min_touch)
            .center(),
        );
    }
    form = form.child(form_actions);

    let mut root = col().w_full().gap(20.0).child(list_col);
    if !is_mobile {
        root = root.child(form);
    }
    if !state.split_problems.is_empty() {
        root = root.child(
            text(format!(
                "splits.json notes: {}",
                state.split_problems.join("; ")
            ))
            .font(note_style)
            .color(palette.ansi[1])
            .wrap(),
        );
    }
    root
}

#[derive(Clone, Copy)]
struct SettingsStyles {
    heading: TextStyle,
    body: TextStyle,
    label: TextStyle,
    note: TextStyle,
}

fn appearance_tab(
    state: &NormieApp,
    is_compact: bool,
    show_width: bool,
    palette: &ThemePalette,
    system_dark: bool,
    styles: SettingsStyles,
) -> El {
    let heading_style = styles.heading;
    let body_style = styles.body;
    let label_style = styles.label;
    let note_style = styles.note;
    let a = &state.appearance;

    // 1. Text and layout section
    let family_row = setting_row_responsive(
        is_compact,
        "Typeface",
        None,
        segmented_responsive(
            is_compact,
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

    let font_row = setting_row_responsive(
        is_compact,
        "Font",
        None,
        segmented_responsive(
            is_compact,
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

    let size_row = setting_row_responsive(
        is_compact,
        "Text size",
        None,
        size_segmented(a.size, is_compact, palette),
        palette,
        body_style,
        note_style,
    );

    let density_row = setting_row_responsive(
        is_compact,
        "Row height",
        None,
        segmented_responsive(
            is_compact,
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

    let mut width_row = show_width.then(|| {
        setting_row(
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
        )
    });

    let motion_row = setting_switch_row(
        is_compact,
        "Reduce motion",
        Some("No sliding or fading, even when your system allows it."),
        switch_control_sized(
            is_compact,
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

    let mut look_section = col()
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
        .child(density_row);
    if !(is_compact || cfg!(target_os = "ios"))
        && let Some(width_ctrl) = width_row.take()
    {
        look_section = look_section.child(width_ctrl);
    }
    look_section = look_section.child(motion_row);

    // 2. Theme section: 3-way Color Mode + diagonal split Theme picker grid
    let mode_row = setting_row_responsive(
        is_compact,
        "Color mode",
        Some("Light, dark, or match your system."),
        segmented_responsive(
            is_compact,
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

    let theme_ids: Vec<String> = state
        .theme_list
        .themes
        .iter()
        .map(|t| t.id.clone())
        .collect();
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
        .child(grid);

    if !cfg!(target_os = "ios") {
        theme_section = theme_section.child(
            text("More themes: put VS Code themes in the themes directory in Normie's data directory.")
                .font(note_style)
                .color(palette.fg3)
                .wrap(),
        );
    }

    if !state.theme_list.problems.is_empty() {
        theme_section = theme_section.child(
            text(format!(
                "Ignored invalid theme(s): {}",
                state.theme_list.problems.join("; ")
            ))
            .font(note_style)
            .color(palette.ansi[1])
            .wrap(),
        );
    }

    if is_compact || cfg!(target_os = "ios") {
        let mut mobile_col = col().w_full().gap(28.0).child(theme_section);
        if let Some(width_ctrl) = width_row {
            mobile_col = mobile_col.child(
                col()
                    .key("settings-section-layout")
                    .w_full()
                    .gap(14.0)
                    .child(text("Layout").font(heading_style).color(palette.fg))
                    .child(width_ctrl),
            );
        }
        mobile_col
    } else {
        col()
            .w_full()
            .gap(28.0)
            .child(look_section)
            .child(theme_section)
    }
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

fn setting_row_responsive(
    is_compact: bool,
    label: &str,
    note: Option<&str>,
    control: El,
    palette: &ThemePalette,
    body_style: TextStyle,
    note_style: TextStyle,
) -> El {
    let mut left = col()
        .gap(2.0)
        .child(text(label).font(body_style).color(palette.fg).wrap());
    if let Some(n) = note {
        left = left.child(text(n).font(note_style).color(palette.fg3).wrap());
    }
    if is_compact {
        col().w_full().gap(8.0).child(left).child(control)
    } else {
        row()
            .w_full()
            .min_h(32.0)
            .gap(16.0)
            .center_y()
            .justify_between()
            .child(left)
            .child(control)
    }
}

fn setting_switch_row(
    is_compact: bool,
    label: &str,
    note: Option<&str>,
    control: El,
    palette: &ThemePalette,
    body_style: TextStyle,
    note_style: TextStyle,
) -> El {
    let mut left = col()
        .gap(2.0)
        .child(text(label).font(body_style).color(palette.fg).wrap());
    if let Some(n) = note {
        left = left.child(text(n).font(note_style).color(palette.fg3).wrap());
    }
    if is_compact {
        left = left.grow(1.0).min_w(0.0);
    }
    row()
        .w_full()
        .min_h(if is_compact { 44.0 } else { 32.0 })
        .gap(if is_compact { 12.0 } else { 16.0 })
        .center_y()
        .justify_between()
        .child(left)
        .child(control)
}

fn setting_row(
    label: &str,
    note: Option<&str>,
    control: El,
    palette: &ThemePalette,
    body_style: TextStyle,
    note_style: TextStyle,
) -> El {
    setting_row_responsive(false, label, note, control, palette, body_style, note_style)
}

fn segmented_responsive<T: Copy + PartialEq + 'static>(
    is_compact: bool,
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
        .gap(if is_compact { 4.0 } else { 2.0 })
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.line);
    if is_compact {
        container = container.w_full().flex_wrap();
    }

    for (item_key, label, value) in options {
        let selected = value == current;
        let cb = on_pick.clone();
        let mut item = el()
            .key(item_key)
            .role("radio")
            .label(label)
            .checked(selected)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(if is_compact { 12.0 } else { 10.0 })
            .py(if is_compact { 10.0 } else { 4.0 })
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
            .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                cb(app, tx, value);
            })
            .child(text(label).font(label_style).color(if selected {
                palette.fg
            } else {
                palette.fg2
            }));
        if is_compact {
            item = item.min_h(44.0).min_w(44.0);
        }
        container = container.child(item);
    }
    container
}

fn segmented<T: Copy + PartialEq + 'static>(
    key: &'static str,
    palette: &ThemePalette,
    options: impl IntoIterator<Item = (&'static str, &'static str, T)>,
    current: T,
    label_style: TextStyle,
    on_pick: impl Fn(&mut NormieApp, &mut Tx, T) + Clone + 'static,
) -> El {
    segmented_responsive(false, key, palette, options, current, label_style, on_pick)
}

fn size_segmented(current: u16, is_compact: bool, palette: &ThemePalette) -> El {
    let mut container = row()
        .key("settings-size")
        .role("radiogroup")
        .padding(3.0)
        .gap(if is_compact { 4.0 } else { 2.0 })
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.line);
    if is_compact {
        container = container.w_full().flex_wrap();
    }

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
        let (w, h) = if is_compact {
            (44.0, 44.0)
        } else {
            (28.0, 26.0)
        };
        container = container.child(
            el().key(key)
                .role("radio")
                .label(name)
                .checked(selected)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .w(w)
                .h(h)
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
                .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                    let mut next = app.appearance.clone();
                    next.size = size;
                    app.set_appearance(next, Some(tx));
                })
                .child(text("A").font(glyph_style).color(if selected {
                    palette.fg
                } else {
                    palette.fg2
                })),
        );
    }
    container
}

fn switch_control_sized(
    is_compact: bool,
    key: impl Into<String>,
    label: impl Into<String>,
    checked: bool,
    palette: &ThemePalette,
    on_toggle: impl Fn(&mut NormieApp, &mut Tx) + 'static,
) -> El {
    let thumb_offset = if checked { 14.0 } else { 0.0 };
    let track = row()
        .w(34.0)
        .h(20.0)
        .padding(2.0)
        .radius(10.0)
        .fill(if checked {
            palette.accent
        } else {
            palette.line2
        })
        .child(
            el().ml(thumb_offset)
                .size(16.0, 16.0)
                .radius(8.0)
                .fill(palette.paper),
        );
    let mut ctrl = el()
        .key(key.into())
        .role("switch")
        .label(label)
        .checked(checked)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .center()
        .on_press(on_toggle)
        .child(track);
    if is_compact {
        ctrl = ctrl.min_w(44.0).min_h(44.0);
    }
    ctrl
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
        .checked(is_selected)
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
        .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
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
            shape = emit_poly(
                shape,
                &circle_poly(pad + 7.0, ry + row_h * 0.5, 2.0, 8),
                p.accent,
            );
        }
        let from_x = pad + 14.0;
        let from_w = (inner_w - 18.0) * 0.26;
        let bar_y = ry + (row_h - 4.0) * 0.5;
        shape = emit_poly(shape, &rect_poly(from_x, bar_y, from_w, 4.0), p.fg);

        let subj_x = from_x + from_w + 5.0;
        let avail_subj = (pad + inner_w - 5.0 - subj_x).max(4.0);
        let subj_w = if r == 2 {
            avail_subj * 0.45
        } else {
            avail_subj
        };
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
