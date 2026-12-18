//! Quiet sync-status badge rendered in the `Unified Inbox` header bar.

use crate::app::{MailCheck, MailCheckOutcome, NormieApp};
use crate::ui::theme::ThemePalette;
use normie_sync::sync_engine::AccountSyncStatus;
use rune::{Color, El, TextStyle, el, row, text};

/// Renders a quiet, unobtrusive status pill reflecting [`NormieApp::sync_status`] and pending replay queue.
pub fn view(state: &NormieApp, palette: &ThemePalette, label_style: TextStyle) -> El {
    let status = state.sync_status();
    let pending = state.pending_status();
    let (label, text_color, dot_color, bg_color, border_color, a11y_label) = match &status {
        // A requested "Check for New Mail" speaks over the ambient status until it expires.
        _ if state.mail_check != MailCheck::Idle => {
            let (label, a11y_label, alert) = match &state.mail_check {
                MailCheck::Done {
                    outcome: MailCheckOutcome::NewMail(1),
                    ..
                } => ("1 new message".to_string(), None, true),
                MailCheck::Done {
                    outcome: MailCheckOutcome::NewMail(n),
                    ..
                } => (format!("{n} new messages"), None, true),
                MailCheck::Done {
                    outcome: MailCheckOutcome::UpToDate,
                    ..
                } => ("Up to date".to_string(), Some("No new mail"), false),
                MailCheck::Done {
                    outcome: MailCheckOutcome::Failed,
                    ..
                } => (
                    "Couldn't check".to_string(),
                    Some("Couldn't check for new mail"),
                    true,
                ),
                MailCheck::Done {
                    outcome: MailCheckOutcome::NoAccounts,
                    ..
                } => (
                    "No accounts to check".to_string(),
                    Some("No signed-in accounts to check for new mail"),
                    false,
                ),
                MailCheck::Checking { .. } | MailCheck::Idle => {
                    ("Checking…".to_string(), Some("Checking for new mail"), true)
                }
            };
            let a11y_label = a11y_label.map_or_else(|| label.clone(), str::to_string);
            (
                label,
                palette.fg2,
                if alert {
                    palette.accent
                } else {
                    Color::TRANSPARENT
                },
                palette.paper,
                palette.line,
                a11y_label,
            )
        }
        _ if state.network_offline => (
            "Offline".to_string(),
            palette.ansi[1],
            palette.ansi[1],
            palette.paper,
            palette.line2,
            "Sync status: Offline".to_string(),
        ),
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
