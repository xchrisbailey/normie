//! Virtualized `Unified Inbox` view.

use crate::app::NormieApp;
use crate::commands::dispatch_command;
use crate::ui::add_account::AddAccountMode;
use crate::ui::settings::SettingsTab;
use crate::ui::theme::ThemePalette;
#[cfg(target_os = "macos")]
use crate::ui::update_badge;
use crate::ui::{icons, splits, sync_badge};
use normie_core::when::describe_when_ms;
use rune::{
    Color, Cursor, Curve, Cx, Easing, El, Family, GrowthSpec, ScrollSpec, Spring, TextStyle,
    Transition, Tx, col, el, row, text,
};

/// Builds the root `Unified Inbox` element tree centered at the configured zen column width.
pub fn view(state: &NormieApp, cx: &mut Cx<NormieApp>, palette: &ThemePalette) -> El {
    let base_size = f32::from(state.appearance.size);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Mono);
    let row_height = state.appearance.row_height_px();
    let col_w = state.appearance.column_width_px();
    let [safe_top, safe_right, safe_bottom, safe_left] = cx.safe_area();
    let bottom_pad = safe_bottom.max(cx.keyboard_inset());
    let is_compact = cx.window_size().0 < 600.0;
    let side_pad = if is_compact { 12.0 } else { 24.0 };
    let top_drag_h = if cx.titlebar_inset() > 0.0 {
        40.0_f32
    } else {
        16.0_f32
    }
    .max(safe_top);

    let count = state.rows.len();
    let btn_size = if is_compact { 44.0 } else { 28.0 };
    let tool_btn = |key: &'static str,
                    a11y_label: &'static str,
                    svg: &'static rune::Icon,
                    cmd_id: &'static str| {
        el().key(key)
            .role("button")
            .label(a11y_label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .size(btn_size, btn_size)
            .center()
            .radius(6.0)
            .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                dispatch_command(app, cmd_id, Some(tx));
            })
            .child(icons::svg_icon(svg, 18.0, palette.fg3))
    };

    let mut tools = row().gap(if is_compact { 4.0 } else { 6.0 }).center_y();
    #[cfg(target_os = "macos")]
    if let Some(badge) = update_badge::view(state, palette) {
        tools = tools.child(badge);
    }
    let mut toolbar = row()
        .key("inbox-toolbar")
        .role("toolbar")
        .label("App")
        .gap(if is_compact { 0.0 } else { 2.0 })
        .center_y();
    if !is_compact {
        toolbar = toolbar.child(tool_btn(
            "tool-inbox-btn",
            "Inbox",
            &icons::MAIL_ICON,
            "go.inbox",
        ));
    }
    toolbar = toolbar
        .child(tool_btn(
            "tool-search-btn",
            "Search",
            &icons::SEARCH_ICON,
            "search.open",
        ))
        .child(tool_btn(
            "tool-compose-btn",
            "Compose",
            &icons::COMPOSE_ICON,
            "compose.new",
        ))
        .child(
            el().key("settings-open-btn")
                .role("button")
                .label("Settings")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .size(btn_size, btn_size)
                .center()
                .radius(6.0)
                .on_press(|app: &mut NormieApp| {
                    app.open_settings(SettingsTab::Appearance);
                })
                .child(icons::svg_icon(&icons::SETTINGS_ICON, 18.0, palette.fg3)),
        );

    tools = tools
        .child(sync_badge::view(state, palette, label_style))
        .child(toolbar);

    // Full-width macOS drag band above/around the centered zen header row so traffic lights
    // sit in the empty top band rather than colliding with Split tabs on narrow windows.
    let header = col()
        .key("top-bar")
        .w_full()
        .pt(top_drag_h)
        .pb(12.0)
        .window_drag()
        .items_center()
        .fill(palette.ground)
        .child(
            row()
                .key("top-bar-inner")
                .w_full()
                .max_w(col_w)
                .h(if is_compact { 44.0 } else { 36.0 })
                .gap(if is_compact { 6.0 } else { 12.0 })
                .center_y()
                .justify_between()
                .child(splits::tab_bar(state, cx, palette))
                .child(tools),
        );

    let content = if count == 0 && state.accounts.is_empty() {
        let mut actions = col().w_full().max_w(320.0).gap(10.0);
        actions = actions
            .child(
                el().key("onboarding-add-gmail")
                    .role("button")
                    .label("Add Gmail Account")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .min_h(44.0)
                    .px(16.0)
                    .py(10.0)
                    .radius(8.0)
                    .center()
                    .fill(palette.accent)
                    .on_press(|app: &mut NormieApp| {
                        app.open_add_account(AddAccountMode::Gmail);
                    })
                    .child(
                        text("Continue with Google")
                            .font(bold_style)
                            .color(palette.accent_fg),
                    ),
            )
            .child(
                el().key("onboarding-add-icloud")
                    .role("button")
                    .label("Add iCloud Account")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .min_h(44.0)
                    .px(16.0)
                    .py(10.0)
                    .radius(8.0)
                    .center()
                    .fill(palette.paper)
                    .border(1.0, palette.line2)
                    .on_press(|app: &mut NormieApp| {
                        app.open_add_account(AddAccountMode::Icloud);
                    })
                    .child(
                        text("Add iCloud Account")
                            .font(bold_style)
                            .color(palette.fg),
                    ),
            )
            .child(
                el().key("onboarding-add-imap")
                    .role("button")
                    .label("Add IMAP / SMTP Account")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .min_h(44.0)
                    .px(16.0)
                    .py(10.0)
                    .radius(8.0)
                    .center()
                    .fill(palette.paper)
                    .border(1.0, palette.line2)
                    .on_press(|app: &mut NormieApp| {
                        app.open_add_account(AddAccountMode::Imap);
                    })
                    .child(
                        text("Add IMAP / SMTP Account")
                            .font(bold_style)
                            .color(palette.fg),
                    ),
            );
        col()
            .key("inbox-empty")
            .w_full()
            .max_w(col_w)
            .grow(1.0)
            .center()
            .gap(12.0)
            .child(icons::svg_icon(&icons::MAIL_ICON, 44.0, palette.fg3))
            .child(text("Welcome to Normie").font(bold_style).color(palette.fg))
            .child(
                text("Add a Gmail, iCloud, or IMAP/SMTP Account to start syncing.")
                    .font(label_style)
                    .color(palette.fg3)
                    .wrap(),
            )
            .child(actions)
    } else if count == 0 {
        col()
            .key("inbox-empty")
            .w_full()
            .max_w(col_w)
            .grow(1.0)
            .center()
            .gap(12.0)
            .child(icons::svg_icon(&icons::DONE_MARK, 48.0, palette.fg3))
            .child(
                text(format!("No Threads in {}", state.active_split().name))
                    .font(body_style)
                    .color(palette.fg3),
            )
    } else {
        let ver = (
            state.version,
            state.selected,
            count,
            state.active_split_id.clone(),
            state.account_filter.clone(),
            state.appearance.width,
        );
        let p = *palette;
        let triage_spring = Spring::new(0.14, 0.0);
        let list = col()
            .key("inbox-rows")
            .role("listbox")
            .label("Unified Inbox")
            .w_full()
            .growth(GrowthSpec {
                spring: triage_spring,
                ..GrowthSpec::default()
            })
            .virtual_rows(
                count,
                row_height,
                |st: &NormieApp, i| {
                    let r = &st.rows[i];
                    format!("row-{}-{}", r.account_id, r.thread_key).into()
                },
                move |st: &NormieApp, i| {
                    let r = &st.rows[i];
                    let is_sel = i == st.selected;
                    let dot_color = if r.unread {
                        p.accent
                    } else {
                        Color::TRANSPARENT
                    };
                    let count_badge = if r.count > 1 {
                        format!("{}", r.count)
                    } else {
                        String::new()
                    };
                    let from_font = if r.unread { bold_style } else { body_style };
                    let subj_font = if is_sel || r.unread {
                        bold_style
                    } else {
                        body_style
                    };
                    let mut row_el = row()
                        .key(format!("inner-{}-{}", r.account_id, r.thread_key))
                        .fold_glide(triage_spring)
                        .transition(Transition::opacity())
                        .transition_motion(
                            Curve::tween(0.10, Easing::EASE_OUT),
                            Curve::tween(0.09, Easing::EASE_OUT),
                        )
                        .w_full()
                        .h(row_height)
                        .px(12.0)
                        .gap(10.0)
                        .radius(8.0)
                        .cursor(Cursor::Pointer)
                        .center_y()
                        .fill(if is_sel { p.sel } else { Color::TRANSPARENT })
                        .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                            app.open_thread_at(i, Some(tx));
                        })
                        .child(
                            el().key(format!("unread-{}-{}", r.account_id, r.thread_key))
                                .size(6.0, 6.0)
                                .radius(3.0)
                                .fill(dot_color),
                        );

                    if r.starred {
                        row_el = row_el.child(
                            el().key(format!("star-{}-{}", r.account_id, r.thread_key))
                                .label("Starred")
                                .center()
                                .child(icons::svg_icon(&icons::STAR_FILLED_ICON, 13.0, p.ansi[3])),
                        );
                    }

                    row_el = row_el
                        .child(
                            text(&r.from)
                                .font(from_font)
                                .color(if r.unread { p.fg } else { p.fg2 })
                                .w(140.0)
                                .truncate(),
                        )
                        .child(
                            row()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(8.0)
                                .center_y()
                                .child(
                                    text(&r.subject)
                                        .font(subj_font)
                                        .color(if is_sel || r.unread { p.fg } else { p.fg2 })
                                        .truncate(),
                                )
                                .child(
                                    text(&r.snippet)
                                        .font(label_style)
                                        .color(p.fg3)
                                        .grow(1.0)
                                        .min_w(0.0)
                                        .truncate(),
                                ),
                        );

                    for lbl in &r.tags.labels {
                        row_el = row_el.child(
                            el().key(format!("label-{}-{}-{}", r.account_id, r.thread_key, lbl))
                                .label(format!("Label: {lbl}"))
                                .px(6.0)
                                .py(2.0)
                                .radius(4.0)
                                .fill(p.well)
                                .border(1.0, p.line)
                                .child(text(lbl).font(mono_style).color(p.fg2)),
                        );
                    }

                    if r.tags.muted {
                        row_el = row_el.child(
                            text("Muted")
                                .key(format!("muted-{}-{}", r.account_id, r.thread_key))
                                .label("Muted")
                                .font(mono_style)
                                .color(p.fg3),
                        );
                    }
                    if r.tags.reminder {
                        row_el = row_el.child(
                            row()
                                .key(format!("reminder-{}-{}", r.account_id, r.thread_key))
                                .label("Back because nobody replied")
                                .gap(4.0)
                                .center_y()
                                .child(icons::svg_icon(&icons::SNOOZE_ICON, 13.0, p.accent))
                                .child(text("Reminder").font(mono_style).color(p.accent)),
                        );
                    } else if let Some(wake_at) = r.tags.snoozed_until {
                        let until = describe_when_ms(wake_at, st.outbox_clock_ms, true);
                        row_el = row_el.child(
                            row()
                                .key(format!("snoozed-{}-{}", r.account_id, r.thread_key))
                                .label(format!("Snoozed until {until}"))
                                .gap(4.0)
                                .center_y()
                                .child(icons::svg_icon(&icons::SNOOZE_ICON, 13.0, p.accent))
                                .child(text(until).font(mono_style).color(p.accent)),
                        );
                    }

                    row_el.child(text(count_badge).font(mono_style).color(p.fg3))
                },
            )
            .virtual_rows_version(ver);

        col()
            .key("inbox-scroll")
            .w_full()
            .max_w(col_w)
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(list)
    };

    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .pl(side_pad + safe_left)
        .pr(side_pad + safe_right)
        .pb(bottom_pad)
        .items_center()
        .fill(palette.ground)
        .child(header);
    if let Some(acct_bar) = splits::account_filter_bar(state, palette) {
        root = root.child(acct_bar);
    }
    root = root.child(content);
    if let Some(banner) = needs_sign_in_banner(state, is_compact, palette, label_style, bold_style)
    {
        root = root.child(banner);
    }
    root = root.child(splits::measure_row(state, palette));
    if let Some(more_menu) = splits::more_menu(state, cx, palette) {
        root = root.child(more_menu);
    }
    root
}

fn needs_sign_in_banner(
    state: &NormieApp,
    is_compact: bool,
    palette: &ThemePalette,
    label_style: TextStyle,
    bold_style: TextStyle,
) -> Option<El> {
    let accounts: Vec<_> = state.accounts_needing_sign_in().collect();
    if accounts.is_empty() {
        return None;
    }

    let mut banner = col()
        .key("needs-sign-in-banner")
        .w_full()
        .max_w(state.appearance.column_width_px())
        .px(12.0)
        .py(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(palette.paper)
        .border(1.0, palette.line2);

    for acct in accounts {
        let acct_id = acct.id.clone();
        let button_label = format!("{} · Sign in again", acct.email);
        let mut left = col().grow(1.0).min_w(0.0).gap(2.0).child(
            text(&acct.email)
                .font(bold_style)
                .color(palette.fg)
                .min_w(0.0)
                .wrap(),
        );
        if let Some(reason) = state.sign_in_errors.get(&acct.id) {
            left = left.child(
                text(reason.clone())
                    .font(label_style)
                    .color(palette.fg3)
                    .min_w(0.0)
                    .wrap(),
            );
        }
        let button = row()
            .key(format!("retry-sign-in-{}", acct.id))
            .role("button")
            .label(button_label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .w_full()
            .min_h(if is_compact { 44.0 } else { 0.0 })
            .px(12.0)
            .py(if is_compact { 10.0 } else { 8.0 })
            .radius(6.0)
            .gap(12.0)
            .center_y()
            .justify_between()
            .fill(palette.sel)
            .border(1.0, palette.accent)
            .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                app.retry_sign_in(&acct_id, Some(tx));
            })
            .child(left)
            .child(text("Sign in again").font(bold_style).color(palette.accent));
        banner = banner.child(button);
    }

    Some(
        col()
            .w_full()
            .max_w(state.appearance.column_width_px())
            .pb(12.0)
            .child(banner),
    )
}
