//! `?` keyboard shortcut help overlay reflecting active bindings (including `keymap.json` overrides).

use crate::app::NormieApp;
use crate::ui::theme::ThemePalette;
use normie_core::keymap::help_sections;
use rune::{Color, El, Family, Key, KeyEvent, ScrollSpec, TextStyle, Tx, col, el, row, text};

/// Renders the `?` keyboard shortcut help modal overlay.
pub fn view(state: &NormieApp, palette: &ThemePalette) -> El {
    let base_size = f32::from(state.appearance.size);
    let title_style = TextStyle::new(base_size + 2.0, 600.0).family(Family::Sans);
    let section_style = TextStyle::new((base_size - 1.0).max(11.0), 600.0).family(Family::Sans);
    let body_style = TextStyle::new(base_size, 400.0).family(Family::Sans);
    let hint_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);
    let kbd_style = TextStyle::new((base_size - 2.0).max(10.0), 500.0).family(Family::Mono);

    let sections = help_sections(&state.actions);
    let mut body = col()
        .key("key-help-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(16.0)
        .scroll(ScrollSpec::default());

    for sec in sections {
        let mut sec_col = col()
            .key(format!("help-sec-{}", sec.title))
            .w_full()
            .gap(6.0)
            .child(text(&sec.title).font(section_style).color(palette.fg2));

        for r in sec.rows {
            let mut keys_row = row().gap(6.0).center_y();
            for k in &r.keys {
                keys_row = keys_row.child(
                    el().px(7.0)
                        .py(3.0)
                        .radius(5.0)
                        .fill(palette.well)
                        .border(1.0, palette.line2)
                        .child(text(k).font(kbd_style).color(palette.fg)),
                );
            }
            sec_col = sec_col.child(
                row()
                    .key(format!("help-row-{}-{}", sec.title, r.name))
                    .w_full()
                    .py(4.0)
                    .px(6.0)
                    .justify_between()
                    .center_y()
                    .child(text(&r.name).font(body_style).color(palette.fg))
                    .child(keys_row),
            );
        }
        body = body.child(sec_col);
    }

    let header = row()
        .key("key-help-header")
        .w_full()
        .justify_between()
        .center_y()
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(text("Keys").font(title_style).color(palette.fg))
                .child(
                    text("· everything is also in ⌘K · change them in keymap.json")
                        .font(hint_style)
                        .color(palette.fg3),
                ),
        )
        .child(
            el().key("key-help-close")
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(palette.well)
                .border(1.0, palette.line)
                .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                    app.close_overlays(Some(tx));
                })
                .child(text("Esc").font(kbd_style).color(palette.fg2)),
        );

    let dialog = col()
        .key("key-help-modal")
        .role("dialog")
        .label("Keyboard shortcuts")
        .w(660.0)
        .h(540.0)
        .px(20.0)
        .py(20.0)
        .gap(14.0)
        .radius(12.0)
        .fill(palette.paper)
        .border(1.0, palette.line2)
        .focusable(true)
        .autofocus()
        .modal_tx(true, |app: &mut NormieApp, tx: &mut Tx| {
            app.close_overlays(Some(tx));
        })
        .on_key(|app: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx| {
            if matches!(&ev.key, Key::Text(t) if t == "?") {
                app.close_overlays(Some(tx));
                return true;
            }
            false
        })
        .child(header)
        .child(body);

    el().key("key-help-backdrop")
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
