//! `/` structured Search modal overlay with live SQLite FTS5 results and on-demand server search.

use crate::app::NormieApp;
use crate::ui::inbox::{is_compact_viewport, is_wide_touch_viewport};
use crate::ui::list_nav::{ListNavDirection, list_nav_direction, step_selection_clamped};
use crate::ui::theme::ThemePalette;
use normie_core::domain::ThreadRow;
use normie_core::search::server_query;
use rune::{
    Color, Cursor, Cx, El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el,
    row, text, text_input,
};

/// Maximum local search results displayed in the Search modal.
pub const SEARCH_LIMIT: usize = 200;

/// Status of an on-demand server search request.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ServerSearchState {
    #[default]
    Idle,
    Searching,
    Done {
        fetched: usize,
    },
    Error(String),
}

/// Interactive state for the `/` Search overlay.
#[derive(Debug, Clone)]
pub struct SearchState {
    pub open: bool,
    pub query: TextEdit,
    pub results: Vec<ThreadRow>,
    pub selected: usize,
    pub server: ServerSearchState,
    pub generation: u64,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            open: false,
            query: TextEdit::new(""),
            results: Vec::new(),
            selected: 0,
            server: ServerSearchState::Idle,
            generation: 0,
        }
    }
}

impl SearchState {
    /// Resets query, results, selection, and server-search generation while setting `open`.
    pub fn reset(&mut self, open: bool) {
        self.open = open;
        self.query.clear();
        self.results.clear();
        self.selected = 0;
        self.server = ServerSearchState::Idle;
        self.generation = self.generation.wrapping_add(1);
    }
}

/// Moves the selected search result one row in `direction` within the current result list.
pub fn move_selection(app: &mut NormieApp, direction: ListNavDirection) {
    let count = app.search.results.len();
    step_selection_clamped(&mut app.search.selected, count, direction);
}

fn handle_search_nav_key(app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx, allow_jk: bool) -> bool {
    if ev.key == Key::Escape {
        app.close_search(Some(tx));
        return true;
    }
    if ev.key == Key::Enter && (ev.mods.cmd || ev.mods.ctrl) {
        return app.trigger_server_search(Some(tx));
    }
    if let Some(direction) = list_nav_direction(ev, allow_jk) {
        move_selection(app, direction);
        return true;
    }
    if allow_jk && ev.key == Key::Enter {
        return app.open_selected_search_result(Some(tx));
    }
    false
}

/// Renders the `/` Search modal overlay.
pub fn view(state: &NormieApp, cx: &Cx<NormieApp>, palette: &ThemePalette) -> El {
    let is_compact = is_compact_viewport(cx);
    let [safe_top, safe_right, safe_bottom, safe_left] = cx.safe_area();
    let bottom_pad = safe_bottom.max(cx.keyboard_inset());
    let base_size = f32::from(state.appearance.size);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);
    let kbd_style = TextStyle::new((base_size - 2.0).max(10.0), 500.0).family(Family::Mono);

    let results = &state.search.results;
    let selected = if results.is_empty() {
        0
    } else {
        state.search.selected.min(results.len() - 1)
    };
    let has_query = server_query(&state.search.query.text).is_some();

    let placeholder = if is_compact {
        "Search mail…"
    } else {
        r#"Search: words, "phrase", from:, to:, subject:, label:, is:unread, has:attachment"#
    };

    let mut input = text_input(&state.search.query, body_style)
        .key("search-input")
        .label("Search mail")
        .grow(1.0)
        .min_w(0.0)
        .px(12.0)
        .py(if is_compact { 10.0 } else { 9.0 })
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.line2)
        .color(palette.fg)
        .placeholder(placeholder, palette.fg3)
        .caret(palette.accent, palette.sel)
        .single_line()
        .autofocus()
        .on_edit(|app: &mut NormieApp| &mut app.search.query)
        .on_input_change(|app: &mut NormieApp, _tx| {
            app.run_local_search();
        })
        .on_submit(|app: &mut NormieApp, tx: &mut Tx| {
            app.open_selected_search_result(Some(tx));
        })
        .on_input_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_search_nav_key(app, ev, tx, false)
        });
    if is_compact {
        input = input.min_h(44.0);
    }

    let mut search_bar = row()
        .key("search-bar")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(input);

    if is_compact {
        search_bar = search_bar.child(
            el().key("search-close-btn")
                .role("button")
                .label("Close search")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .min_w(44.0)
                .min_h(44.0)
                .px(12.0)
                .center()
                .radius(8.0)
                .fill(palette.well)
                .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                    app.close_search(Some(tx));
                })
                .child(text("Close").font(kbd_style).color(palette.fg2)),
        );
    }

    let count_badge = has_query.then(|| {
        let count_text = if is_compact {
            format!("{} local", results.len())
        } else {
            format!("{}", results.len())
        };
        el().key("search-count")
            .px(7.0)
            .py(3.0)
            .radius(5.0)
            .fill(palette.well)
            .child(text(count_text).font(kbd_style).color(palette.fg2))
    });

    let server_btn = |label: &'static str| {
        let mut btn = el()
            .key("search-server-btn")
            .role("button")
            .label(label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(if is_compact { 14.0 } else { 10.0 })
            .py(if is_compact { 10.0 } else { 7.0 })
            .center()
            .radius(if is_compact { 8.0 } else { 6.0 })
            .fill(palette.well)
            .border(1.0, palette.line2)
            .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                app.trigger_server_search(Some(tx));
            })
            .child(
                text(label)
                    .font(if is_compact { bold_style } else { label_style })
                    .color(palette.fg),
            );
        if is_compact {
            btn = btn.min_h(44.0);
        }
        btn
    };

    let server_status = match &state.search.server {
        ServerSearchState::Searching => Some(
            el().key("search-server-status").px(6.0).min_w(0.0).child(
                text("Searching server…")
                    .font(label_style)
                    .color(palette.fg3)
                    .min_w(0.0)
                    .wrap(),
            ),
        ),
        ServerSearchState::Done { fetched } => {
            let note = if *fetched > 0 {
                format!("Server searched (+{fetched})")
            } else {
                "Server searched".to_string()
            };
            Some(
                el().key("search-server-status").px(6.0).min_w(0.0).child(
                    text(note)
                        .font(label_style)
                        .color(palette.fg3)
                        .min_w(0.0)
                        .wrap(),
                ),
            )
        }
        ServerSearchState::Error(err) => Some(
            el().key("search-server-status").px(6.0).min_w(0.0).child(
                text(format!("Server error: {err}"))
                    .font(label_style)
                    .color(palette.accent)
                    .min_w(0.0)
                    .wrap(),
            ),
        ),
        ServerSearchState::Idle => None,
    };

    let server_btn_el = if has_query
        && matches!(
            state.search.server,
            ServerSearchState::Idle | ServerSearchState::Error(_)
        ) {
        Some(server_btn(if is_compact {
            "Search server"
        } else {
            "Search older mail on server"
        }))
    } else {
        None
    };

    let mut mobile_action_bar: Option<El> = None;
    if is_compact {
        if has_query {
            let mut bar = row()
                .key("search-server-bar")
                .w_full()
                .gap(8.0)
                .center_y()
                .justify_between();
            let mut left = row().grow(1.0).min_w(0.0).gap(6.0).center_y();
            if let Some(badge) = count_badge {
                left = left.child(badge);
            }
            if let Some(status) = server_status {
                left = left.child(status.grow(1.0));
            }
            bar = bar.child(left);
            if let Some(btn) = server_btn_el {
                bar = bar.child(btn);
            }
            mobile_action_bar = Some(bar);
        }
    } else {
        if let Some(badge) = count_badge {
            search_bar = search_bar.child(badge);
        }
        if let Some(status) = server_status {
            search_bar = search_bar.child(status);
        } else if let Some(btn) = server_btn_el {
            search_bar = search_bar.child(btn);
        }
    }

    let mut list = col()
        .key("search-results")
        .role("listbox")
        .label("Search results")
        .w_full()
        .gap(if is_compact { 4.0 } else { 2.0 })
        .focusable(true)
        .scroll(ScrollSpec::default())
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_search_nav_key(app, ev, tx, true)
        });
    if is_compact {
        list = list.grow(1.0).min_h(0.0);
    } else {
        list = list.max_h(390.0);
    }

    if !has_query {
        let hint = if is_compact {
            "Search cached mail offline by words, from:, subject:, label:, is:unread"
        } else {
            "Operators: from:  to:  subject:  label:  is:unread  is:starred  has:attachment  after:YYYY-MM-DD  before:YYYY-MM-DD"
        };
        list = list.child(
            el().key("search-empty")
                .w_full()
                .px(8.0)
                .py(20.0)
                .center()
                .child(
                    text(hint)
                        .font(label_style)
                        .color(palette.fg3)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    } else if results.is_empty() {
        let empty_msg = match state.search.server {
            ServerSearchState::Searching => "Searching server…",
            ServerSearchState::Done { .. } => "No matching Threads found locally or on server",
            ServerSearchState::Error(_) if is_compact => {
                "No local matches — check connection and try Search server"
            }
            _ if is_compact => "No local matches — tap Search server for older mail",
            _ => "No local matches — press ⌘↵ to search older mail on server",
        };
        list = list.child(
            el().key("search-empty")
                .w_full()
                .px(8.0)
                .py(20.0)
                .center()
                .child(
                    text(empty_msg)
                        .font(body_style)
                        .color(palette.fg3)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    } else {
        for (i, r) in results.iter().enumerate() {
            let is_sel = i == selected;
            let dot_color = if r.unread {
                palette.accent
            } else {
                Color::TRANSPARENT
            };
            let from_font = if r.unread { bold_style } else { body_style };
            let subj_font = if is_sel || r.unread {
                bold_style
            } else {
                body_style
            };
            let row_key = format!("search-result-{}-{}", r.account_id, r.thread_key);
            if is_compact {
                let mut top_line = row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
                    .child(
                        text(&r.from)
                            .font(from_font)
                            .color(if r.unread { palette.fg } else { palette.fg2 })
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    );
                if r.count > 1 {
                    top_line = top_line.child(
                        text(format!("{}", r.count))
                            .font(kbd_style)
                            .color(palette.fg3),
                    );
                }
                let bottom_line = row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .pl(14.0)
                    .child(
                        text(&r.subject)
                            .font(subj_font)
                            .color(if is_sel || r.unread {
                                palette.fg
                            } else {
                                palette.fg2
                            })
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        text(&r.snippet)
                            .font(label_style)
                            .color(palette.fg3)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    );
                let item_row = col()
                    .key(row_key)
                    .role("button")
                    .label(format!("{}: {}", r.from, r.subject))
                    .focusable(true)
                    .w_full()
                    .min_h(56.0)
                    .px(12.0)
                    .py(10.0)
                    .gap(4.0)
                    .justify_center()
                    .radius(8.0)
                    .cursor(Cursor::Pointer)
                    .fill(if is_sel {
                        palette.sel
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                        app.open_search_result_at(i, Some(tx));
                    })
                    .child(top_line)
                    .child(bottom_line);
                list = list.child(item_row);
            } else {
                let mut item_row = row()
                    .key(row_key)
                    .w_full()
                    .px(12.0)
                    .py(8.0)
                    .gap(10.0)
                    .radius(6.0)
                    .center_y()
                    .cursor(Cursor::Pointer)
                    .fill(if is_sel {
                        palette.sel
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                        app.open_search_result_at(i, Some(tx));
                    })
                    .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
                    .child(
                        text(&r.from)
                            .font(from_font)
                            .color(if r.unread { palette.fg } else { palette.fg2 })
                            .w(150.0)
                            .truncate(),
                    )
                    .child(
                        text(&r.subject)
                            .font(subj_font)
                            .color(if is_sel || r.unread {
                                palette.fg
                            } else {
                                palette.fg2
                            })
                            .w(230.0)
                            .truncate(),
                    )
                    .child(
                        text(&r.snippet)
                            .font(label_style)
                            .color(palette.fg3)
                            .grow(1.0)
                            .truncate(),
                    );

                if r.count > 1 {
                    item_row = item_row.child(
                        text(format!("{}", r.count))
                            .font(kbd_style)
                            .color(palette.fg3),
                    );
                }
                list = list.child(item_row);
            }
        }
    }

    let is_wide_touch = is_wide_touch_viewport(cx);
    let mut dialog = col()
        .key("search-modal")
        .role("dialog")
        .label("Search")
        .px(if is_compact { 12.0 } else { 14.0 })
        .py(if is_compact { 12.0 } else { 14.0 })
        .gap(10.0)
        .modal_tx(true, |app: &mut NormieApp, tx: &mut Tx| {
            app.close_search(Some(tx));
        })
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_search_nav_key(app, ev, tx, true)
        })
        .child(search_bar);

    if is_compact {
        dialog = dialog.w_full().h_full().min_h(0.0).fill(palette.ground);
        if is_wide_touch {
            dialog = dialog.max_w(720.0);
        }
        if let Some(action_bar) = mobile_action_bar {
            dialog = dialog.child(action_bar);
        }
        dialog = dialog.child(list);

        let mut backdrop = col()
            .key("search-backdrop")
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
        let footer = row()
            .key("search-footer")
            .w_full()
            .pt(6.0)
            .gap(16.0)
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], palette.line)
            .child(text("↵ open Thread").font(kbd_style).color(palette.fg3))
            .child(
                text("⌘↵ search older mail on server")
                    .font(kbd_style)
                    .color(palette.fg3),
            )
            .child(text("↑↓ / j k select").font(kbd_style).color(palette.fg3))
            .child(text("esc close").font(kbd_style).color(palette.fg3));
        dialog = dialog
            .w(740.0)
            .radius(12.0)
            .fill(palette.paper)
            .border(1.0, palette.line2)
            .child(list)
            .child(footer);

        el().key("search-backdrop")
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
}
