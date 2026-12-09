//! Reader view: toolbar, subject header, blocked-image banner, and hosted `WKWebView` slot.

use crate::app::NormieApp;
use crate::commands::dispatch_command;
use crate::reader::OpenReader;
use crate::ui::sync_badge;
use crate::ui::theme::ThemePalette;
use crate::ui::toasts::ToastKind;
use rune::{El, Family, TextStyle, col, el, row, text};

/// Builds the Reader element tree when a `Thread` is open.
/// `titlebar_inset` is `Cx::titlebar_inset`: the traffic lights' width over the toolbar's leading edge.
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
                       caption: String,
                       cmd_id: &'static str,
                       active: bool| {
        el().key(key)
            .role("button")
            .label(a11y_label)
            .px(10.0)
            .py(5.0)
            .radius(6.0)
            .fill(if active { palette.sel } else { palette.well })
            .border(1.0, if active { palette.accent } else { palette.line })
            .on_press_tx(move |app: &mut NormieApp, tx| {
                dispatch_command(app, cmd_id, Some(tx));
            })
            .child(text(caption).font(mono_style).color(if active {
                palette.accent
            } else {
                palette.fg2
            }))
    };

    let toolbar = row()
        .key("reader-bar")
        .role("toolbar")
        .label("Thread")
        .w_full()
        .h(44.0)
        .pl(16.0 + titlebar_inset)
        .pr(16.0)
        .window_drag()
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
                .child(sync_badge::view(state, palette, label_style))
                .child(toolbar_btn(
                    "reader-reply",
                    "Reply",
                    "Reply · r".to_string(),
                    "compose.reply",
                    false,
                ))
                .child(toolbar_btn(
                    "reader-reply-all",
                    "Reply All",
                    "Reply All · a".to_string(),
                    "compose.replyAll",
                    false,
                ))
                .child(toolbar_btn(
                    "reader-forward",
                    "Forward",
                    "Forward · f".to_string(),
                    "compose.forward",
                    false,
                ))
                .child(toolbar_btn(
                    "reader-star",
                    if is_starred { "Unstar" } else { "Star" },
                    if is_starred {
                        "★ Starred · s".to_string()
                    } else {
                        "Star · s".to_string()
                    },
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
                    if is_unread {
                        "Mark read · u".to_string()
                    } else {
                        "Unread · u".to_string()
                    },
                    "thread.toggleRead",
                    false,
                ))
                .child(toolbar_btn(
                    "reader-mute",
                    if is_muted { "Unmute" } else { "Mute" },
                    if is_muted {
                        "Unmute · m".to_string()
                    } else {
                        "Mute · m".to_string()
                    },
                    "thread.mute",
                    is_muted,
                ))
                .child(toolbar_btn(
                    "reader-label",
                    "Apply Label",
                    "Label · l".to_string(),
                    "thread.label",
                    false,
                ))
                .child(toolbar_btn(
                    "reader-delete",
                    "Delete",
                    "Delete · #".to_string(),
                    "thread.delete",
                    false,
                ))
                .child(toolbar_btn(
                    "reader-done",
                    "Done",
                    "Done · e".to_string(),
                    "thread.done",
                    false,
                )),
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
        .px(28.0)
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

    if let Some(latest_toast) = state.toasts.last() {
        let is_err = latest_toast.kind == ToastKind::Error;
        root = root.child(
            row()
                .key("reader-toast-banner")
                .role(if is_err { "alert" } else { "status" })
                .label(latest_toast.text.clone())
                .w_full()
                .px(28.0)
                .py(8.0)
                .fill(palette.paper)
                .border(
                    1.0,
                    if is_err {
                        palette.accent
                    } else {
                        palette.line2
                    },
                )
                .child(text(&latest_toast.text).font(label_style).color(if is_err {
                    palette.accent
                } else {
                    palette.fg
                })),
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
