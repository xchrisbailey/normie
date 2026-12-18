//! `Split` tab bar with `tab-fit` overflow into `More`, plus the `Account` filter bar.

use crate::app::NormieApp;
use crate::ui::icons;
use crate::ui::theme::ThemePalette;
use normie_core::splits::{SplitDef, SplitSummary, split_tabs, tabs_that_fit};
use rune::{Color, Cursor, Cx, El, Family, TextStyle, Tx, col, el, row, text};
use std::collections::BTreeMap;

const TAB_GAP: f32 = 2.0;

fn tab_styles(base_size: f32) -> (TextStyle, TextStyle, TextStyle) {
    let name_style = TextStyle::new(base_size, 500.0).family(Family::Sans);
    let active_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let count_style = TextStyle::new((base_size - 2.0).max(10.0), 400.0).family(Family::Sans);
    (name_style, active_style, count_style)
}

fn tab_face(
    split: &SplitDef,
    summary: &SplitSummary,
    active: bool,
    palette: &ThemePalette,
    name_style: TextStyle,
    active_style: TextStyle,
    count_style: TextStyle,
) -> El {
    let icon_color = icons::split_icon_color(&split.id, palette);
    let mut inner = row()
        .gap(5.0)
        .center_y()
        .child(icons::svg_icon(
            icons::split_icon(&split.id),
            15.0,
            icon_color,
        ))
        .child(
            text(&split.name)
                .font(if active { active_style } else { name_style })
                .color(if active { palette.fg } else { palette.fg2 }),
        );

    if summary.count > 0 {
        inner = inner.child(
            text(format!("{}", summary.count))
                .key(format!("split-count-{}", split.id))
                .font(count_style)
                .color(palette.fg3),
        );
    }

    if summary.unread_count > 0 || summary.unread {
        inner = inner.child(
            el().key(format!("split-unread-{}", split.id))
                .size(5.0, 5.0)
                .radius(2.5)
                .fill(icon_color),
        );
    }

    inner
}

/// Hidden single-row measurement strip used by Rune layout reads for `tabs_that_fit`.
pub fn measure_row(state: &NormieApp, palette: &ThemePalette) -> El {
    let base_size = f32::from(state.appearance.size);
    let (name_style, active_style, count_style) = tab_styles(base_size);
    let summaries = state.split_summaries();

    let mut strip = row()
        .key("split-measure-row")
        .pin(Some(0.0), Some(-240.0), None, None)
        .opacity(0.0)
        .inert()
        .gap(TAB_GAP)
        .center_y();

    for split in &state.splits {
        let sum = summaries.get(&split.id).cloned().unwrap_or_default();
        let active = split.id == state.active_split_id;
        strip = strip.child(
            el().key(format!("measure-{}", split.id))
                .px(7.0)
                .py(5.0)
                .child(tab_face(
                    split,
                    &sum,
                    active,
                    palette,
                    name_style,
                    active_style,
                    count_style,
                )),
        );
    }

    strip.child(
        el().key("measure-more")
            .px(6.0)
            .py(5.0)
            .child(icons::svg_icon(&icons::MORE_ICON, 18.0, palette.fg2)),
    )
}

fn compute_fit(
    state: &NormieApp,
    cx: &Cx<NormieApp>,
    summaries: &BTreeMap<String, SplitSummary>,
) -> usize {
    let col_w = state.appearance.column_width_px();
    let fallback_room = (cx.window_size().0.min(col_w) - 180.0).max(120.0);
    let room = cx
        .layout_size("split-room")
        .map_or(fallback_room, |sz| sz[0]);
    let more_w = cx
        .layout_size_in("split-measure-row", "measure-more")
        .map_or(36.0, |sz| sz[0]);
    let widths: Vec<f32> = state
        .splits
        .iter()
        .map(|s| {
            let measure_key = format!("measure-{}", s.id);
            let sum = summaries.get(&s.id);
            let approx = 21.0
                + (s.name.len() as f32) * 8.0
                + if sum.is_some_and(|x| x.unread_count > 0) {
                    26.0
                } else {
                    0.0
                }
                + if sum.is_some_and(|x| x.count > 0) {
                    24.0
                } else {
                    0.0
                }
                + 20.0;
            cx.layout_size_in("split-measure-row", &measure_key)
                .map_or(approx, |sz| sz[0])
        })
        .collect();

    tabs_that_fit(&widths, room, more_w, TAB_GAP)
}

#[allow(clippy::too_many_arguments)]
fn split_tab_pill(
    split: &SplitDef,
    summary: &SplitSummary,
    active: bool,
    is_compact: bool,
    palette: &ThemePalette,
    name_style: TextStyle,
    active_style: TextStyle,
    count_style: TextStyle,
) -> El {
    let split_id = split.id.clone();
    let a11y_label = format!(
        "{}: {} unread, {} total",
        split.name, summary.unread_count, summary.count
    );

    let mut tab = el()
        .key(format!("split-tab-{}", split.id))
        .role("tab")
        .label(a11y_label)
        .checked(active)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .center_y()
        .fill(if active {
            palette.sel
        } else if is_compact {
            palette.well
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if active {
                palette.line2
            } else if is_compact {
                palette.line
            } else {
                Color::TRANSPARENT
            },
        )
        .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
            app.open_split(&split_id, Some(tx));
        })
        .child(tab_face(
            split,
            summary,
            active,
            palette,
            name_style,
            active_style,
            count_style,
        ));

    if is_compact {
        tab = tab.h(44.0).min_w(44.0).px(14.0).radius(22.0);
    } else {
        tab = tab.px(7.0).py(5.0).radius(6.0);
    }
    tab
}

/// Renders the horizontally scrollable `Split` pill strip for compact/mobile viewports.
pub fn pill_strip(state: &NormieApp, palette: &ThemePalette) -> El {
    let base_size = f32::from(state.appearance.size);
    let (name_style, active_style, count_style) = tab_styles(base_size);
    let summaries = state.split_summaries();

    let mut strip = row()
        .key("split-room")
        .role("tablist")
        .label("Splits")
        .w_full()
        .h(44.0)
        .gap(6.0)
        .center_y()
        .scroll_x()
        .always_bounce_x(true);

    for split in &state.splits {
        let sum = summaries.get(&split.id).cloned().unwrap_or_default();
        let active = split.id == state.active_split_id;
        strip = strip.child(split_tab_pill(
            split,
            &sum,
            active,
            true,
            palette,
            name_style,
            active_style,
            count_style,
        ));
    }

    strip
}

/// Renders the `Split` tab bar (and `More` overflow trigger when tabs don't all fit).
pub fn tab_bar(state: &NormieApp, cx: &mut Cx<NormieApp>, palette: &ThemePalette) -> El {
    let base_size = f32::from(state.appearance.size);
    let (name_style, active_style, count_style) = tab_styles(base_size);
    let summaries = state.split_summaries();
    let fit = compute_fit(state, cx, &summaries);
    let (shown, more) = split_tabs(&state.splits, fit, &state.active_split_id);

    let mut bar = row()
        .key("split-room")
        .role("tablist")
        .label("Splits")
        .grow(1.0)
        .min_w(0.0)
        .gap(TAB_GAP)
        .center_y();

    for split in shown {
        let sum = summaries.get(&split.id).cloned().unwrap_or_default();
        let active = split.id == state.active_split_id;
        bar = bar.child(split_tab_pill(
            split,
            &sum,
            active,
            false,
            palette,
            name_style,
            active_style,
            count_style,
        ));
    }

    if !more.is_empty() {
        let any_unread = more
            .iter()
            .any(|s| summaries.get(&s.id).is_some_and(|sum| sum.unread));
        let mut more_btn = row()
            .key("split-more-btn")
            .role("button")
            .label("More Splits")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(6.0)
            .py(5.0)
            .gap(5.0)
            .center_y()
            .radius(6.0)
            .fill(if state.split_more_open {
                palette.sel
            } else {
                Color::TRANSPARENT
            })
            .on_press(|app: &mut NormieApp| {
                app.split_more_open = !app.split_more_open;
            })
            .child(icons::svg_icon(&icons::MORE_ICON, 18.0, palette.fg2));
        if any_unread {
            more_btn = more_btn.child(el().size(5.0, 5.0).radius(2.5).fill(palette.accent));
        }
        bar = bar.child(more_btn);
    }

    bar
}

/// Overflow menu listing `Split` tabs that did not fit in the header row.
pub fn more_menu(state: &NormieApp, cx: &Cx<NormieApp>, palette: &ThemePalette) -> Option<El> {
    if !state.split_more_open {
        return None;
    }
    let summaries = state.split_summaries();
    let fit = compute_fit(state, cx, &summaries);
    let (_shown, more) = split_tabs(&state.splits, fit, &state.active_split_id);
    if more.is_empty() {
        return None;
    }

    let base_size = f32::from(state.appearance.size);
    let (name_style, active_style, count_style) = tab_styles(base_size);
    let col_w = state.appearance.column_width_px();
    let drag_top = if cx.titlebar_inset() > 0.0 {
        40.0
    } else {
        16.0
    };
    let (menu_left, menu_top) = cx.layout("split-more-btn").map_or_else(
        || {
            let fallback_left = ((cx.window_size().0 - col_w).max(48.0) * 0.5) + 16.0;
            (fallback_left, drag_top + 42.0)
        },
        |r| (r[0], r[1] + r[3] + 6.0),
    );

    let mut list = col()
        .key("split-more-menu")
        .role("menu")
        .label("More Splits")
        .min_w(200.0)
        .padding(6.0)
        .gap(2.0)
        .radius(10.0)
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .modal_tx(true, |app: &mut NormieApp, _tx| {
            app.split_more_open = false;
        });

    for split in more {
        let sum = summaries.get(&split.id).cloned().unwrap_or_default();
        let split_id = split.id.clone();
        let a11y_label = format!(
            "{}: {} unread, {} total",
            split.name, sum.unread_count, sum.count
        );
        list = list.child(
            row()
                .key(format!("split-more-item-{}", split.id))
                .role("menuitem")
                .label(a11y_label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .w_full()
                .px(10.0)
                .py(7.0)
                .radius(6.0)
                .justify_between()
                .center_y()
                .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                    app.open_split(&split_id, Some(tx));
                })
                .child(tab_face(
                    split,
                    &sum,
                    false,
                    palette,
                    name_style,
                    active_style,
                    count_style,
                )),
        );
    }

    Some(
        el().key("split-more-backdrop")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .on_press(|app: &mut NormieApp| {
                app.split_more_open = false;
            })
            .child(
                el().pin(Some(menu_left), Some(menu_top), None, None)
                    .child(list),
            ),
    )
}

/// Renders the `Account` filter bar above the `Unified Inbox` to narrow to one `Account` or all.
pub fn account_filter_bar(
    state: &NormieApp,
    palette: &ThemePalette,
    is_compact: bool,
) -> Option<El> {
    if state.accounts.is_empty() {
        return None;
    }

    let base_size = f32::from(state.appearance.size);
    let col_w = state.appearance.column_width_px();
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Sans);
    let active_style = TextStyle::new((base_size - 1.0).max(11.0), 600.0).family(Family::Sans);
    let count_style = TextStyle::new((base_size - 2.0).max(10.0), 500.0).family(Family::Mono);

    let total_count = state.all_rows.len();
    let total_unread = state.all_rows.iter().filter(|r| r.unread).count();
    let acct_summaries = state.account_summaries();

    let mut bar = row()
        .key("account-filter-bar")
        .role("tablist")
        .label("Accounts")
        .w_full()
        .max_w(col_w)
        .py(6.0)
        .gap(6.0)
        .center_y()
        .fill(palette.ground)
        .border_sides([0.0, 0.0, 1.0, 0.0], palette.line);

    if is_compact {
        bar = bar.scroll_x().always_bounce_x(true);
    }

    let all_active = state.account_filter.is_none();
    bar = bar.child(account_pill(
        "account-filter-all".to_string(),
        "All Accounts".to_string(),
        total_count,
        total_unread,
        all_active,
        is_compact,
        palette,
        label_style,
        active_style,
        count_style,
        None,
    ));

    for (acct, sum) in state.accounts.iter().zip(acct_summaries.iter()) {
        let active = state.account_filter.as_deref() == Some(acct.id.as_str());
        bar = bar.child(account_pill(
            format!("account-filter-{}", acct.id),
            acct.email.clone(),
            sum.count,
            sum.unread_count,
            active,
            is_compact,
            palette,
            label_style,
            active_style,
            count_style,
            Some(acct.id.clone()),
        ));
    }

    Some(bar)
}

#[allow(clippy::too_many_arguments)]
fn account_pill(
    key: String,
    name: String,
    count: usize,
    unread_count: usize,
    active: bool,
    is_compact: bool,
    palette: &ThemePalette,
    label_style: TextStyle,
    active_style: TextStyle,
    count_style: TextStyle,
    target_account: Option<String>,
) -> El {
    let a11y_label = format!("{name}: {unread_count} unread, {count} total");
    let mut pill = row()
        .key(key)
        .role("tab")
        .label(a11y_label)
        .checked(active)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .gap(6.0)
        .center_y()
        .fill(if active { palette.sel } else { palette.well })
        .border(1.0, if active { palette.line2 } else { palette.line })
        .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
            app.set_account_filter(target_account.clone(), Some(tx));
        })
        .child(
            text(name)
                .font(if active { active_style } else { label_style })
                .color(if active { palette.fg } else { palette.fg2 }),
        );

    if is_compact {
        pill = pill.h(44.0).min_w(44.0).px(12.0).radius(22.0);
    } else {
        pill = pill.px(10.0).py(4.0).radius(6.0);
    }

    if unread_count > 0 {
        pill = pill.child(
            text(format!("{unread_count} unread"))
                .font(count_style)
                .color(palette.accent),
        );
    }
    pill.child(
        text(format!("{count}"))
            .font(count_style)
            .color(palette.fg3),
    )
}
