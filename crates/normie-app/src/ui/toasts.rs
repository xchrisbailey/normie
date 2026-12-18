//! Floating toast notifications for rollback alerts and short status notes.

use crate::app::NormieApp;
use crate::ui::inbox::is_compact_viewport;
use crate::ui::theme::ThemePalette;
use rune::{Cursor, Cx, El, Family, TextStyle, Tx, col, el, row, text};
use std::time::Instant;

/// Kind of floating toast displayed at the bottom of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Note,
    Error,
}

/// A visible toast notification in [`NormieApp::toasts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastMessage {
    pub id: u64,
    pub kind: ToastKind,
    pub text: String,
    pub can_undo: bool,
    pub expires_at: Option<Instant>,
}

/// Renders up to 3 active toasts centered at the foot of the window.
pub fn view(state: &NormieApp, cx: &Cx<NormieApp>, palette: &ThemePalette) -> Option<El> {
    if state.toasts.is_empty() {
        return None;
    }

    let is_compact = is_compact_viewport(cx);
    let [_, safe_right, safe_bottom, safe_left] = cx.safe_area();
    let bottom_pad = safe_bottom.max(cx.keyboard_inset());
    let has_outbox_toast = !state.outbox_items.is_empty() && state.composer.is_none();
    let bottom_offset = if is_compact {
        bottom_pad + 12.0 + if has_outbox_toast { 84.0 } else { 0.0 }
    } else {
        20.0
    };
    let base_size = f32::from(state.appearance.size);
    let body_style = TextStyle::new((base_size - 1.0).max(12.0), 500.0).family(Family::Sans);
    let bold_style = TextStyle::new((base_size - 1.0).max(12.0), 600.0).family(Family::Sans);
    let close_style = TextStyle::new(base_size, 600.0).family(Family::Sans);

    let start = state.toasts.len().saturating_sub(3);
    let mut stack = col().w_full().gap(8.0).max_w(520.0);

    for toast in &state.toasts[start..] {
        let toast_id = toast.id;
        let is_error = toast.kind == ToastKind::Error;
        let border_color = if is_error {
            palette.accent
        } else {
            palette.line2
        };
        let role_str = if is_error { "alert" } else { "status" };

        let mut card = row()
            .key(format!("toast-{toast_id}"))
            .role(role_str)
            .label(toast.text.clone())
            .px(14.0)
            .py(if is_compact { 6.0 } else { 10.0 })
            .gap(10.0)
            .radius(8.0)
            .center_y()
            .justify_between()
            .fill(palette.paper)
            .border(1.0, border_color)
            .child(
                text(&toast.text)
                    .font(body_style)
                    .color(if is_error { palette.accent } else { palette.fg })
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            );

        if toast.can_undo {
            let mut undo_btn = el()
                .key(format!("toast-undo-{toast_id}"))
                .role("button")
                .label("Undo")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .center()
                .fill(palette.sel)
                .border(1.0, palette.accent)
                .on_press(move |app: &mut NormieApp, tx: &mut Tx| {
                    app.undo_toast(toast_id, Some(tx));
                })
                .child(text("Undo").font(bold_style).color(palette.accent));
            if is_compact {
                undo_btn = undo_btn.min_w(56.0).min_h(44.0).px(12.0).radius(8.0);
            } else {
                undo_btn = undo_btn.px(10.0).py(4.0).radius(5.0);
            }
            card = card.child(undo_btn);
        }

        card = card.child({
            let mut close_btn = el()
                .key(format!("toast-close-{toast_id}"))
                .role("button")
                .label("Dismiss")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .center()
                .fill(palette.well)
                .on_press(move |app: &mut NormieApp| {
                    app.dismiss_toast(toast_id);
                })
                .child(text("×").font(close_style).color(palette.fg2));
            if is_compact {
                close_btn = close_btn.size(44.0, 44.0).radius(8.0);
            } else {
                close_btn = close_btn.px(6.0).py(2.0).radius(4.0);
            }
            close_btn
        });

        stack = stack.child(card);
    }

    let region = el()
        .key("toasts-region")
        .child(row().w_full().justify_center().child(stack));
    Some(if is_compact {
        region.pin(
            Some(12.0 + safe_left),
            None,
            Some(78.0 + safe_right),
            Some(bottom_offset),
        )
    } else {
        region
            .pin(Some(0.0), None, Some(0.0), Some(bottom_offset))
            .px(16.0)
    })
}
