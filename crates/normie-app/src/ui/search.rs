//! `/` structured Search modal overlay with live SQLite FTS5 results and on-demand server search.

use crate::app::NormieApp;
use crate::ui::theme::ThemePalette;
use normie_core::domain::ThreadRow;
use normie_core::search::server_query;
use rune::{
    Color, Cursor, El, Family, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row,
    text, text_input,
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

/// Moves the selected search result by `delta` within the current result list.
pub fn move_selection(app: &mut NormieApp, delta: isize) {
    let count = app.search.results.len();
    if count == 0 {
        app.search.selected = 0;
        return;
    }
    let current = app.search.selected.min(count - 1) as isize;
    app.search.selected = (current + delta).clamp(0, (count - 1) as isize) as usize;
}

fn handle_search_nav_key(app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx, allow_jk: bool) -> bool {
    if ev.key == Key::Escape {
        app.close_search(Some(tx));
        return true;
    }
    if ev.key == Key::Enter && (ev.mods.cmd || ev.mods.ctrl) {
        return app.trigger_server_search(Some(tx));
    }
    match &ev.key {
        Key::Down => {
            move_selection(app, 1);
            true
        }
        Key::Up => {
            move_selection(app, -1);
            true
        }
        Key::Command(ch) if *ch == 'n' || *ch == 'j' => {
            move_selection(app, 1);
            true
        }
        Key::Command(ch) if *ch == 'p' || *ch == 'k' => {
            move_selection(app, -1);
            true
        }
        Key::Text(t) if ev.mods.ctrl && (t == "n" || t == "j") => {
            move_selection(app, 1);
            true
        }
        Key::Text(t) if ev.mods.ctrl && (t == "p" || t == "k") => {
            move_selection(app, -1);
            true
        }
        Key::Text(t) if allow_jk && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && t == "j" => {
            move_selection(app, 1);
            true
        }
        Key::Text(t) if allow_jk && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && t == "k" => {
            move_selection(app, -1);
            true
        }
        Key::Enter if allow_jk => app.open_selected_search_result(Some(tx)),
        _ => false,
    }
}

/// Renders the `/` Search modal overlay.
pub fn view(state: &NormieApp, palette: &ThemePalette) -> El {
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

    let input = text_input(&state.search.query, body_style)
        .key("search-input")
        .label("Search mail")
        .grow(1.0)
        .min_w(0.0)
        .px(12.0)
        .py(9.0)
        .radius(8.0)
        .fill(palette.well)
        .border(1.0, palette.line2)
        .color(palette.fg)
        .placeholder(
            r#"Search: words, "phrase", from:, to:, subject:, label:, is:unread, has:attachment"#,
            palette.fg3,
        )
        .caret(palette.accent, palette.sel)
        .single_line()
        .autofocus()
        .on_edit(|app: &mut NormieApp| &mut app.search.query)
        .on_input_change(|app: &mut NormieApp, _tx| {
            app.run_local_search();
        })
        .on_submit(|app: &mut NormieApp, tx| {
            app.open_selected_search_result(Some(tx));
        })
        .on_input_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_search_nav_key(app, ev, tx, false)
        });

    let mut search_bar = row()
        .key("search-bar")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(input);

    if has_query {
        search_bar = search_bar.child(
            el().key("search-count")
                .px(7.0)
                .py(3.0)
                .radius(5.0)
                .fill(palette.well)
                .child(
                    text(format!("{}", results.len()))
                        .font(kbd_style)
                        .color(palette.fg2),
                ),
        );
    }

    match &state.search.server {
        ServerSearchState::Searching => {
            search_bar = search_bar.child(
                el().key("search-server-status").px(6.0).child(
                    text("Searching server…")
                        .font(label_style)
                        .color(palette.fg3),
                ),
            );
        }
        ServerSearchState::Done { fetched } => {
            let note = if *fetched > 0 {
                format!("Server searched (+{fetched})")
            } else {
                "Server searched".to_string()
            };
            search_bar = search_bar.child(
                el().key("search-server-status")
                    .px(6.0)
                    .child(text(note).font(label_style).color(palette.fg3)),
            );
        }
        ServerSearchState::Error(err) => {
            search_bar = search_bar.child(
                el().key("search-server-status").px(6.0).child(
                    text(format!("Server error: {err}"))
                        .font(label_style)
                        .color(palette.accent),
                ),
            );
        }
        ServerSearchState::Idle if has_query => {
            search_bar = search_bar.child(
                el().key("search-server-btn")
                    .role("button")
                    .label("Search older mail on server")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .px(10.0)
                    .py(7.0)
                    .radius(6.0)
                    .fill(palette.well)
                    .border(1.0, palette.line2)
                    .on_press_tx(|app: &mut NormieApp, tx| {
                        app.trigger_server_search(Some(tx));
                    })
                    .child(
                        text("Search older mail on server")
                            .font(label_style)
                            .color(palette.fg),
                    ),
            );
        }
        ServerSearchState::Idle => {}
    }

    let mut list = col()
        .key("search-results")
        .role("listbox")
        .label("Search results")
        .w_full()
        .max_h(390.0)
        .gap(2.0)
        .focusable(true)
        .scroll(ScrollSpec::default())
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_search_nav_key(app, ev, tx, true)
        });

    if !has_query {
        list = list.child(
            el().key("search-empty")
                .w_full()
                .py(20.0)
                .center()
                .child(
                    text("Operators: from:  to:  subject:  label:  is:unread  is:starred  has:attachment  after:YYYY-MM-DD  before:YYYY-MM-DD")
                        .font(label_style)
                        .color(palette.fg3),
                ),
        );
    } else if results.is_empty() {
        let empty_msg = match state.search.server {
            ServerSearchState::Searching => "Searching older mail on server…",
            ServerSearchState::Done { .. } => "No matching Threads found locally or on server",
            _ => "No local matches — press ⌘↵ to search older mail on server",
        };
        list = list.child(
            el().key("search-empty")
                .w_full()
                .py(20.0)
                .center()
                .child(text(empty_msg).font(body_style).color(palette.fg3)),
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
            let mut item_row = row()
                .key(format!("search-result-{}-{}", r.account_id, r.thread_key))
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
                .on_press_tx(move |app: &mut NormieApp, tx| {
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

    let dialog = col()
        .key("search-modal")
        .role("dialog")
        .label("Search")
        .w(740.0)
        .px(14.0)
        .py(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .modal_tx(true, |app: &mut NormieApp, tx| {
            app.close_search(Some(tx));
        })
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            handle_search_nav_key(app, ev, tx, true)
        })
        .child(search_bar)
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
