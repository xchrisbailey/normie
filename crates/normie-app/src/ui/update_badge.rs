//! Quiet self-update badge, status note, and restart/download controls.

use crate::app::NormieApp;
use crate::ui::theme::ThemePalette;
use crate::updater::UpdateState;
use rune::{Cursor, El, Family, TextStyle, el, row, text};

/// Renders the quiet `UpdateState` badge or status note for the inbox header.
///
/// Returns `None` when [`UpdateState::Idle`] and no explicit `update_note` is present so normal
/// startup stays visually quiet.
pub fn view(state: &NormieApp, palette: &ThemePalette) -> Option<El> {
    let base_size = f32::from(state.appearance.size);
    let badge_style = TextStyle::new((base_size - 1.0).max(11.0), 500.0).family(Family::Sans);
    let note_style = TextStyle::new((base_size - 1.0).max(11.0), 400.0).family(Family::Sans);

    match &state.update_state {
        UpdateState::Idle => state.update_note.as_ref().map(|note| {
            el().key("update-note")
                .px(8.0)
                .py(4.0)
                .radius(6.0)
                .fill(palette.well)
                .border(1.0, palette.line)
                .child(text(note).font(note_style).color(palette.fg2))
        }),
        UpdateState::Checking => Some(
            el().key("update-badge-checking")
                .px(8.0)
                .py(4.0)
                .radius(6.0)
                .child(
                    text("Checking for updates…")
                        .font(note_style)
                        .color(palette.fg3),
                ),
        ),
        UpdateState::Available { version, .. } => Some(
            el().key("update-badge-available")
                .px(8.0)
                .py(4.0)
                .radius(6.0)
                .fill(palette.well)
                .border(1.0, palette.line)
                .child(
                    text(format!("Update {version}"))
                        .font(badge_style)
                        .color(palette.accent),
                ),
        ),
        UpdateState::Downloading {
            version,
            downloaded_bytes,
            total_bytes,
        } => {
            let label = match total_bytes {
                Some(total) if *total > 0 => {
                    let pct =
                        ((*downloaded_bytes as f64 / *total as f64) * 100.0).clamp(0.0, 100.0);
                    format!("Downloading {version} ({pct:.0}%)")
                }
                _ => format!("Downloading {version}…"),
            };
            Some(
                el().key("update-badge-downloading")
                    .px(8.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(palette.well)
                    .border(1.0, palette.line)
                    .child(text(label).font(note_style).color(palette.accent)),
            )
        }
        UpdateState::ReadyToRestart { version, .. } => Some(
            el().key("update-badge-ready")
                .role("button")
                .label(format!("Restart to update to Normie {version}"))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(10.0)
                .py(5.0)
                .radius(6.0)
                .fill(palette.sel)
                .border(1.0, palette.accent)
                .on_press_tx(|app: &mut NormieApp, tx| {
                    app.install_or_download_update(Some(tx));
                })
                .child(
                    text("Restart to Update")
                        .font(badge_style)
                        .color(palette.accent),
                ),
        ),
        UpdateState::ManualDownload { version, .. } => Some(
            el().key("update-badge-manual")
                .role("button")
                .label(format!("Download Normie {version} update"))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(10.0)
                .py(5.0)
                .radius(6.0)
                .fill(palette.sel)
                .border(1.0, palette.accent)
                .on_press_tx(|app: &mut NormieApp, tx| {
                    app.install_or_download_update(Some(tx));
                })
                .child(
                    text("Download update")
                        .font(badge_style)
                        .color(palette.accent),
                ),
        ),
        UpdateState::Error { message } => Some(
            row()
                .key("update-badge-error")
                .px(8.0)
                .py(4.0)
                .radius(6.0)
                .fill(palette.well)
                .border(1.0, palette.ansi[1])
                .child(
                    text(format!("Couldn’t update Normie: {message}"))
                        .font(note_style)
                        .color(palette.ansi[1]),
                ),
        ),
    }
}
