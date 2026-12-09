//! Quiet sync-status badge rendered in the `Unified Inbox` header bar.

use crate::app::NormieApp;
use crate::ui::theme::ThemePalette;
use normie_sync::sync_engine::AccountSyncStatus;
use rune::{Color, El, TextStyle, el, row, text};

/// Renders a quiet, unobtrusive status pill reflecting [`NormieApp::sync_status`] and pending replay queue.
pub fn view(state: &NormieApp, palette: &ThemePalette, label_style: TextStyle) -> El {
    let status = state.sync_status();
    let pending = state.pending_status();
    let (label, text_color, dot_color, bg_color, border_color, a11y_label) = match &status {
        AccountSyncStatus::Syncing => (
            "Syncing…".to_string(),
            palette.fg2,
            palette.accent,
            palette.paper,
            palette.line,
            "Sync status: Syncing".to_string(),
        ),
        AccountSyncStatus::Error(msg) => (
            "Sync error".to_string(),
            palette.accent,
            palette.accent,
            palette.paper,
            palette.line2,
            format!("Sync status: Error ({msg})"),
        ),
        AccountSyncStatus::Idle if pending.waiting > 0 => {
            let noun = if pending.count == 1 {
                "change"
            } else {
                "changes"
            };
            (
                format!("↻ {}", pending.count),
                palette.fg2,
                palette.accent,
                palette.paper,
                palette.line2,
                format!("{} {noun} waiting for the server; retrying", pending.count),
            )
        }
        AccountSyncStatus::Idle if pending.count > 0 => {
            let noun = if pending.count == 1 {
                "change"
            } else {
                "changes"
            };
            (
                format!("↻ {}", pending.count),
                palette.fg3,
                Color::TRANSPARENT,
                palette.paper,
                palette.line,
                format!("{} pending {noun} queued for server", pending.count),
            )
        }
        AccountSyncStatus::Idle => (
            "Synced".to_string(),
            palette.fg3,
            Color::TRANSPARENT,
            Color::TRANSPARENT,
            Color::TRANSPARENT,
            "Sync status: Synced".to_string(),
        ),
    };

    let mut badge = row()
        .key("sync-badge")
        .role("status")
        .label(a11y_label)
        .px(8.0)
        .py(3.0)
        .radius(6.0)
        .gap(6.0)
        .center_y()
        .fill(bg_color);

    if border_color != Color::TRANSPARENT {
        badge = badge.border(1.0, border_color);
    }
    if dot_color != Color::TRANSPARENT {
        badge = badge.child(el().size(6.0, 6.0).radius(3.0).fill(dot_color));
    }

    badge.child(text(label).font(label_style).color(text_color))
}
