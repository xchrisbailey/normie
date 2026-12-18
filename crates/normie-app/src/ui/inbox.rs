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
    Color, Cursor, Curve, Cx, Drag, Easing, El, Family, GrowthSpec, Phase, ScrollSpec, Spring,
    TextStyle, Transition, Tx, col, el, row, text,
};

const SPLIT_SWIPE_THRESHOLD: f32 = 56.0;

fn attach_split_swipe(target: El) -> El {
    target
        .on_drag(|app: &mut NormieApp, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Up
                && !d.cancelled()
                && d.dx.abs() >= SPLIT_SWIPE_THRESHOLD
                && d.dx.abs() > d.dy.abs() * 1.25
            {
                let delta = if d.dx < 0.0 { 1 } else { -1 };
                app.swipe_split(delta, Some(tx));
            }
        })
        .claims_drag_axis(true)
        .touch_drag_axis(true)
}

/// Returns whether the current viewport should use the compact/mobile layout.
pub fn is_compact_viewport(cx: &Cx<NormieApp>) -> bool {
    let [safe_top, _, safe_bottom, _] = cx.safe_area();
    cfg!(target_os = "ios") || cx.window_size().0 < 420.0 || safe_top > 0.0 || safe_bottom > 0.0
}

/// Builds the root `Unified Inbox` element tree centered at the configured zen column width.
pub fn view(state: &NormieApp, cx: &mut Cx<NormieApp>, palette: &ThemePalette) -> El {
    let base_size = f32::from(state.appearance.size);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Mono);
    let title_style = TextStyle::new((base_size + 4.0).max(17.0), 600.0).family(Family::Sans);
    let is_compact = is_compact_viewport(cx);
    let row_height = if is_compact {
        state.appearance.row_height_px().max(60.0)
    } else {
        state.appearance.row_height_px()
    };
    let col_w = state.appearance.column_width_px();
    let [safe_top, safe_right, safe_bottom, safe_left] = cx.safe_area();
    let bottom_pad = safe_bottom.max(cx.keyboard_inset());
    let side_pad = if is_compact { 12.0 } else { 24.0 };
    let top_drag_h = if is_compact {
        safe_top.max(8.0)
    } else if cx.titlebar_inset() > 0.0 {
        40.0_f32.max(safe_top)
    } else {
        16.0_f32.max(safe_top)
    };
    let btn_size = if is_compact { 44.0 } else { 28.0 };

    let count = state.rows.len();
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
            .radius(if is_compact { 10.0 } else { 6.0 })
            .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                dispatch_command(app, cmd_id, Some(tx));
            })
            .child(icons::svg_icon(svg, 18.0, palette.fg3))
    };

    let mut tools = row().gap(if is_compact { 4.0 } else { 6.0 }).center_y();
    #[cfg(target_os = "macos")]
    if !is_compact && let Some(badge) = update_badge::view(state, palette) {
        tools = tools.child(badge);
    }
    let mut toolbar = row()
        .key("inbox-toolbar")
        .role("toolbar")
        .label("App")
        .gap(if is_compact { 0.0 } else { 2.0 })
        .center_y();
    if !is_compact {
        toolbar = toolbar
            .child(tool_btn(
                "tool-inbox-btn",
                "Inbox",
                &icons::MAIL_ICON,
                "go.inbox",
            ))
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
            ));
    } else {
        toolbar = toolbar.child(tool_btn(
            "tool-search-btn",
            "Search",
            &icons::SEARCH_ICON,
            "search.open",
        ));
    }
    toolbar = toolbar.child(
        el().key("settings-open-btn")
            .role("button")
            .label("Settings")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .size(btn_size, btn_size)
            .center()
            .radius(if is_compact { 10.0 } else { 6.0 })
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
    let mut header = col()
        .key("top-bar")
        .w_full()
        .pt(top_drag_h)
        .pb(if is_compact { 8.0 } else { 12.0 })
        .items_center()
        .fill(palette.ground);
    if !is_compact {
        header = header.window_drag();
    }

    if is_compact {
        let heading = if state.active_split_id == "inbox" {
            "Unified Inbox".to_string()
        } else {
            state.active_split().name.clone()
        };
        let top_inner = row()
            .key("top-bar-inner")
            .w_full()
            .max_w(col_w)
            .h(44.0)
            .gap(8.0)
            .center_y()
            .justify_between()
            .child(
                text(heading)
                    .key("mobile-inbox-title")
                    .font(title_style)
                    .color(palette.fg)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(tools);
        header = header.child(attach_split_swipe(top_inner)).child(
            col()
                .w_full()
                .max_w(col_w)
                .pt(4.0)
                .child(splits::pill_strip(state, palette)),
        );
    } else {
        header = header.child(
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
    }

    let content = if count == 0 && state.accounts.is_empty() && state.all_rows.is_empty() {
        let mut actions = col().w_full().max_w(320.0).gap(10.0);
        actions = actions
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
                    .fill(palette.accent)
                    .on_press(|app: &mut NormieApp| {
                        app.open_add_account(AddAccountMode::Icloud);
                    })
                    .child(
                        text("Add iCloud Account")
                            .font(bold_style)
                            .color(palette.accent_fg),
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
                text("Add an iCloud or generic IMAP/SMTP Account to start syncing.")
                    .font(label_style)
                    .color(palette.fg3)
                    .wrap(),
            )
            .child(actions)
    } else if count == 0 {
        let empty = col()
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
            );
        if is_compact {
            let pull_state = state.pull_refresh.clone();
            let handle = state.app_handle.clone();
            col()
                .key("inbox-scroll")
                .w_full()
                .max_w(col_w)
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .always_bounce_y(true)
                .hit()
                .on_scroll_offset(move |pos| {
                    pull_state.on_scroll_offset(pos, handle.as_ref());
                })
                .child(empty.min_h(240.0))
        } else {
            empty
        }
    } else {
        let ver = (
            state.version,
            state.selected,
            count,
            state.active_split_id.clone(),
            state.account_filter.clone(),
            state.appearance.width,
            is_compact,
        );
        let p = *palette;
        let triage_spring = Spring::new(0.14, 0.0);
        let mut list = col()
            .key("inbox-rows")
            .role("listbox")
            .label("Unified Inbox")
            .w_full();
        if is_compact {
            list = list.pb(76.0);
        }
        let list = list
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
                    let dot_el = el()
                        .key(format!("unread-{}-{}", r.account_id, r.thread_key))
                        .size(6.0, 6.0)
                        .radius(3.0)
                        .fill(dot_color);
                    let star_el = r.starred.then(|| {
                        el().key(format!("star-{}-{}", r.account_id, r.thread_key))
                            .label("Starred")
                            .center()
                            .child(icons::svg_icon(&icons::STAR_FILLED_ICON, 13.0, p.ansi[3]))
                    });
                    let mut tags_row = row().gap(6.0).center_y();
                    for lbl in &r.tags.labels {
                        tags_row = tags_row.child(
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
                        tags_row = tags_row.child(
                            text("Muted")
                                .key(format!("muted-{}-{}", r.account_id, r.thread_key))
                                .label("Muted")
                                .font(mono_style)
                                .color(p.fg3),
                        );
                    }
                    if r.tags.reminder {
                        tags_row = tags_row.child(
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
                        tags_row = tags_row.child(
                            row()
                                .key(format!("snoozed-{}-{}", r.account_id, r.thread_key))
                                .label(format!("Snoozed until {until}"))
                                .gap(4.0)
                                .center_y()
                                .child(icons::svg_icon(&icons::SNOOZE_ICON, 13.0, p.accent))
                                .child(text(until).font(mono_style).color(p.accent)),
                        );
                    }
                    let count_el = text(count_badge).font(mono_style).color(p.fg3);

                    if is_compact {
                        let mut top_line = row().w_full().gap(8.0).center_y().child(dot_el);
                        if let Some(star) = star_el {
                            top_line = top_line.child(star);
                        }
                        top_line = top_line
                            .child(
                                text(&r.from)
                                    .font(from_font)
                                    .color(if r.unread { p.fg } else { p.fg2 })
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .truncate(),
                            )
                            .child(tags_row)
                            .child(count_el);

                        let bottom_line = row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .pl(14.0)
                            .child(
                                text(&r.subject)
                                    .font(subj_font)
                                    .color(if is_sel || r.unread { p.fg } else { p.fg2 })
                                    .min_w(0.0)
                                    .truncate(),
                            )
                            .child(
                                text(&r.snippet)
                                    .font(label_style)
                                    .color(p.fg3)
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .truncate(),
                            );

                        col()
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
                            .py(8.0)
                            .gap(4.0)
                            .justify_center()
                            .radius(8.0)
                            .cursor(Cursor::Pointer)
                            .fill(if is_sel { p.sel } else { Color::TRANSPARENT })
                            .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                                app.open_thread_at(i, Some(tx));
                            })
                            .child(top_line)
                            .child(bottom_line)
                    } else {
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
                            .child(dot_el);

                        if let Some(star) = star_el {
                            row_el = row_el.child(star);
                        }

                        row_el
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
                            )
                            .child(tags_row)
                            .child(count_el)
                    }
                },
            )
            .virtual_rows_version(ver);

        let mut scroll_el = col()
            .key("inbox-scroll")
            .w_full()
            .max_w(col_w)
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(list);
        if is_compact {
            let pull_state = state.pull_refresh.clone();
            let handle = state.app_handle.clone();
            scroll_el = scroll_el
                .always_bounce_y(true)
                .hit()
                .on_scroll_offset(move |pos| {
                    pull_state.on_scroll_offset(pos, handle.as_ref());
                });
        }
        scroll_el
    };

    let content = if is_compact {
        let indicator = row()
            .key("pull-refresh-indicator")
            .w_full()
            .h(0.0)
            .clip_rounded(0.0)
            .live_height(&state.pull_refresh.height)
            .live_opacity(&state.pull_refresh.opacity)
            .center()
            .gap(6.0)
            .child(el().size(6.0, 6.0).radius(3.0).fill(palette.accent))
            .child(
                text("")
                    .font(label_style)
                    .color(palette.fg2)
                    .live_text(&state.pull_refresh.label),
            );
        attach_split_swipe(
            col()
                .key("inbox-content")
                .w_full()
                .max_w(col_w)
                .grow(1.0)
                .min_h(0.0)
                .child(indicator)
                .child(content),
        )
    } else {
        content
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
    if let Some(acct_bar) = splits::account_filter_bar(state, palette, is_compact) {
        root = root.child(acct_bar);
    }
    root = root.child(content);
    if let Some(banner) = needs_sign_in_banner(state, palette, label_style, bold_style, is_compact)
    {
        root = root.child(banner);
    }
    if !is_compact {
        root = root.child(splits::measure_row(state, palette));
        if let Some(more_menu) = splits::more_menu(state, cx, palette) {
            root = root.child(more_menu);
        }
    } else {
        let compose_fab = el()
            .key("tool-compose-btn")
            .role("button")
            .label("Compose")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .size(52.0, 52.0)
            .radius(26.0)
            .center()
            .fill(palette.accent)
            .border(1.0, palette.line2)
            .pin(None, None, Some(16.0 + safe_right), Some(16.0 + bottom_pad))
            .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                dispatch_command(app, "compose.new", Some(tx));
            })
            .child(icons::svg_icon(
                &icons::COMPOSE_ICON,
                22.0,
                palette.accent_fg,
            ));
        root = root.child(compose_fab);
    }
    root
}

fn needs_sign_in_banner(
    state: &NormieApp,
    palette: &ThemePalette,
    label_style: TextStyle,
    bold_style: TextStyle,
    is_compact: bool,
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
        let mut button = row()
            .key(format!("retry-sign-in-{}", acct.id))
            .role("button")
            .label(button_label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .w_full()
            .px(12.0)
            .py(8.0)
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
        if is_compact {
            button = button.min_h(44.0);
        }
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
