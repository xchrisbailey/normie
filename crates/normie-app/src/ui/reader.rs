//! Reader view: toolbar, subject header, blocked-image banner, and hosted `WKWebView` slot.

use crate::app::NormieApp;
use crate::commands::dispatch_command;
use crate::reader::OpenReader;
use crate::ui::theme::ThemePalette;
use crate::ui::toasts::ToastKind;
use crate::ui::{icons, sync_badge};
use rune::{Color, Cursor, El, Family, TextStyle, Tx, col, el, row, text};

/// Builds the Reader element tree centered at the configured zen column width.
pub fn view(
    state: &NormieApp,
    open: &OpenReader,
    palette: &ThemePalette,
    titlebar_inset: f32,
) -> El {
    let base_size = f32::from(state.appearance.size);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let subject_style = TextStyle::new((base_size + 5.0).max(18.0), 600.0).family(Family::Sans);
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Mono);
    let col_w = state.appearance.column_width_px();
    let top_drag_h = if titlebar_inset > 0.0 { 40.0 } else { 16.0 };

    // Sync document HTML / WKWebView state when not covered by a modal overlay.
    state
        .reader_host
        .sync_document(open, palette, state.has_modal_overlay());

    let selected_row = state.selected_row();
    let is_starred = selected_row.is_some_and(|r| r.starred);
    let is_unread = selected_row.is_some_and(|r| r.unread);
    let is_muted = selected_row.is_some_and(|r| r.tags.muted);

    let toolbar_btn = |key: &'static str,
                       a11y_label: &'static str,
                       svg: Option<&'static rune::Icon>,
                       caption: String,
                       cmd_id: &'static str,
                       active: bool| {
        let fg = if active { palette.accent } else { palette.fg2 };
        let mut btn = row()
            .key(key)
            .role("button")
            .label(a11y_label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .h(28.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(6.0)
            .fill(if active { palette.sel } else { palette.well })
            .border(1.0, if active { palette.accent } else { palette.line })
            .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                dispatch_command(app, cmd_id, Some(tx));
            });
        if let Some(icon_def) = svg {
            btn = btn.child(icons::svg_icon(icon_def, 14.0, fg));
        }
        if !caption.is_empty() {
            btn = btn.child(text(caption).font(mono_style).color(fg));
        }
        btn
    };

    let toolbar = col()
        .key("reader-bar")
        .role("toolbar")
        .label("Thread")
        .w_full()
        .pt(top_drag_h)
        .pb(10.0)
        .window_drag()
        .items_center()
        .fill(palette.ground)
        .child(
            row()
                .w_full()
                .max_w(col_w)
                .h(36.0)
                .gap(8.0)
                .center_y()
                .justify_between()
                .child(
                    row()
                        .key("reader-back")
                        .role("button")
                        .label("Back to Unified Inbox")
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .px(8.0)
                        .py(5.0)
                        .gap(4.0)
                        .center_y()
                        .radius(6.0)
                        .fill(Color::TRANSPARENT)
                        .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                            dispatch_command(app, "reader.close", Some(tx));
                        })
                        .child(icons::svg_icon(&icons::BACK_ICON, 16.0, palette.fg2))
                        .child(text("Back").font(bold_style).color(palette.fg)),
                )
                .child(
                    row()
                        .gap(4.0)
                        .center_y()
                        .child(sync_badge::view(state, palette, label_style))
                        .child(toolbar_btn(
                            "reader-reply",
                            "Reply",
                            Some(&icons::REPLY_ICON),
                            "Reply".to_string(),
                            "compose.reply",
                            false,
                        ))
                        .child(toolbar_btn(
                            "reader-reply-all",
                            "Reply All",
                            None,
                            "All".to_string(),
                            "compose.replyAll",
                            false,
                        ))
                        .child(toolbar_btn(
                            "reader-forward",
                            "Forward",
                            None,
                            "Fwd".to_string(),
                            "compose.forward",
                            false,
                        ))
                        .child(toolbar_btn(
                            "reader-star",
                            if is_starred { "Unstar" } else { "Star" },
                            Some(if is_starred {
                                &icons::STAR_FILLED_ICON
                            } else {
                                &icons::STAR_ICON
                            }),
                            String::new(),
                            "thread.star",
                            is_starred,
                        ))
                        .child(toolbar_btn(
                            "reader-read",
                            if is_unread {
                                "Mark Read"
                            } else {
                                "Mark Unread"
                            },
                            None,
                            if is_unread {
                                "Read".to_string()
                            } else {
                                "Unread".to_string()
                            },
                            "thread.toggleRead",
                            false,
                        ))
                        .child(toolbar_btn(
                            "reader-mute",
                            if is_muted { "Unmute" } else { "Mute" },
                            None,
                            if is_muted {
                                "Unmute".to_string()
                            } else {
                                "Mute".to_string()
                            },
                            "thread.mute",
                            is_muted,
                        ))
                        .child(toolbar_btn(
                            "reader-label",
                            "Apply Label",
                            None,
                            "Label".to_string(),
                            "thread.label",
                            false,
                        ))
                        .child(toolbar_btn(
                            "reader-delete",
                            "Delete",
                            None,
                            "#".to_string(),
                            "thread.delete",
                            false,
                        ))
                        .child(toolbar_btn(
                            "reader-done",
                            "Done",
                            Some(&icons::DONE_ICON),
                            "Done".to_string(),
                            "thread.done",
                            false,
                        )),
                ),
        );

    let subject_text = if open.subject.is_empty() {
        "(no subject)"
    } else {
        open.subject.as_str()
    };

    let applied_labels = selected_row
        .map(|r| r.tags.labels.as_slice())
        .unwrap_or(&[]);
    let mut subject_col = col()
        .key("reader-subject")
        .w_full()
        .max_w(col_w)
        .py(14.0)
        .gap(8.0)
        .fill(palette.ground)
        .child(
            text(subject_text)
                .font(subject_style)
                .color(palette.fg)
                .wrap(),
        );
    if !applied_labels.is_empty() {
        let mut chips = row().key("reader-labels").gap(6.0).center_y();
        for lbl in applied_labels {
            chips = chips.child(
                el().key(format!("reader-label-chip-{lbl}"))
                    .label(format!("Label: {lbl}"))
                    .px(7.0)
                    .py(2.0)
                    .radius(4.0)
                    .fill(palette.well)
                    .border(1.0, palette.line)
                    .child(text(lbl).font(mono_style).color(palette.fg2)),
            );
        }
        subject_col = subject_col.child(chips);
    }
    let subject_header = subject_col;

    let mut root = col()
        .key("reader-root")
        .w_full()
        .h_full()
        .px(24.0)
        .items_center()
        .fill(palette.ground)
        .child(toolbar)
        .child(subject_header);

    let blocked_count = open.blocked_message_count();
    if blocked_count > 0 {
        let always_label = if blocked_count == 1 {
            "Always from this sender"
        } else {
            "Always from these senders"
        };
        let img_btn = |key: &'static str,
                       a11y_label: &'static str,
                       caption: &'static str,
                       shortcut: &'static str,
                       cmd_id: &'static str| {
            row()
                .key(key)
                .role("button")
                .label(a11y_label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(8.0)
                .py(4.0)
                .gap(5.0)
                .center_y()
                .radius(5.0)
                .fill(palette.sel)
                .border(1.0, palette.line2)
                .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                    dispatch_command(app, cmd_id, Some(tx));
                })
                .child(text(caption).font(label_style).color(palette.fg))
                .child(text(shortcut).font(mono_style).color(palette.fg2))
        };
        let images_bar = row()
            .key("images-bar")
            .role("note")
            .w_full()
            .max_w(col_w)
            .px(12.0)
            .py(8.0)
            .gap(10.0)
            .center_y()
            .radius(8.0)
            .fill(palette.well)
            .border(1.0, palette.line)
            .child(
                text("Remote images are hidden. Loading them tells the sender you opened this.")
                    .font(label_style)
                    .color(palette.fg2)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            )
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(img_btn(
                        "load-images-btn",
                        "Load images",
                        "Load images",
                        "i",
                        "reader.images",
                    ))
                    .child(img_btn(
                        "always-images-btn",
                        always_label,
                        always_label,
                        "⇧I",
                        "reader.imagesAlways",
                    )),
            );
        root = root.child(images_bar);
    }

    if let Some(note) = &open.status_note {
        root = root.child(
            el().key("reader-status")
                .w_full()
                .max_w(col_w)
                .px(12.0)
                .py(6.0)
                .radius(8.0)
                .fill(palette.paper)
                .child(
                    text(note)
                        .font(label_style)
                        .color(palette.fg2)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    if let Some(latest_toast) = state.toasts.last() {
        let is_err = latest_toast.kind == ToastKind::Error;
        root = root.child(
            row()
                .key("reader-toast-banner")
                .role(if is_err { "alert" } else { "status" })
                .label(latest_toast.text.clone())
                .w_full()
                .max_w(col_w)
                .px(12.0)
                .py(8.0)
                .radius(8.0)
                .fill(palette.paper)
                .border(
                    1.0,
                    if is_err {
                        palette.accent
                    } else {
                        palette.line2
                    },
                )
                .child(
                    text(&latest_toast.text)
                        .font(label_style)
                        .color(if is_err { palette.accent } else { palette.fg })
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    // Whenever a modal overlay (Palette, KeyHelp, Settings) is open above the Reader, unmount the
    // NativeView so the WKWebView never composites on top of Rune's modal layer and cannot steal
    // keyboard input.
    if state.has_modal_overlay() {
        root = root.child(
            el().key("reader-hidden-under-modal")
                .w_full()
                .max_w(col_w)
                .grow(1.0)
                .min_h(0.0)
                .fill(palette.ground),
        );
    } else if open.doc.is_none() {
        root = root.child(
            el().key("reader-loading")
                .w_full()
                .max_w(col_w)
                .grow(1.0)
                .center()
                .child(text("Loading…").font(label_style).color(palette.fg3)),
        );
    } else {
        root = root.child(
            el().key("reader-webview")
                .w_full()
                .max_w(col_w)
                .grow(1.0)
                .min_h(0.0)
                .fill(palette.ground)
                .native_view(&state.reader_host.native_view),
        );
    }

    root
}
