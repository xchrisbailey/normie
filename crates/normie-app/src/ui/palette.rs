//! Command Palette modal overlay (`Cmd+K`), rendered cleanly above Inbox or Reader.

use crate::app::NormieApp;
use crate::ui::theme::ThemePalette;
use rune::{Color, El, Family, TextStyle, col, el, row, text, text_input};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCommandId {
    OpenSelected,
    CloseReader,
    LoadImages,
    AlwaysLoadImages,
    MarkDone,
    NextThread,
    PrevThread,
    Reply,
}

pub struct PaletteEntry {
    pub id: PaletteCommandId,
    pub label: &'static str,
    pub shortcut: &'static str,
}

/// Returns the list of commands matching the current context and filter query.
pub fn filtered_commands(state: &NormieApp) -> Vec<PaletteEntry> {
    let in_reader = state.reader.is_some();
    let has_blocked_images = state
        .reader
        .as_ref()
        .is_some_and(|r| r.has_blocked_remote_images());

    let mut all = Vec::new();
    if in_reader {
        all.push(PaletteEntry {
            id: PaletteCommandId::CloseReader,
            label: "Back to Unified Inbox",
            shortcut: "Esc",
        });
        if has_blocked_images {
            all.push(PaletteEntry {
                id: PaletteCommandId::LoadImages,
                label: "Load remote images",
                shortcut: "i",
            });
            all.push(PaletteEntry {
                id: PaletteCommandId::AlwaysLoadImages,
                label: "Always load images from sender",
                shortcut: "⇧I",
            });
        }
        all.push(PaletteEntry {
            id: PaletteCommandId::Reply,
            label: "Reply",
            shortcut: "r",
        });
    } else {
        all.push(PaletteEntry {
            id: PaletteCommandId::OpenSelected,
            label: "Open Thread",
            shortcut: "Enter",
        });
    }
    all.push(PaletteEntry {
        id: PaletteCommandId::MarkDone,
        label: "Mark Done",
        shortcut: "e",
    });
    all.push(PaletteEntry {
        id: PaletteCommandId::NextThread,
        label: "Next Thread",
        shortcut: "j",
    });
    all.push(PaletteEntry {
        id: PaletteCommandId::PrevThread,
        label: "Previous Thread",
        shortcut: "k",
    });

    let q = state.palette_query.text.trim().to_ascii_lowercase();
    if q.is_empty() {
        all
    } else {
        all.into_iter()
            .filter(|e| e.label.to_ascii_lowercase().contains(&q))
            .collect()
    }
}

/// Renders the Command Palette modal overlay centered over the active view.
pub fn view(state: &NormieApp, palette: &ThemePalette) -> El {
    let base_size = f32::from(state.appearance.size);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Mono);
    let entries = filtered_commands(state);

    let mut list = col().key("palette-list").w_full().gap(2.0);
    if entries.is_empty() {
        list = list.child(
            el().px(12.0).py(10.0).child(
                text("No matching commands")
                    .font(body_style)
                    .color(palette.fg3),
            ),
        );
    } else {
        for (idx, entry) in entries.into_iter().enumerate() {
            let cmd_id = entry.id;
            list = list.child(
                row()
                    .key(format!("palette-item-{idx}"))
                    .role("button")
                    .label(entry.label)
                    .w_full()
                    .px(12.0)
                    .py(8.0)
                    .radius(6.0)
                    .justify_between()
                    .center_y()
                    .fill(if idx == 0 {
                        palette.sel
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press_tx(move |app: &mut NormieApp, tx| {
                        app.run_palette_command(cmd_id, Some(tx));
                    })
                    .child(text(entry.label).font(body_style).color(palette.fg))
                    .child(text(entry.shortcut).font(mono_style).color(palette.fg3)),
            );
        }
    }

    let input_box = el()
        .w_full()
        .px(12.0)
        .py(10.0)
        .border(1.0, palette.line)
        .fill(palette.well)
        .radius(6.0)
        .child(
            text_input(&state.palette_query, body_style)
                .key("palette-input")
                .w_full()
                .single_line()
                .placeholder("Type a command…", palette.fg3)
                .caret_color(palette.accent)
                .on_edit(|app: &mut NormieApp| &mut app.palette_query),
        );

    let card = col()
        .key("command-palette")
        .w(520.0)
        .px(12.0)
        .py(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .child(input_box)
        .child(list);

    el().key("palette-scrim")
        .w_full()
        .h_full()
        .fill(Color::BLACK.alpha(0.45))
        .center()
        .modal_tx(true, |app: &mut NormieApp, tx| {
            app.close_palette(Some(tx));
        })
        .child(card)
}
