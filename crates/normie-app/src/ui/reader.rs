//! Reader view: toolbar, subject header, blocked-image banner, and hosted `WKWebView` slot.

use crate::app::NormieApp;
use crate::commands::dispatch_command;
use crate::reader::OpenReader;
use crate::ui::theme::ThemePalette;
use rune::{El, Family, TextStyle, col, el, row, text};

/// Builds the Reader element tree when a `Thread` is open.
pub fn view(state: &NormieApp, open: &OpenReader, palette: &ThemePalette) -> El {
    let base_size = f32::from(state.appearance.size);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let subject_style = TextStyle::new((base_size + 5.0).max(18.0), 600.0).family(Family::Sans);
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Mono);

    // Sync document HTML / WKWebView state when not covered by a modal overlay.
    state
        .reader_host
        .sync_document(open, palette, state.has_modal_overlay());

    let toolbar = row()
        .key("reader-bar")
        .role("toolbar")
        .label("Thread")
        .w_full()
        .h(44.0)
        .px(16.0)
        .gap(8.0)
        .center_y()
        .justify_between()
        .fill(palette.ground)
        .border(1.0, palette.line)
        .child(
            el().key("reader-back")
                .role("button")
                .label("Back to Unified Inbox")
                .px(10.0)
                .py(5.0)
                .radius(6.0)
                .fill(palette.sel)
                .on_press_tx(|app: &mut NormieApp, tx| {
                    dispatch_command(app, "reader.close", Some(tx));
                })
                .child(
                    text("← Unified Inbox · Esc")
                        .font(bold_style)
                        .color(palette.fg),
                ),
        )
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    el().key("reader-reply")
                        .role("button")
                        .label("Reply")
                        .px(10.0)
                        .py(5.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.line)
                        .on_press_tx(|app: &mut NormieApp, tx| {
                            dispatch_command(app, "compose.reply", Some(tx));
                        })
                        .child(text("Reply · r").font(mono_style).color(palette.fg2)),
                )
                .child(
                    el().key("reader-reply-all")
                        .role("button")
                        .label("Reply All")
                        .px(10.0)
                        .py(5.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.line)
                        .on_press_tx(|app: &mut NormieApp, tx| {
                            dispatch_command(app, "compose.replyAll", Some(tx));
                        })
                        .child(text("Reply All · a").font(mono_style).color(palette.fg2)),
                )
                .child(
                    el().key("reader-forward")
                        .role("button")
                        .label("Forward")
                        .px(10.0)
                        .py(5.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.line)
                        .on_press_tx(|app: &mut NormieApp, tx| {
                            dispatch_command(app, "compose.forward", Some(tx));
                        })
                        .child(text("Forward · f").font(mono_style).color(palette.fg2)),
                )
                .child(
                    el().key("reader-done")
                        .role("button")
                        .label("Done")
                        .px(10.0)
                        .py(5.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.line)
                        .on_press_tx(|app: &mut NormieApp, tx| {
                            dispatch_command(app, "thread.done", Some(tx));
                        })
                        .child(text("Done · e").font(mono_style).color(palette.fg2)),
                ),
        );

    let subject_text = if open.subject.is_empty() {
        "(no subject)"
    } else {
        open.subject.as_str()
    };

    let subject_header = el()
        .key("reader-subject")
        .w_full()
        .px(28.0)
        .py(14.0)
        .fill(palette.ground)
        .child(
            text(subject_text)
                .font(subject_style)
                .color(palette.fg)
                .wrap(),
        );

    let mut root = col()
        .key("reader-root")
        .w_full()
        .h_full()
        .fill(palette.ground)
        .child(toolbar)
        .child(subject_header);

    let blocked_count = open.blocked_message_count();
    if blocked_count > 0 {
        let always_label = if blocked_count == 1 {
            "Always from this sender · ⇧I"
        } else {
            "Always from these senders · ⇧I"
        };
        let images_bar = row()
            .key("images-bar")
            .w_full()
            .px(28.0)
            .py(8.0)
            .gap(10.0)
            .center_y()
            .fill(palette.well)
            .border(1.0, palette.line)
            .child(
                text("Remote images are hidden. Loading them tells the sender you opened this.")
                    .font(label_style)
                    .color(palette.fg2)
                    .grow(1.0),
            )
            .child(
                el().key("load-images-btn")
                    .role("button")
                    .label("Load images")
                    .px(10.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(palette.sel)
                    .on_press_tx(|app: &mut NormieApp, tx| {
                        dispatch_command(app, "reader.images", Some(tx));
                    })
                    .child(text("Load images · i").font(mono_style).color(palette.fg)),
            )
            .child(
                el().key("always-images-btn")
                    .role("button")
                    .label(always_label)
                    .px(10.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(palette.sel)
                    .on_press_tx(|app: &mut NormieApp, tx| {
                        dispatch_command(app, "reader.imagesAlways", Some(tx));
                    })
                    .child(text(always_label).font(mono_style).color(palette.fg)),
            );
        root = root.child(images_bar);
    }

    if let Some(note) = &open.status_note {
        root = root.child(
            el().key("reader-status")
                .w_full()
                .px(28.0)
                .py(6.0)
                .fill(palette.paper)
                .child(text(note).font(label_style).color(palette.fg2)),
        );
    }

    // Whenever a modal overlay (Palette, KeyHelp, Settings) is open above the Reader, unmount the
    // NativeView so the WKWebView never composites on top of Rune's modal layer and cannot steal
    // keyboard input.
    if state.has_modal_overlay() {
        root = root.child(
            el().key("reader-hidden-under-modal")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .fill(palette.ground),
        );
    } else if open.doc.is_none() {
        root = root.child(
            el().key("reader-loading")
                .w_full()
                .grow(1.0)
                .center()
                .child(text("Loading…").font(label_style).color(palette.fg3)),
        );
    } else {
        root = root.child(
            el().key("reader-webview")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .fill(palette.ground)
                .native_view(&state.reader_host.native_view),
        );
    }

    root
}
