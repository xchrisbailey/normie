//! Add `Account` and `needs-sign-in` re-authentication modal UI (`Gmail` OAuth2 PKCE, `iCloud`, and generic `IMAP+SMTP`).

use crate::app::NormieApp;
use crate::ui::inbox::{is_compact_viewport, is_wide_touch_viewport};
use crate::ui::theme::ThemePalette;
use normie_core::domain::AccountId;
use normie_core::safe_storage::AccountRecord;
use normie_sync::accounts::{
    AccountSetupError, PasswordAccountInput, PasswordAccountSettings, PasswordProvider,
    SecurityMode, ServerEndpointInput,
};
use rune::{
    Color, Cursor, Cx, El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el,
    row, text, text_input,
};

/// Provider mode selected in the Add `Account` modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AddAccountMode {
    Gmail,
    #[default]
    Icloud,
    Imap,
}

/// Interactive state for the Add / Re-auth `Account` modal.
#[derive(Debug, Clone)]
pub struct AddAccountState {
    pub open: bool,
    pub mode: AddAccountMode,
    pub reauth_account_id: Option<AccountId>,
    pub reauth_email: Option<String>,
    pub email: TextEdit,
    pub user: TextEdit,
    pub password: TextEdit,
    pub imap_host: TextEdit,
    pub imap_port: TextEdit,
    pub imap_security: SecurityMode,
    pub smtp_host: TextEdit,
    pub smtp_port: TextEdit,
    pub smtp_security: SecurityMode,
    pub saves_sent: bool,
    pub busy: bool,
    pub error: Option<String>,
    pub error_field: Option<String>,
}

impl Default for AddAccountState {
    fn default() -> Self {
        Self {
            open: false,
            mode: AddAccountMode::Icloud,
            reauth_account_id: None,
            reauth_email: None,
            email: TextEdit::new(""),
            user: TextEdit::new(""),
            password: TextEdit::new("").secure(),
            imap_host: TextEdit::new(""),
            imap_port: TextEdit::new("993"),
            imap_security: SecurityMode::Tls,
            smtp_host: TextEdit::new(""),
            smtp_port: TextEdit::new("587"),
            smtp_security: SecurityMode::StartTls,
            saves_sent: false,
            busy: false,
            error: None,
            error_field: None,
        }
    }
}

impl AddAccountState {
    /// Opens the modal cleanly for adding a new `Account` with `mode`.
    pub fn open_new(&mut self, mode: AddAccountMode) {
        *self = Self {
            open: true,
            mode,
            ..Self::default()
        };
    }

    /// Opens the modal prefilled to re-authenticate an existing password `Account`.
    pub fn open_reauth(&mut self, record: &AccountRecord) {
        let parsed = record
            .settings
            .as_ref()
            .and_then(|v| serde_json::from_value::<PasswordAccountSettings>(v.clone()).ok());
        let mode = match parsed.as_ref().map(|s| s.provider) {
            Some(PasswordProvider::Icloud) => AddAccountMode::Icloud,
            _ => AddAccountMode::Imap,
        };
        let (user_text, imap_host, imap_port, imap_sec, smtp_host, smtp_port, smtp_sec, saves_sent) =
            if let Some(s) = parsed {
                let user_val = if s.user == s.email {
                    String::new()
                } else {
                    s.user
                };
                (
                    user_val,
                    s.imap.host,
                    s.imap.port.to_string(),
                    s.imap.security,
                    s.smtp.host,
                    s.smtp.port.to_string(),
                    s.smtp.security,
                    s.saves_sent,
                )
            } else {
                (
                    String::new(),
                    String::new(),
                    "993".to_string(),
                    SecurityMode::Tls,
                    String::new(),
                    "587".to_string(),
                    SecurityMode::StartTls,
                    false,
                )
            };

        *self = Self {
            open: true,
            mode,
            reauth_account_id: Some(record.id.clone()),
            reauth_email: Some(record.email.clone()),
            email: TextEdit::new(&record.email),
            user: TextEdit::new(&user_text),
            password: TextEdit::new("").secure(),
            imap_host: TextEdit::new(&imap_host),
            imap_port: TextEdit::new(&imap_port),
            imap_security: imap_sec,
            smtp_host: TextEdit::new(&smtp_host),
            smtp_port: TextEdit::new(&smtp_port),
            smtp_security: smtp_sec,
            saves_sent,
            busy: false,
            error: None,
            error_field: None,
        };
    }

    /// Closes the modal and clears sensitive password text and transient errors.
    pub fn close(&mut self) {
        self.open = false;
        self.reauth_account_id = None;
        self.reauth_email = None;
        self.password = TextEdit::new("").secure();
        self.busy = false;
        self.error = None;
        self.error_field = None;
    }

    /// Builds a [`PasswordAccountInput`] from the current form fields.
    pub fn to_password_input(&self) -> Result<PasswordAccountInput, AccountSetupError> {
        let provider = match self.mode {
            AddAccountMode::Icloud => PasswordProvider::Icloud,
            AddAccountMode::Imap => PasswordProvider::Imap,
            AddAccountMode::Gmail => {
                return Err(AccountSetupError::Verify(
                    "Gmail uses Google OAuth2 sign-in.".to_string(),
                ));
            }
        };

        if provider == PasswordProvider::Icloud {
            return Ok(PasswordAccountInput {
                provider,
                email: self.email.text.clone(),
                user: None,
                password: self.password.text.clone(),
                imap: None,
                smtp: None,
                saves_sent: false,
            });
        }

        let imap_port = parse_port(&self.imap_port.text, "IMAP", "imap.port")?;
        let smtp_port = parse_port(&self.smtp_port.text, "SMTP", "smtp.port")?;
        let user = self.user.text.trim();

        Ok(PasswordAccountInput {
            provider,
            email: self.email.text.clone(),
            user: (!user.is_empty()).then(|| user.to_string()),
            password: self.password.text.clone(),
            imap: Some(ServerEndpointInput {
                host: self.imap_host.text.clone(),
                port: imap_port,
                security: self.imap_security,
            }),
            smtp: Some(ServerEndpointInput {
                host: self.smtp_host.text.clone(),
                port: smtp_port,
                security: self.smtp_security,
            }),
            saves_sent: self.saves_sent,
        })
    }
}

fn parse_port(raw: &str, kind: &str, field: &str) -> Result<u16, AccountSetupError> {
    let trimmed = raw.trim();
    let parsed = trimmed.parse::<u16>().ok().filter(|&p| p >= 1);
    parsed.ok_or_else(|| AccountSetupError::Field {
        field: field.to_string(),
        message: format!("The {kind} port is a number from 1 to 65535."),
    })
}

/// Renders the Add / Re-auth `Account` modal overlay.
pub fn view(state: &NormieApp, cx: &Cx<NormieApp>, palette: &ThemePalette) -> El {
    let f = &state.add_account;
    let base_size = f32::from(state.appearance.size);
    let title_style = TextStyle::new(base_size + 2.0, 600.0).family(Family::Sans);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let label_style = TextStyle::new(base_size, 500.0).family(Family::Sans);
    let note_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);
    let [safe_top, safe_right, safe_bottom, safe_left] = cx.safe_area();
    let bottom_pad = safe_bottom.max(cx.keyboard_inset());
    let is_compact = is_compact_viewport(cx) || cx.window_size().0 < 600.0;
    let is_wide_touch = is_wide_touch_viewport(cx);
    let is_narrow = is_compact && !is_wide_touch;
    let min_touch = if is_compact { 44.0 } else { 0.0 };
    let body_max_h = (cx.window_size().1 - safe_top - bottom_pad - 200.0).max(110.0);

    let title = if let Some(ref email) = f.reauth_email {
        format!("Sign in to {email} again")
    } else {
        match f.mode {
            AddAccountMode::Gmail => "Add Gmail Account".to_string(),
            AddAccountMode::Icloud => "Add iCloud Account".to_string(),
            AddAccountMode::Imap => "Add IMAP Account".to_string(),
        }
    };

    let mut card = col()
        .key("add-account-modal")
        .role("dialog")
        .label(title.clone())
        .w_full();
    if is_narrow {
        card = card.h_full().padding(14.0).gap(12.0).fill(palette.ground);
    } else {
        card = card
            .max_w(if is_wide_touch { 540.0 } else { 500.0 })
            .max_h_full()
            .padding(if is_compact { 16.0 } else { 20.0 })
            .gap(12.0)
            .radius(12.0)
            .fill(palette.paper)
            .border(1.0, palette.line2);
    }
    card = card
        .focusable(true)
        .modal_tx(true, |app: &mut NormieApp, _tx| {
            if !app.add_account.busy {
                app.add_account.close();
            }
        })
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, _tx: &mut Tx| {
            if matches!(ev.key, Key::Escape) && !app.add_account.busy {
                app.add_account.close();
                return true;
            }
            false
        })
        .child(
            row()
                .key("add-account-header")
                .w_full()
                .justify_between()
                .center_y()
                .child(text(title).font(title_style).color(palette.fg)),
        );

    if f.reauth_account_id.is_none() {
        let mut mode_bar = row().key("add-account-mode-tabs").role("tablist").gap(6.0);
        for (mode, key, label) in [
            (AddAccountMode::Gmail, "add-account-mode-gmail", "Gmail"),
            (AddAccountMode::Icloud, "add-account-mode-icloud", "iCloud"),
            (AddAccountMode::Imap, "add-account-mode-imap", "IMAP / SMTP"),
        ] {
            let active = f.mode == mode;
            mode_bar = mode_bar.child(
                el().key(key)
                    .role("tab")
                    .label(label)
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .min_h(min_touch)
                    .px(if is_compact { 12.0 } else { 10.0 })
                    .py(if is_compact { 10.0 } else { 5.0 })
                    .center()
                    .radius(6.0)
                    .fill(if active { palette.sel } else { palette.well })
                    .border(1.0, if active { palette.accent } else { palette.line })
                    .on_press(move |app: &mut NormieApp| {
                        if !app.add_account.busy {
                            app.add_account.mode = mode;
                            app.add_account.error = None;
                            app.add_account.error_field = None;
                        }
                    })
                    .child(text(label).font(note_style).color(if active {
                        palette.fg
                    } else {
                        palette.fg2
                    })),
            );
        }
        card = card.child(mode_bar);
    }

    let mut form_body = col()
        .key("add-account-body")
        .w_full()
        .min_h(0.0)
        .gap(12.0)
        .scroll(ScrollSpec::default());
    if is_narrow {
        form_body = form_body.grow(1.0);
    } else {
        form_body = form_body.max_h(body_max_h);
    }

    match f.mode {
        AddAccountMode::Gmail => {
            let help_copy = if state.uses_external_oauth() {
                "Sign in with Google to connect your Gmail Account. Normie uses PKCE and never sees your Google password."
            } else {
                "Sign in with Google in your browser. Normie uses PKCE with a local loopback redirect."
            };
            form_body = form_body
                .child(
                    text(help_copy)
                        .key("add-account-gmail-help")
                        .font(note_style)
                        .color(palette.fg2)
                        .wrap(),
                )
                .child(
                    col()
                        .key("add-account-gmail-hint-row")
                        .gap(4.0)
                        .child(
                            text("Email (optional hint)")
                                .font(note_style)
                                .color(palette.fg2),
                        )
                        .child(input_field(
                            "add-account-email",
                            &f.email,
                            "you@gmail.com",
                            false,
                            f.error_field.as_deref() == Some("email"),
                            min_touch,
                            palette,
                            body_style,
                            |app| &mut app.add_account.email,
                        )),
                );
        }
        AddAccountMode::Icloud | AddAccountMode::Imap => {
            if f.mode == AddAccountMode::Icloud {
                form_body = form_body.child(
                    text("Sign in with your @icloud.com address and an app-specific password from account.apple.com.")
                        .key("add-account-icloud-help")
                        .font(note_style)
                        .color(palette.fg2)
                        .wrap(),
                );
            }

            let email_ph = if f.mode == AddAccountMode::Icloud {
                "you@icloud.com"
            } else {
                "you@example.com"
            };
            form_body = form_body.child(
                col()
                    .key("add-account-email-row")
                    .gap(4.0)
                    .child(text("Email").font(note_style).color(palette.fg2))
                    .child(input_field(
                        "add-account-email",
                        &f.email,
                        email_ph,
                        false,
                        f.error_field.as_deref() == Some("email"),
                        min_touch,
                        palette,
                        body_style,
                        |app| &mut app.add_account.email,
                    )),
            );

            if f.mode == AddAccountMode::Imap {
                form_body = form_body.child(
                    col()
                        .key("add-account-user-row")
                        .gap(4.0)
                        .child(text("Username").font(note_style).color(palette.fg2))
                        .child(input_field(
                            "add-account-user",
                            &f.user,
                            "Same as email",
                            false,
                            false,
                            min_touch,
                            palette,
                            body_style,
                            |app| &mut app.add_account.user,
                        )),
                );
            }

            let pw_ph = if f.mode == AddAccountMode::Icloud {
                "abcd-efgh-ijkl-mnop"
            } else {
                "Password"
            };
            let mut pw_field = input_field(
                "add-account-password",
                &f.password,
                pw_ph,
                true,
                f.error_field.as_deref() == Some("password"),
                min_touch,
                palette,
                body_style,
                |app| &mut app.add_account.password,
            );
            if f.reauth_account_id.is_some() {
                pw_field = pw_field.autofocus();
            }
            form_body = form_body.child(
                col()
                    .key("add-account-password-row")
                    .gap(4.0)
                    .child(text("Password").font(note_style).color(palette.fg2))
                    .child(pw_field),
            );

            if f.mode == AddAccountMode::Imap {
                form_body = form_body
                    .child(
                        server_row(
                            "IMAP",
                            is_compact,
                            min_touch,
                            "add-account-imap-host",
                            "imap.example.com",
                            &f.imap_host,
                            f.error_field.as_deref() == Some("imap.host"),
                            "add-account-imap-port",
                            &f.imap_port,
                            f.error_field.as_deref() == Some("imap.port"),
                            "add-account-imap-sec",
                            f.imap_security,
                            palette,
                            body_style,
                            note_style,
                            |app| &mut app.add_account.imap_host,
                            |app| &mut app.add_account.imap_port,
                            |app, sec| app.add_account.imap_security = sec,
                        )
                        .key("add-account-imap-row"),
                    )
                    .child(
                        server_row(
                            "SMTP",
                            is_compact,
                            min_touch,
                            "add-account-smtp-host",
                            "smtp.example.com",
                            &f.smtp_host,
                            f.error_field.as_deref() == Some("smtp.host"),
                            "add-account-smtp-port",
                            &f.smtp_port,
                            f.error_field.as_deref() == Some("smtp.port"),
                            "add-account-smtp-sec",
                            f.smtp_security,
                            palette,
                            body_style,
                            note_style,
                            |app| &mut app.add_account.smtp_host,
                            |app| &mut app.add_account.smtp_port,
                            |app, sec| app.add_account.smtp_security = sec,
                        )
                        .key("add-account-smtp-row"),
                    )
                    .child(
                        row()
                            .key("add-account-saves-sent-row")
                            .gap(8.0)
                            .center_y()
                            .child(
                                el().key("add-account-saves-sent")
                                    .role("checkbox")
                                    .label("The server files sent mail in Sent itself")
                                    .checked(f.saves_sent)
                                    .focusable(true)
                                    .cursor(Cursor::Pointer)
                                    .min_h(min_touch)
                                    .px(10.0)
                                    .py(if is_compact { 10.0 } else { 5.0 })
                                    .center_y()
                                    .radius(6.0)
                                    .fill(if f.saves_sent {
                                        palette.sel
                                    } else {
                                        palette.well
                                    })
                                    .border(
                                        1.0,
                                        if f.saves_sent {
                                            palette.accent
                                        } else {
                                            palette.line2
                                        },
                                    )
                                    .on_press(|app: &mut NormieApp| {
                                        app.add_account.saves_sent = !app.add_account.saves_sent;
                                    })
                                    .child(
                                        text(if f.saves_sent {
                                            "✓ Server files Sent mail"
                                        } else {
                                            "Server files Sent mail"
                                        })
                                        .font(note_style)
                                        .color(palette.fg),
                                    ),
                            ),
                    );
            }
        }
    }

    if let Some(ref err) = f.error {
        form_body = form_body.child(
            text(err)
                .key("add-account-error")
                .font(note_style)
                .color(palette.ansi[1])
                .wrap(),
        );
    }

    card = card.child(form_body);

    let submit_label = if f.busy {
        if f.mode == AddAccountMode::Gmail {
            "Waiting for Google…"
        } else {
            "Checking…"
        }
    } else if f.mode == AddAccountMode::Gmail {
        "Continue with Google"
    } else if f.reauth_account_id.is_some() {
        "Sign In"
    } else {
        "Add Account"
    };

    let footer = row()
        .key("add-account-footer")
        .w_full()
        .justify_end()
        .gap(8.0)
        .child(
            el().key("add-account-cancel")
                .role("button")
                .label("Cancel")
                .focusable(!f.busy)
                .cursor(if f.busy {
                    Cursor::Default
                } else {
                    Cursor::Pointer
                })
                .min_h(min_touch)
                .min_w(min_touch)
                .px(14.0)
                .py(if is_compact { 10.0 } else { 6.0 })
                .center()
                .radius(6.0)
                .fill(palette.well)
                .border(1.0, palette.line)
                .on_press(|app: &mut NormieApp| {
                    if !app.add_account.busy {
                        app.add_account.close();
                    }
                })
                .child(text("Cancel").font(label_style).color(palette.fg2)),
        )
        .child(
            el().key("add-account-submit")
                .role("button")
                .label(submit_label)
                .focusable(!f.busy)
                .cursor(if f.busy {
                    Cursor::Default
                } else {
                    Cursor::Pointer
                })
                .min_h(min_touch)
                .min_w(min_touch)
                .px(16.0)
                .py(if is_compact { 10.0 } else { 6.0 })
                .center()
                .radius(6.0)
                .fill(palette.accent)
                .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                    if app.add_account.busy {
                        return;
                    }
                    if app.add_account.mode == AddAccountMode::Gmail {
                        let hint = app.add_account.email.text.trim().to_string();
                        let hint_opt = (!hint.is_empty()).then_some(hint);
                        let reauth_id = app.add_account.reauth_account_id.clone();
                        app.start_gmail_oauth(hint_opt, reauth_id, Some(tx));
                    } else {
                        app.submit_add_password_account();
                    }
                })
                .child(
                    text(submit_label)
                        .font(label_style)
                        .color(palette.accent_fg),
                ),
        );

    card = card.child(footer);

    if is_narrow {
        col()
            .key("add-account-backdrop")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .w_full()
            .h_full()
            .pt(safe_top.max(8.0))
            .pb(bottom_pad)
            .pl(safe_left)
            .pr(safe_right)
            .fill(palette.ground)
            .child(card)
    } else {
        el().key("add-account-backdrop")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .pt(safe_top + if is_compact { 8.0 } else { 20.0 })
            .pb(bottom_pad + if is_compact { 8.0 } else { 20.0 })
            .pl(safe_left + if is_compact { 12.0 } else { 20.0 })
            .pr(safe_right + if is_compact { 12.0 } else { 20.0 })
            .center()
            .fill(Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.45,
            })
            .child(card)
    }
}

#[allow(clippy::too_many_arguments)]
fn input_field(
    key: &'static str,
    edit: &TextEdit,
    placeholder: &'static str,
    secure: bool,
    bad: bool,
    min_touch: f32,
    palette: &ThemePalette,
    body_style: TextStyle,
    selector: fn(&mut NormieApp) -> &mut TextEdit,
) -> El {
    let mut inp = text_input(edit, body_style)
        .key(key)
        .label(placeholder)
        .w_full()
        .min_h(min_touch)
        .px(10.0)
        .py(if min_touch > 0.0 { 11.0 } else { 7.0 })
        .radius(6.0)
        .fill(palette.well)
        .border(1.0, if bad { palette.ansi[1] } else { palette.line2 })
        .color(palette.fg)
        .placeholder(placeholder, palette.fg3)
        .caret(palette.accent, palette.sel)
        .single_line()
        .on_edit(selector);
    if secure {
        inp = inp.secure();
    }
    inp
}

#[allow(clippy::too_many_arguments)]
fn server_row(
    title: &'static str,
    is_compact: bool,
    min_touch: f32,
    host_key: &'static str,
    host_ph: &'static str,
    host_edit: &TextEdit,
    host_bad: bool,
    port_key: &'static str,
    port_edit: &TextEdit,
    port_bad: bool,
    sec_prefix: &'static str,
    sec_value: SecurityMode,
    palette: &ThemePalette,
    body_style: TextStyle,
    note_style: TextStyle,
    host_sel: fn(&mut NormieApp) -> &mut TextEdit,
    port_sel: fn(&mut NormieApp) -> &mut TextEdit,
    set_sec: fn(&mut NormieApp, SecurityMode),
) -> El {
    let mut sec_row = row().gap(4.0).center_y();
    for (mode, suffix, label) in [
        (SecurityMode::Tls, "tls", "TLS"),
        (SecurityMode::StartTls, "starttls", "STARTTLS"),
        (SecurityMode::None, "none", "None"),
    ] {
        let active = sec_value == mode;
        sec_row = sec_row.child(
            el().key(format!("{sec_prefix}-{suffix}"))
                .role("button")
                .label(format!("{title} {label}"))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .min_h(min_touch)
                .px(if is_compact { 10.0 } else { 8.0 })
                .py(if is_compact { 10.0 } else { 5.0 })
                .center()
                .radius(5.0)
                .fill(if active { palette.sel } else { palette.well })
                .border(1.0, if active { palette.accent } else { palette.line })
                .on_press(move |app: &mut NormieApp| {
                    set_sec(app, mode);
                })
                .child(text(label).font(note_style).color(if active {
                    palette.fg
                } else {
                    palette.fg2
                })),
        );
    }

    let host_el = el().grow(1.0).min_w(0.0).child(input_field(
        host_key, host_edit, host_ph, false, host_bad, min_touch, palette, body_style, host_sel,
    ));
    let port_el = el().w(72.0).child(input_field(
        port_key, port_edit, "Port", false, port_bad, min_touch, palette, body_style, port_sel,
    ));

    if is_compact {
        col()
            .gap(6.0)
            .child(text(title).font(note_style).color(palette.fg2))
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(host_el)
                    .child(port_el),
            )
            .child(sec_row)
    } else {
        col()
            .gap(4.0)
            .child(text(title).font(note_style).color(palette.fg2))
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(host_el)
                    .child(port_el)
                    .child(sec_row),
            )
    }
}
