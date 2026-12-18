//! Central command dispatch, Rune key-event mapping, `keymap.json` reload, and native macOS menus.

use crate::app::NormieApp;
use crate::ui::settings::SettingsTab;
use normie_core::config::ColorMode;
#[cfg(target_os = "macos")]
use normie_core::keymap::{APP_SECTION, ResolvedAction, menu_sections};
use normie_core::keymap::{Context, is_action_id};
#[cfg(target_os = "macos")]
use rune::{App, ColorScheme, Key, KeyEvent, MenuError, MenuItem, Shortcut, Tx};
#[cfg(not(target_os = "macos"))]
use rune::{ColorScheme, Key, KeyEvent, Tx};

/// Inspectable representation of a native menu entry built from the command registry.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSpecItem {
    pub id: String,
    pub title: String,
    pub section: String,
    pub key_equivalent: Option<String>,
    pub action_ids: Vec<String>,
}

/// Converts a Rune [`KeyEvent`] into a Normie key token (e.g. `"j"`, `"Shift-G"`, `"Cmd-K"`, `"?"`).
pub fn token_of_key_event(ev: &KeyEvent) -> Option<String> {
    let mut cmd = ev.mods.cmd;
    let alt = ev.mods.alt;
    let shift = ev.mods.shift;

    let raw_key: String = match &ev.key {
        Key::Modifier { .. } => return None,
        Key::Command(ch) => {
            cmd = true;
            if *ch == ' ' {
                "Space".to_string()
            } else {
                ch.to_string()
            }
        }
        Key::Text(t) => {
            if t == " " {
                "Space".to_string()
            } else if t.is_empty() {
                return None;
            } else {
                t.clone()
            }
        }
        Key::Enter => "Enter".to_string(),
        Key::Escape => "Escape".to_string(),
        Key::Tab => "Tab".to_string(),
        Key::Backspace => "Backspace".to_string(),
        Key::Delete => "Delete".to_string(),
        Key::Down => "ArrowDown".to_string(),
        Key::Up => "ArrowUp".to_string(),
        Key::Left => "ArrowLeft".to_string(),
        Key::Right => "ArrowRight".to_string(),
        Key::Home => "Home".to_string(),
        Key::End => "End".to_string(),
        Key::PageUp => "PageUp".to_string(),
        Key::PageDown => "PageDown".to_string(),
        Key::Function(n) => format!("F{n}"),
        _ => return None,
    };

    let char_count = raw_key.chars().count();
    let is_letter = char_count == 1
        && raw_key
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic());

    let mut parts: Vec<&'static str> = Vec::new();
    if cmd {
        parts.push("Cmd");
    }
    if alt {
        parts.push("Alt");
    }
    if shift && (is_letter || char_count > 1) {
        parts.push("Shift");
    }

    let key = if is_letter {
        if parts.is_empty() {
            raw_key.to_ascii_lowercase()
        } else {
            raw_key.to_ascii_uppercase()
        }
    } else {
        raw_key
    };

    if parts.is_empty() {
        Some(key)
    } else {
        Some(format!("{}-{key}", parts.join("-")))
    }
}

/// Converts a Normie key binding string (such as `"Cmd-K"` or `"Cmd-Shift-N"`) into a Rune [`Shortcut`].
/// Returns `None` for multi-key sequences or plain non-Cmd keys.
#[cfg(target_os = "macos")]
pub fn shortcut_of_key(key: &str) -> Option<Shortcut> {
    if key.contains(' ') || !key.starts_with("Cmd-") {
        return None;
    }
    let (mods_str, raw_key) = if key.ends_with('-') && key.len() > 1 {
        (&key[..key.len() - 2], "-")
    } else {
        let idx = key.rfind('-')?;
        (&key[..idx], &key[idx + 1..])
    };

    let mut parts: Vec<&str> = mods_str
        .split('-')
        .filter(|p| !p.is_empty())
        .map(|p| match p {
            "Cmd" => "mod",
            "Alt" => "alt",
            "Shift" => "shift",
            other => other,
        })
        .collect();

    let key_part = match raw_key {
        "," => "comma",
        "." => "period",
        "/" => "slash",
        ";" => "semicolon",
        "-" => "minus",
        "=" => "equal",
        "[" => "bracketleft",
        "]" => "bracketright",
        "\\" => "backslash",
        "'" => "quote",
        "`" => "backquote",
        other => other,
    };
    parts.push(key_part);
    parts.join("+").parse::<Shortcut>().ok()
}

/// Projects `actions` into an inspectable list of [`MenuSpecItem`]s.
#[cfg(target_os = "macos")]
pub fn build_menu_spec(actions: &[ResolvedAction]) -> Vec<MenuSpecItem> {
    let mut out = Vec::new();
    for section in menu_sections(actions) {
        for entry in section.entries {
            let Some(primary_id) = entry.ids.first().cloned() else {
                continue;
            };
            out.push(MenuSpecItem {
                id: primary_id,
                title: entry.label,
                section: section.label.clone(),
                key_equivalent: entry.key,
                action_ids: entry.ids,
            });
        }
    }
    out
}

/// Builds Rune [`MenuItem<NormieApp>`]s for the active command registry bindings.
#[cfg(target_os = "macos")]
pub fn build_menu_items(actions: &[ResolvedAction]) -> Vec<MenuItem<NormieApp>> {
    build_menu_spec(actions)
        .into_iter()
        .map(|spec| {
            let ids = spec.action_ids.clone();
            let mut item = MenuItem::with_action(spec.title, move |app: &mut NormieApp, tx| {
                dispatch_first_matching(app, &ids, Some(tx));
            })
            .id(spec.id);

            if spec.section != APP_SECTION {
                item = item.menu(spec.section);
            }
            if let Some(key) = spec.key_equivalent.as_deref()
                && let Some(shortcut) = shortcut_of_key(key)
            {
                item = item.key_equivalent(shortcut).keys_first();
            }
            item
        })
        .collect()
}

/// Installs standard macOS menus and Normie's registry-driven menus on `app`.
#[cfg(target_os = "macos")]
pub fn configure_app_menus(mut app: App<NormieApp>, actions: &[ResolvedAction]) -> App<NormieApp> {
    app = app.standard_menus();
    for item in build_menu_items(actions) {
        app = app.menu_item(item);
    }
    app
}

/// Refreshes the native macOS menu bar via [`rune::AppHandle::set_menu`] if a handle is attached.
#[cfg(target_os = "macos")]
pub fn sync_native_menu(app: &NormieApp) {
    let Some(handle) = &app.app_handle else {
        return;
    };
    match handle.set_menu(build_menu_items(&app.actions)) {
        Ok(()) | Err(MenuError::NotRunning) => {}
        Err(err) => eprintln!("normie: failed to update native menu: {err}"),
    }
}

/// Dispatches the first action in `ids` valid in the current [`Context`], falling back to `ids[0]`.
pub fn dispatch_first_matching(app: &mut NormieApp, ids: &[String], tx: Option<&mut Tx>) -> bool {
    let ctx = app.active_context();
    let target = ids
        .iter()
        .find(|id| {
            app.actions
                .iter()
                .find(|a| &a.id == *id)
                .is_some_and(|a| a.contexts.contains(&ctx))
        })
        .or_else(|| ids.first());
    let Some(id) = target else {
        return false;
    };
    let id = id.clone();
    dispatch_command(app, &id, tx)
}

/// Central command dispatch path used uniformly by keyboard shortcuts, Command Palette, and macOS menus.
pub fn dispatch_command(app: &mut NormieApp, id: &str, mut tx: Option<&mut Tx>) -> bool {
    if let Some(raw_id) = id.strip_prefix("draft:")
        && let Ok(draft_id) = raw_id.parse::<i64>()
    {
        let opened = app.open_draft(draft_id, tx);
        if opened {
            app.last_command = Some(id.to_string());
        }
        return opened;
    }
    if !is_action_id(id) {
        return false;
    }

    let handled = match id {
        "list.down" => {
            app.move_selection(1, tx);
            true
        }
        "list.up" => {
            app.move_selection(-1, tx);
            true
        }
        "list.top" => {
            app.select_index(0, tx);
            true
        }
        "list.bottom" => {
            if !app.rows.is_empty() {
                app.select_index(app.rows.len() - 1, tx);
            }
            true
        }
        "list.open" => app.open_selected_thread(tx),
        "reader.next" => {
            app.move_selection(1, tx);
            true
        }
        "reader.prev" => {
            app.move_selection(-1, tx);
            true
        }
        "reader.pageDown" => {
            app.reader_host.scroll_page(1);
            true
        }
        "reader.pageUp" => {
            app.reader_host.scroll_page(-1);
            true
        }
        "reader.images" => app.load_reader_images(false),
        "reader.imagesAlways" => app.load_reader_images(true),
        "reader.close" => {
            app.close_reader(tx);
            true
        }
        "compose.new" => {
            app.open_compose_new(tx);
            true
        }
        "compose.reply" => {
            app.open_compose_reply(false, tx);
            true
        }
        "compose.replyAll" => {
            app.open_compose_reply(true, tx);
            true
        }
        "compose.forward" => {
            app.open_compose_forward(tx);
            true
        }
        "send.undo" => app.undo_outbox_send(None, tx),
        "thread.done" => app.mark_selected_done(tx),
        "thread.star" => app.toggle_selected_star(tx),
        "thread.delete" => app.delete_selected(tx),
        "thread.toggleRead" => app.toggle_selected_read(tx),
        "thread.label" => app.open_label_picker(tx),
        "thread.mute" => app.toggle_selected_mute(tx),
        "thread.unmute" => app.unmute_selected(tx),
        "thread.snooze" => app.open_snooze_picker(tx),
        "thread.unsnooze" => app.unsnooze_selected(tx),
        "thread.remind" => app.open_thread_reminder_picker(tx),
        "undo" => app.undo_last(tx),
        "palette.open" => {
            app.toggle_palette(tx);
            true
        }
        "search.open" => {
            app.open_search(tx);
            true
        }
        "search.close" => {
            app.close_search(tx);
            true
        }
        "help.keys" => {
            app.toggle_key_help(tx);
            true
        }
        "settings.open" => {
            app.close_overlays(tx);
            app.open_settings(SettingsTab::Appearance);
            true
        }
        "go.inbox" => {
            app.close_overlays(tx.as_deref_mut());
            app.close_reader(tx.as_deref_mut());
            app.open_split("inbox", tx.as_deref_mut());
            app.select_index(0, tx);
            true
        }
        "mail.check" => {
            app.check_for_new_mail();
            if let Some(tx) = tx {
                tx.request_poll();
            }
            true
        }
        "vip.add" => app.set_selected_sender_vip(true),
        "vip.remove" => app.set_selected_sender_vip(false),
        #[cfg(target_os = "macos")]
        "app.loginItem" => app.toggle_launch_at_login_announced(),
        #[cfg(not(target_os = "macos"))]
        "app.loginItem" => false,
        "split.next" => app.step_split(1, tx),
        "split.prev" => app.step_split(-1, tx),
        "filter.all" => app.set_account_filter(None, tx),
        "filter.1" => app.filter_account_number(1, tx),
        "filter.2" => app.filter_account_number(2, tx),
        "filter.3" => app.filter_account_number(3, tx),
        "filter.4" => app.filter_account_number(4, tx),
        "filter.5" => app.filter_account_number(5, tx),
        "filter.6" => app.filter_account_number(6, tx),
        "filter.7" => app.filter_account_number(7, tx),
        "filter.8" => app.filter_account_number(8, tx),
        "filter.9" => app.filter_account_number(9, tx),
        "theme.mode.system" => {
            app.set_color_mode(ColorMode::System);
            true
        }
        "theme.mode.light" => {
            app.set_color_mode(ColorMode::Light);
            true
        }
        "theme.mode.dark" => {
            app.set_color_mode(ColorMode::Dark);
            true
        }
        #[cfg(target_os = "macos")]
        "update.check" => {
            app.close_overlays(tx.as_deref_mut());
            app.check_for_updates(tx);
            true
        }
        #[cfg(not(target_os = "macos"))]
        "update.check" => false,
        #[cfg(target_os = "macos")]
        "update.install" => {
            app.close_overlays(tx.as_deref_mut());
            app.install_or_download_update(tx)
        }
        #[cfg(not(target_os = "macos"))]
        "update.install" => false,
        // A registered action with no arm here: report it unhandled rather than swallow it.
        _ => false,
    };

    if handled {
        app.last_command = Some(id.to_string());
    }
    handled
}

/// Converts [`ColorMode`] to [`rune::ColorScheme`].
pub fn color_scheme_of(mode: ColorMode) -> ColorScheme {
    match mode {
        ColorMode::System => ColorScheme::System,
        ColorMode::Light => ColorScheme::Light,
        ColorMode::Dark => ColorScheme::Dark,
    }
}

/// Returns the active [`Context`] for `NormieApp` (`Composer`, `Reader`, or `List`).
pub fn active_context(app: &NormieApp) -> Context {
    if app.composer.is_some() {
        Context::Composer
    } else if app.reader.is_some() {
        Context::Reader
    } else {
        Context::List
    }
}
