//! Shared keyboard navigation for modal list overlays (`Command Palette`, Search, `Label`
//! picker, `WhenPicker`).

use rune::{Key, KeyEvent};

/// Direction a list-navigation key moves the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListNavDirection {
    Next,
    Prev,
}

impl ListNavDirection {
    /// Row delta for this direction.
    pub fn delta(self) -> isize {
        match self {
            Self::Next => 1,
            Self::Prev => -1,
        }
    }
}

/// Maps `ev` to a list-navigation direction.
///
/// `↓`/`↑`, `⌘n`/`⌘j`/`⌃n`/`⌃j` (next) and `⌘p`/`⌘k`/`⌃p`/`⌃k` (previous) always work. Bare
/// `j`/`k` only apply when `allow_vim_jk` is set: the list body passes `true` so vim keys work
/// there, while text inputs pass `false` so typing a query is never intercepted.
pub fn list_nav_direction(ev: &KeyEvent, allow_vim_jk: bool) -> Option<ListNavDirection> {
    match &ev.key {
        Key::Down => Some(ListNavDirection::Next),
        Key::Up => Some(ListNavDirection::Prev),
        Key::Command(ch) if *ch == 'n' || *ch == 'j' => Some(ListNavDirection::Next),
        Key::Command(ch) if *ch == 'p' || *ch == 'k' => Some(ListNavDirection::Prev),
        Key::Text(t) if ev.mods.ctrl && (t == "n" || t == "j") => Some(ListNavDirection::Next),
        Key::Text(t) if ev.mods.ctrl && (t == "p" || t == "k") => Some(ListNavDirection::Prev),
        Key::Text(t) if allow_vim_jk && bare(ev) && t == "j" => Some(ListNavDirection::Next),
        Key::Text(t) if allow_vim_jk && bare(ev) && t == "k" => Some(ListNavDirection::Prev),
        _ => None,
    }
}

/// Whether no navigation modifier is held, leaving plain typed text (`j`, `k`).
fn bare(ev: &KeyEvent) -> bool {
    !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt
}

/// Moves `selected` one row in `direction`, clamping at both ends of a list of `len` rows.
///
/// An empty list resets `selected` to `0`, and an out-of-range `selected` is first pulled back
/// into range, so a stale index can never move the highlight past the data.
pub fn step_selection_clamped(selected: &mut usize, len: usize, direction: ListNavDirection) {
    let Some(last) = len.checked_sub(1) else {
        *selected = 0;
        return;
    };
    let current = (*selected).min(last) as isize;
    *selected = (current + direction.delta()).clamp(0, last as isize) as usize;
}

#[cfg(test)]
mod tests {
    use super::{ListNavDirection, list_nav_direction, step_selection_clamped};
    use rune::{Key, KeyEvent, Mods};

    fn key(key: Key) -> KeyEvent {
        KeyEvent::from(key)
    }

    fn ctrl_text(text: &str) -> KeyEvent {
        KeyEvent {
            key: Key::Text(text.to_string()),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        }
    }

    fn alt_text(text: &str) -> KeyEvent {
        KeyEvent {
            key: Key::Text(text.to_string()),
            mods: Mods {
                alt: true,
                ..Mods::default()
            },
        }
    }

    #[test]
    fn arrows_navigate_with_and_without_vim() {
        for allow_vim_jk in [true, false] {
            assert_eq!(
                list_nav_direction(&key(Key::Down), allow_vim_jk),
                Some(ListNavDirection::Next)
            );
            assert_eq!(
                list_nav_direction(&key(Key::Up), allow_vim_jk),
                Some(ListNavDirection::Prev)
            );
        }
    }

    #[test]
    fn command_chords_match_vim_letters_and_emacs_letters() {
        for ch in ['n', 'j'] {
            assert_eq!(
                list_nav_direction(&key(Key::Command(ch)), false),
                Some(ListNavDirection::Next)
            );
        }
        for ch in ['p', 'k'] {
            assert_eq!(
                list_nav_direction(&key(Key::Command(ch)), false),
                Some(ListNavDirection::Prev)
            );
        }
        assert_eq!(list_nav_direction(&key(Key::Command('x')), true), None);
    }

    #[test]
    fn ctrl_chords_match_vim_letters_and_emacs_letters() {
        for text in ["n", "j"] {
            assert_eq!(
                list_nav_direction(&ctrl_text(text), false),
                Some(ListNavDirection::Next)
            );
        }
        for text in ["p", "k"] {
            assert_eq!(
                list_nav_direction(&ctrl_text(text), false),
                Some(ListNavDirection::Prev)
            );
        }
        assert_eq!(list_nav_direction(&ctrl_text("x"), true), None);
    }

    #[test]
    fn bare_vim_keys_only_navigate_inside_the_list() {
        assert_eq!(list_nav_direction(&key(Key::Text("j".into())), false), None);
        assert_eq!(list_nav_direction(&key(Key::Text("k".into())), false), None);
        assert_eq!(
            list_nav_direction(&key(Key::Text("j".into())), true),
            Some(ListNavDirection::Next)
        );
        assert_eq!(
            list_nav_direction(&key(Key::Text("k".into())), true),
            Some(ListNavDirection::Prev)
        );
    }

    #[test]
    fn bare_vim_keys_ignore_other_typed_letters_and_modifiers() {
        assert_eq!(list_nav_direction(&key(Key::Text("x".into())), true), None);
        assert_eq!(list_nav_direction(&alt_text("j"), true), None);
        assert_eq!(list_nav_direction(&alt_text("k"), true), None);
    }

    #[test]
    fn stepping_clamps_at_both_ends_without_wrapping() {
        let mut selected = 0;
        step_selection_clamped(&mut selected, 3, ListNavDirection::Prev);
        assert_eq!(selected, 0);

        step_selection_clamped(&mut selected, 3, ListNavDirection::Next);
        assert_eq!(selected, 1);

        selected = 2;
        step_selection_clamped(&mut selected, 3, ListNavDirection::Next);
        assert_eq!(selected, 2);

        step_selection_clamped(&mut selected, 3, ListNavDirection::Prev);
        assert_eq!(selected, 1);
    }

    #[test]
    fn stepping_handles_empty_and_stale_selection() {
        let mut selected = 7;
        step_selection_clamped(&mut selected, 0, ListNavDirection::Next);
        assert_eq!(selected, 0);

        let mut selected = 7;
        step_selection_clamped(&mut selected, 0, ListNavDirection::Prev);
        assert_eq!(selected, 0);

        let mut selected = 9;
        step_selection_clamped(&mut selected, 3, ListNavDirection::Prev);
        assert_eq!(selected, 1);

        let mut selected = 9;
        step_selection_clamped(&mut selected, 3, ListNavDirection::Next);
        assert_eq!(selected, 2);
    }
}
