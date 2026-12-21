//! Reader view: toolbar, subject header, blocked-image banner, and hosted `WKWebView` slot.

use crate::app::NormieApp;
use crate::commands::dispatch_command;
use crate::reader::OpenReader;
use crate::ui::inbox::{edge_pad, is_compact_viewport};
use crate::ui::theme::ThemePalette;
use crate::ui::toasts::ToastKind;
use crate::ui::{icons, sync_badge};
use rune::{
    Color, Cursor, Cx, Drag, El, Family, Haptic, ImpactStrength, Phase, ScrollSpec, SwipeEdge,
    TextStyle, Tx, col, el, row, text,
};

const EDGE_BACK_ZONE_PT: f32 = 24.0;
const EDGE_BACK_THRESHOLD_PT: f32 = 56.0;

/// Builds the Reader element tree centered at the configured zen column width (or full-screen on mobile).
pub fn view(
    state: &NormieApp,
    cx: &mut Cx<NormieApp>,
    open: &OpenReader,
    palette: &ThemePalette,
    titlebar_inset: f32,
) -> El {
    view_pane(state, cx, open, palette, titlebar_inset, false)
}

/// Builds the Reader view, optionally as the detail pane in an unfolded two-pane layout.
pub fn view_pane(
    state: &NormieApp,
    cx: &mut Cx<NormieApp>,
    open: &OpenReader,
    palette: &ThemePalette,
    titlebar_inset: f32,
    in_two_pane: bool,
) -> El {
    let base_size = f32::from(state.appearance.size);
    let bold_style = TextStyle::new(base_size, 600.0).family(Family::Sans);
    let subject_style = TextStyle::new((base_size + 5.0).max(18.0), 600.0).family(Family::Sans);
    let label_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);
    let mono_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Mono);
    let is_compact = is_compact_viewport(cx);
    let [safe_top, safe_right, safe_bottom, safe_left] = cx.safe_area();
    let col_w = state.appearance.column_width_px();
    let top_drag_h = if is_compact {
        safe_top.max(8.0)
    } else if titlebar_inset > 0.0 {
        40.0_f32.max(safe_top)
    } else {
        16.0_f32.max(safe_top)
    };

    // Sync document HTML / WKWebView state when not covered by a modal overlay.
    state
        .reader_host
        .sync_document(open, palette, state.has_modal_overlay());

    let active_row = state.thread_row_by_key(&open.key, Some((&open.account_id, &open.thread_key)));
    let is_starred = active_row.as_ref().is_some_and(|r| r.starred);
    let is_unread = active_row.as_ref().is_some_and(|r| r.unread);
    let is_muted = active_row.as_ref().is_some_and(|r| r.tags.muted);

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

    let back_title = if in_two_pane { "Close" } else { "Back" };
    let mut back_btn = row()
        .key("reader-back")
        .role("button")
        .label(if in_two_pane {
            "Close Thread"
        } else {
            "Back to Unified Inbox"
        })
        .focusable(true)
        .cursor(Cursor::Pointer)
        .gap(4.0)
        .center_y()
        .radius(if is_compact { 10.0 } else { 6.0 })
        .fill(Color::TRANSPARENT)
        .on_press(|app: &mut NormieApp, tx: &mut Tx| {
            dispatch_command(app, "reader.close", Some(tx));
        })
        .child(icons::svg_icon(&icons::BACK_ICON, 16.0, palette.fg2))
        .child(text(back_title).font(bold_style).color(palette.fg));
    if is_compact {
        back_btn = back_btn.min_w(44.0).h(44.0).px(10.0);
    } else {
        back_btn = back_btn.px(8.0).py(5.0);
    }

    let mut toolbar_inner = row()
        .w_full()
        .max_w(col_w)
        .gap(8.0)
        .center_y()
        .justify_between()
        .child(back_btn);

    if is_compact {
        toolbar_inner = toolbar_inner.min_h(44.0);
        if !in_two_pane {
            toolbar_inner = toolbar_inner.child(sync_badge::view(state, palette, label_style));
        }
    } else {
        toolbar_inner = toolbar_inner.h(36.0).child(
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
        );
    }

    let mut toolbar = col()
        .key("reader-bar")
        .role("toolbar")
        .label("Thread")
        .w_full()
        .pt(top_drag_h)
        .pb(if is_compact { 4.0 } else { 10.0 })
        .items_center()
        .fill(palette.ground)
        .child(toolbar_inner);
    if !is_compact {
        toolbar = toolbar.window_drag();
    }

    let subject_text = if open.subject.is_empty() {
        "(no subject)"
    } else {
        open.subject.as_str()
    };

    let applied_labels = active_row
        .as_ref()
        .map(|r| r.tags.labels.as_slice())
        .unwrap_or(&[]);
    let mut subject_col = col()
        .key("reader-subject")
        .w_full()
        .max_w(col_w)
        .py(if is_compact { 8.0 } else { 14.0 })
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

    let pad_left = if in_two_pane {
        16.0
    } else if is_compact {
        edge_pad(safe_left, 12.0)
    } else {
        24.0
    };
    let pad_right = if is_compact {
        edge_pad(safe_right, 12.0)
    } else {
        24.0
    };
    let mut root = col()
        .key("reader-root")
        .w_full()
        .h_full()
        .pl(pad_left)
        .pr(pad_right)
        .items_center()
        .fill(palette.ground)
        .child(toolbar)
        .child(subject_header);

    if is_compact && !in_two_pane {
        root = root.on_edge_drag(
            SwipeEdge::Left,
            EDGE_BACK_ZONE_PT,
            |app: &mut NormieApp, d: &mut Drag, tx: &mut Tx| {
                if d.phase == Phase::Up
                    && !d.cancelled()
                    && d.dx >= EDGE_BACK_THRESHOLD_PT
                    && d.dx > d.dy.abs() * 1.25
                {
                    tx.haptic(Haptic::Impact(ImpactStrength::Light));
                    app.close_reader(Some(tx));
                }
            },
        );
    }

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
            let mut btn = row()
                .key(key)
                .role("button")
                .label(a11y_label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .gap(5.0)
                .center()
                .radius(if is_compact { 8.0 } else { 5.0 })
                .fill(palette.sel)
                .border(1.0, palette.line2)
                .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                    dispatch_command(app, cmd_id, Some(tx));
                })
                .child(text(caption).font(label_style).color(palette.fg));
            if is_compact {
                btn = btn.grow(1.0).min_w(44.0).min_h(44.0).px(10.0).py(8.0);
            } else {
                btn = btn
                    .px(8.0)
                    .py(4.0)
                    .child(text(shortcut).font(mono_style).color(palette.fg2));
            }
            btn
        };
        let images_bar =
            if is_compact {
                col()
                .key("images-bar")
                .role("note")
                .w_full()
                .max_w(col_w)
                .px(12.0)
                .py(10.0)
                .gap(8.0)
                .radius(8.0)
                .fill(palette.well)
                .border(1.0, palette.line)
                .child(
                    text("Remote images are hidden. Loading them tells the sender you opened this.")
                        .font(label_style)
                        .color(palette.fg2)
                        .w_full()
                        .wrap(),
                )
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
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
                )
            } else {
                row()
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
                )
            };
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

    // Whenever a modal overlay (Palette, KeyHelp, Settings, More sheet) is open above the Reader,
    // unmount the NativeView so the WKWebView never composites on top of Rune's modal layer and
    // cannot steal keyboard input.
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

    if is_compact {
        let bottom_btn = |key: &'static str,
                          a11y_label: &'static str,
                          icon: &'static rune::Icon,
                          caption: &'static str,
                          cmd_id: Option<&'static str>| {
            row()
                .key(key)
                .role("button")
                .label(a11y_label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .grow(1.0)
                .min_w(44.0)
                .h(44.0)
                .px(8.0)
                .gap(5.0)
                .center()
                .radius(8.0)
                .fill(palette.well)
                .border(1.0, palette.line)
                .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                    tx.haptic(Haptic::Selection);
                    if let Some(cmd) = cmd_id {
                        dispatch_command(app, cmd, Some(tx));
                    } else {
                        app.open_reader_more(Some(tx));
                    }
                })
                .child(icons::svg_icon(icon, 16.0, palette.fg))
                .child(text(caption).font(label_style).color(palette.fg))
        };

        let bottom_bar = row()
            .key("reader-bottom-bar")
            .role("toolbar")
            .label("Thread actions")
            .w_full()
            .max_w(col_w)
            .pt(8.0)
            .pb(safe_bottom.max(8.0))
            .gap(8.0)
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], palette.line)
            .fill(palette.ground)
            .child(bottom_btn(
                "reader-done",
                "Done",
                &icons::DONE_ICON,
                "Done",
                Some("thread.done"),
            ))
            .child(bottom_btn(
                "reader-snooze",
                "Snooze",
                &icons::SNOOZE_ICON,
                "Snooze",
                Some("thread.snooze"),
            ))
            .child(bottom_btn(
                "reader-reply",
                "Reply",
                &icons::REPLY_ICON,
                "Reply",
                Some("compose.reply"),
            ))
            .child(bottom_btn(
                "reader-more",
                "More",
                &icons::MORE_ICON,
                "More",
                None,
            ));

        root = root.child(bottom_bar);
    }

    if state.reader_more_open {
        let sheet_btn =
            |key: &'static str, caption: &'static str, cmd_id: &'static str, accent: bool| {
                row()
                    .key(key)
                    .role("button")
                    .label(caption)
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .min_h(44.0)
                    .px(14.0)
                    .py(10.0)
                    .radius(8.0)
                    .center_y()
                    .fill(palette.well)
                    .border(1.0, palette.line)
                    .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                        tx.haptic(Haptic::Selection);
                        app.close_reader_more(Some(tx));
                        dispatch_command(app, cmd_id, Some(tx));
                    })
                    .child(text(caption).font(bold_style).color(if accent {
                        palette.accent
                    } else {
                        palette.fg
                    }))
            };

        let mut sheet = col()
            .key("reader-more-sheet")
            .role("dialog")
            .label("More actions")
            .w_full()
            .max_w(460.0)
            .max_h((cx.window_size().1 - safe_top - safe_bottom - 24.0).max(200.0))
            .px(16.0)
            .pt(14.0)
            .pb(safe_bottom.max(14.0))
            .gap(8.0)
            .radius(14.0)
            .fill(palette.paper)
            .border(1.0, palette.line2)
            .scroll(ScrollSpec::default())
            .modal_tx(true, |app: &mut NormieApp, tx: &mut Tx| {
                app.close_reader_more(Some(tx));
            })
            .child(sheet_btn(
                "reader-more-reply-all",
                "Reply All",
                "compose.replyAll",
                false,
            ))
            .child(sheet_btn(
                "reader-more-forward",
                "Forward",
                "compose.forward",
                false,
            ))
            .child(sheet_btn(
                "reader-more-star",
                if is_starred { "Unstar" } else { "Star" },
                "thread.star",
                is_starred,
            ))
            .child(sheet_btn(
                "reader-more-read",
                if is_unread {
                    "Mark Read"
                } else {
                    "Mark Unread"
                },
                "thread.toggleRead",
                false,
            ))
            .child(sheet_btn(
                "reader-more-label",
                "Apply Label",
                "thread.label",
                false,
            ));
        if open.can_remind {
            sheet = sheet.child(sheet_btn(
                "reader-more-remind",
                if open.reminder_due_at.is_some() {
                    "Update Reminder…"
                } else {
                    "Reminder…"
                },
                "thread.remind",
                open.reminder_due_at.is_some(),
            ));
        }
        let sheet = sheet
            .child(sheet_btn(
                "reader-more-mute",
                if is_muted { "Unmute" } else { "Mute" },
                "thread.mute",
                is_muted,
            ))
            .child(sheet_btn(
                "reader-more-delete",
                "Delete",
                "thread.delete",
                true,
            ))
            .child(
                row()
                    .key("reader-more-cancel")
                    .role("button")
                    .label("Cancel")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .min_h(44.0)
                    .px(14.0)
                    .py(10.0)
                    .radius(8.0)
                    .center()
                    .fill(Color::TRANSPARENT)
                    .border(1.0, palette.line)
                    .on_press(|app: &mut NormieApp, tx: &mut Tx| {
                        app.close_reader_more(Some(tx));
                    })
                    .child(text("Cancel").font(bold_style).color(palette.fg2)),
            );

        let backdrop = col()
            .key("reader-more-backdrop")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .px(12.0)
            .pb(8.0)
            .justify_end()
            .items_center()
            .fill(Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.45,
            })
            .child(sheet);
        root = root.child(backdrop);
    }

    root
}
