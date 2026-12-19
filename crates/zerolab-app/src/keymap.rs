// SPDX-License-Identifier: MIT
//! From the keys of the CardputerZero to the actions of the dashboard, and where a direction key moves the selection.
//!
//! Arrows (and the letters F Z X C, which are the arrows with Fn) move the selection across the tiles and rows,
//! crossing page edges; Enter opens the detail, K tests the connection, Esc closes the help, leaves the detail or
//! report and quits from the dashboard, Tab goes to the next page (circular) and , (when the keyboard can type it)
//! goes to the previous page, 1-9 select page N directly, L switches grid/list, R polls again now, S opens the
//! Services wizard, T switches the theme, F2 cycles the language (fr -> en -> ja -> zh) and H or ? open the help. P opens the Home Assistant entity picker (or, when the selected widget provides a P action, runs that action),
//! O and A are widget action keys (A is read through [`widget_key`] so the Services list keeps A for "+ Add"), and
//! Shift+E (capital E) is the widget's E action while plain E toggles the external screen. The Services form takes raw
//! keys through [`text_char`] instead, so typed letters (F Z X C included) are never remapped to arrows.

use zerolab_ui::tiles::Page;
use zerolab_ui::Mode;
use zerostack_platform::input::Key;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Escape,
    /// L: grid <-> list.
    ToggleMode,
    /// Tab: next page, circular.
    NextPage,
    /// `,` (or Shift+Tab when the input reports it): previous page, circular.
    PrevPage,
    /// Keys 1-9: page index 0-8 (ignored when that page does not exist).
    Select(usize),
    /// R: wake the pollers now.
    Refresh,
    /// C: test the connection of the selected widget.
    Test,
    /// E: switch to the external screen (and back).
    ToggleExternal,
    /// T: dark <-> light.
    ToggleTheme,
    /// F2: cycle the language fr -> en -> ja -> zh.
    ToggleLang,
    /// H or ?: open/close the help page.
    ToggleHelp,
    /// S: open the Services wizard (list of saved services, add/edit form).
    Services,
    /// P: open the Home Assistant entity picker of the selected widget (or its P action when it has one).
    Picker,
    /// O, A or Shift+E: a widget action on its own key when the selected widget provides one.
    WidgetKey(char),
}

/// The action of a physical key, if it does anything.
pub fn map_key(key: Key) -> Option<Action> {
    match key {
        Key::Up => Some(Action::Up),
        Key::Down => Some(Action::Down),
        Key::Left => Some(Action::Left),
        Key::Right => Some(Action::Right),
        Key::Enter => Some(Action::Enter),
        Key::Esc => Some(Action::Escape),
        Key::Tab => Some(Action::NextPage),
        Key::Help => Some(Action::ToggleHelp),
        Key::F2 => Some(Action::ToggleLang),
        Key::Char(c) => match c {
            // The Cardputer arrows are Fn + F (up), Z (left), X (down), C (right): take the plain letters as arrows too.
            'f' | 'F' => Some(Action::Up),
            'z' | 'Z' => Some(Action::Left),
            'x' | 'X' => Some(Action::Down),
            'c' | 'C' => Some(Action::Right),
            'e' => Some(Action::ToggleExternal),
            // Shift+E is the widget's E action (enable blocking/protection): plain E stays the external screen key.
            'E' => Some(Action::WidgetKey('E')),
            'l' | 'L' => Some(Action::ToggleMode),
            'r' | 'R' => Some(Action::Refresh),
            'k' | 'K' => Some(Action::Test),
            's' | 'S' => Some(Action::Services),
            'p' | 'P' => Some(Action::Picker),
            'o' | 'O' => Some(Action::WidgetKey('O')),
            't' | 'T' => Some(Action::ToggleTheme),
            'h' | 'H' | '?' => Some(Action::ToggleHelp),
            ',' => Some(Action::PrevPage),
            '1'..='9' => Some(Action::Select((c as usize) - ('1' as usize))),
            _ => None,
        },
        _ => None,
    }
}

/// A widget action key that is not in [`map_key`]: the Services list keeps A for "+ Add", so the dashboard/detail
/// reads A (and a) here and turns it into [`Action::WidgetKey`] when the selected widget offers an A action.
pub fn widget_key(key: Key) -> Option<char> {
    match key {
        Key::Char('a' | 'A') => Some('A'),
        _ => None,
    }
}

/// The character a text field receives from a raw key. Unlike [`map_key`], the letters F Z X C (and S, H, T, ...)
/// come back unchanged: in a text field every printable character is simply text, never an arrow or a shortcut.
pub fn text_char(key: Key) -> Option<char> {
    match key {
        Key::Char(c) if !c.is_control() => Some(c),
        _ => None,
    }
}

/// Where the selection goes for a direction key, clamped to `count` entries. `None` when the key does not move it
/// (or it is already at the edge).
pub fn move_selection(mode: Mode, selected: usize, count: usize, action: Action) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let last = count - 1;
    let current = selected.min(last);
    let next = match (mode, action) {
        (Mode::Grid, Action::Left) => current.saturating_sub(1),
        (Mode::Grid, Action::Right) => (current + 1).min(last),
        (Mode::Grid, Action::Up) => current.saturating_sub(3),
        (Mode::Grid, Action::Down) => (current + 3).min(last),
        (Mode::List, Action::Up | Action::Left) => current.saturating_sub(1),
        (Mode::List, Action::Down | Action::Right) => (current + 1).min(last),
        _ => return None,
    };
    (next != selected || selected > last).then_some(next)
}

/// Page-aware direction movement: navigates the visible slots of each page (in display order) and crosses to the
/// neighbouring page at an edge. Falls back to [`move_selection`] when the pages do not cover `count`.
pub fn move_selection_paged(mode: Mode, selected: usize, count: usize, pages: &[Page], action: Action) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let last = count - 1;
    let current = selected.min(last);
    let Some((page_index, slot)) =
        pages.iter().enumerate().find_map(|(pi, page)| page.indices.iter().position(|&i| i == current).map(|slot| (pi, slot)))
    else {
        return move_selection(mode, selected, count, action);
    };
    let page = &pages[page_index];
    let len = page.indices.len();
    let flat = |slot: usize| page.indices.get(slot).copied();
    let next = match (mode, action) {
        (Mode::List, Action::Up | Action::Left) => {
            if slot > 0 {
                flat(slot - 1)
            } else {
                page_index.checked_sub(1).and_then(|p| pages[p].indices.last().copied())
            }
        }
        (Mode::List, Action::Down | Action::Right) => {
            flat(slot + 1).or_else(|| pages.get(page_index + 1).and_then(|p| p.indices.first().copied()))
        }
        (Mode::Grid, Action::Left) => {
            if slot > 0 {
                flat(slot - 1)
            } else {
                page_index.checked_sub(1).and_then(|p| pages[p].indices.last().copied())
            }
        }
        (Mode::Grid, Action::Right) => flat(slot + 1).or_else(|| pages.get(page_index + 1).and_then(|p| p.indices.first().copied())),
        (Mode::Grid, Action::Up) => {
            const COLS: usize = 3;
            if slot >= COLS {
                flat(slot - COLS)
            } else if let Some(prev) = page_index.checked_sub(1).and_then(|p| pages.get(p)) {
                let prev_len = prev.indices.len();
                let last_row = (prev_len.saturating_sub(1) / COLS) * COLS;
                let col = slot % COLS;
                let target = if last_row + col < prev_len { last_row + col } else { prev_len.saturating_sub(1) };
                prev.indices.get(target).copied()
            } else {
                None
            }
        }
        (Mode::Grid, Action::Down) => {
            const COLS: usize = 3;
            if slot + COLS < len {
                flat(slot + COLS)
            } else if let Some(next) = pages.get(page_index + 1) {
                let col = slot % COLS;
                let target = col.min(next.indices.len().saturating_sub(1));
                next.indices.get(target).copied()
            } else {
                None
            }
        }
        _ => return None,
    };
    let next = next?;
    (next != selected || selected > last).then_some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_enter_escape_tab_and_letters() {
        assert_eq!(map_key(Key::Up), Some(Action::Up));
        assert_eq!(map_key(Key::Down), Some(Action::Down));
        assert_eq!(map_key(Key::Left), Some(Action::Left));
        assert_eq!(map_key(Key::Right), Some(Action::Right));
        assert_eq!(map_key(Key::Enter), Some(Action::Enter));
        assert_eq!(map_key(Key::Esc), Some(Action::Escape));
        assert_eq!(map_key(Key::Tab), Some(Action::NextPage));
        assert_eq!(map_key(Key::Char(',')), Some(Action::PrevPage));
        for c in ['l', 'L'] {
            assert_eq!(map_key(Key::Char(c)), Some(Action::ToggleMode));
        }
        for c in ['r', 'R'] {
            assert_eq!(map_key(Key::Char(c)), Some(Action::Refresh));
        }
        for c in ['k', 'K'] {
            assert_eq!(map_key(Key::Char(c)), Some(Action::Test));
        }
        for c in ['t', 'T'] {
            assert_eq!(map_key(Key::Char(c)), Some(Action::ToggleTheme));
        }
        for c in ['h', 'H', '?'] {
            assert_eq!(map_key(Key::Char(c)), Some(Action::ToggleHelp));
        }
        assert_eq!(map_key(Key::Help), Some(Action::ToggleHelp));
        assert_eq!(map_key(Key::F2), Some(Action::ToggleLang));
        for c in ['0', ' ', 'q', ';'] {
            assert_eq!(map_key(Key::Char(c)), None, "{c:?}");
        }
        assert_eq!(map_key(Key::Backspace), None);
        assert_eq!(map_key(Key::Delete), None);
    }

    #[test]
    fn plain_arrow_keys_without_fn_act_like_the_arrows() {
        // The arrows are Fn + F Z X C on the Cardputer (up, left, down, right); the plain letters do the same.
        let pairs =
            [('f', Key::Up, Action::Up), ('x', Key::Down, Action::Down), ('z', Key::Left, Action::Left), ('c', Key::Right, Action::Right)];
        for (c, arrow, action) in pairs {
            assert_eq!(map_key(Key::Char(c)), Some(action), "{c:?}");
            assert_eq!(map_key(Key::Char(c)), map_key(arrow), "{c:?} vs {arrow:?}");
        }
        // and they move the selection exactly like the arrow keys, in the grid and in the list
        for mode in [Mode::Grid, Mode::List] {
            for selected in [0usize, 1, 2, 3, 4, 7, 99] {
                for (c, _, action) in pairs {
                    let plain = move_selection(mode, selected, 8, map_key(Key::Char(c)).unwrap());
                    assert_eq!(plain, move_selection(mode, selected, 8, action), "{mode:?} {selected} {c:?}");
                }
            }
        }
    }

    #[test]
    fn s_opens_the_services_wizard() {
        for c in ['s', 'S'] {
            assert_eq!(map_key(Key::Char(c)), Some(Action::Services));
        }
    }

    #[test]
    fn p_opens_the_entity_picker() {
        for c in ['p', 'P'] {
            assert_eq!(map_key(Key::Char(c)), Some(Action::Picker));
        }
    }

    #[test]
    fn text_char_keeps_arrow_letters_as_text() {
        for c in ['f', 'F', 'z', 'Z', 'x', 'X', 'c', 'C', 'a', 'A', 's', 'S', 'h', 'H', 't', 'T', '1', ' ', '?', ';', '@', '!'] {
            assert_eq!(text_char(Key::Char(c)), Some(c), "{c:?}");
        }
        // the arrow letters would be arrows on the dashboard, but stay letters in a text field
        for c in ['f', 'z', 'x', 'c'] {
            assert!(matches!(map_key(Key::Char(c)), Some(Action::Up | Action::Down | Action::Left | Action::Right)), "{c:?}");
            assert_eq!(text_char(Key::Char(c)), Some(c), "{c:?}");
        }
        for key in [Key::Up, Key::Down, Key::Left, Key::Right, Key::Enter, Key::Esc, Key::Tab, Key::Backspace, Key::Delete] {
            assert_eq!(text_char(key), None, "{key:?}");
        }
        // accented and non-Latin letters are text too
        assert_eq!(text_char(Key::Char('é')), Some('é'));
        assert_eq!(text_char(Key::Char('漢')), Some('漢'));
        // control characters are not text
        assert_eq!(text_char(Key::Char('\n')), None);
        assert_eq!(text_char(Key::Char('\u{7f}')), None);
    }

    #[test]
    fn e_toggles_the_external_screen_and_shift_e_is_a_widget_action() {
        assert_eq!(map_key(Key::Char('e')), Some(Action::ToggleExternal));
        assert_eq!(map_key(Key::Char('E')), Some(Action::WidgetKey('E')));
    }

    #[test]
    fn widget_action_keys_keep_e_for_the_external_screen() {
        for c in ['o', 'O'] {
            assert_eq!(map_key(Key::Char(c)), Some(Action::WidgetKey('O')));
        }
        // A stays free for "+ Add" in the Services list: map_key returns None and widget_key gives the action key.
        for c in ['a', 'A'] {
            assert_eq!(map_key(Key::Char(c)), None);
            assert_eq!(widget_key(Key::Char(c)), Some('A'));
        }
        assert_eq!(widget_key(Key::Char('o')), None);
        assert_eq!(map_key(Key::Char('E')), Some(Action::WidgetKey('E')), "Shift+E");
        assert_eq!(map_key(Key::Char('e')), Some(Action::ToggleExternal), "plain E stays external");
        for c in ['p', 'P'] {
            assert_eq!(map_key(Key::Char(c)), Some(Action::Picker), "P still opens the picker when there is no P action");
        }
    }

    #[test]
    fn digits_one_to_nine_select_a_page() {
        for d in 1..=9usize {
            let c = char::from_digit(d as u32, 10).unwrap();
            assert_eq!(map_key(Key::Char(c)), Some(Action::Select(d - 1)));
        }
        assert_eq!(map_key(Key::Char('0')), None);
    }

    #[test]
    fn selection_moves_in_the_grid_and_in_the_list() {
        // grid: 3 columns x 2 rows; down goes three tiles further
        assert_eq!(move_selection(Mode::Grid, 0, 8, Action::Right), Some(1));
        assert_eq!(move_selection(Mode::Grid, 0, 8, Action::Down), Some(3));
        assert_eq!(move_selection(Mode::Grid, 4, 8, Action::Down), Some(7));
        assert_eq!(move_selection(Mode::Grid, 7, 8, Action::Down), None);
        assert_eq!(move_selection(Mode::Grid, 4, 8, Action::Up), Some(1));
        assert_eq!(move_selection(Mode::Grid, 1, 8, Action::Up), Some(0));
        assert_eq!(move_selection(Mode::Grid, 0, 8, Action::Left), None);
        assert_eq!(move_selection(Mode::Grid, 7, 8, Action::Right), None);
        // list: one row at a time, left/right also walk the rows
        assert_eq!(move_selection(Mode::List, 3, 8, Action::Down), Some(4));
        assert_eq!(move_selection(Mode::List, 3, 8, Action::Up), Some(2));
        assert_eq!(move_selection(Mode::List, 3, 8, Action::Right), Some(4));
        assert_eq!(move_selection(Mode::List, 3, 8, Action::Left), Some(2));
        assert_eq!(move_selection(Mode::List, 0, 8, Action::Up), None);
        assert_eq!(move_selection(Mode::List, 7, 8, Action::Down), None);
        // no entries, or a key that is not a direction
        assert_eq!(move_selection(Mode::Grid, 0, 0, Action::Right), None);
        assert_eq!(move_selection(Mode::Grid, 0, 8, Action::Enter), None);
        assert_eq!(move_selection(Mode::Grid, 0, 8, Action::ToggleTheme), None);
        // a selection left out of range is brought back to the last entry
        assert_eq!(move_selection(Mode::Grid, 99, 8, Action::Down), Some(7));
    }

    #[test]
    fn paged_selection_crosses_page_edges_in_display_order() {
        // 14 tiles at 320x170: pages of 6, 6 and 2, each row of three.
        let pages = [
            Page { name: None, indices: vec![0, 1, 2, 3, 4, 5] },
            Page { name: None, indices: vec![6, 7, 8, 9, 10, 11] },
            Page { name: None, indices: vec![12, 13] },
        ];
        for (selected, action, want) in [
            (5, Action::Right, 6),
            (6, Action::Left, 5),
            (2, Action::Down, 5),
            (1, Action::Down, 4),
            (3, Action::Down, 6),
            (4, Action::Down, 7),
            (5, Action::Down, 8),
            (6, Action::Up, 3),
            (7, Action::Up, 4),
            (8, Action::Up, 5),
            (0, Action::Up, 0),
            (13, Action::Down, 13),
            (12, Action::Up, 9),
            (11, Action::Right, 12),
            (12, Action::Left, 11),
        ] {
            let got = move_selection_paged(Mode::Grid, selected, 14, &pages, action);
            let want = (want != selected).then_some(want);
            assert_eq!(got, want, "grid {selected} {action:?}");
        }
        // In a named/mixed layout the display order of a page is its `indices` order.
        let named = [
            Page { name: Some("Réseau".into()), indices: vec![0, 3] },
            Page { name: Some("Maison".into()), indices: vec![2, 5] },
            Page { name: None, indices: vec![1, 4, 6, 7] },
        ];
        assert_eq!(move_selection_paged(Mode::Grid, 3, 8, &named, Action::Right), Some(2));
        assert_eq!(move_selection_paged(Mode::Grid, 2, 8, &named, Action::Left), Some(3));
        assert_eq!(move_selection_paged(Mode::Grid, 0, 8, &named, Action::Down), Some(2));
        assert_eq!(move_selection_paged(Mode::Grid, 7, 8, &named, Action::Down), None);
        // List pages: one row at a time, crossing at the edges.
        let rows = [Page { name: None, indices: (0..7).collect() }, Page { name: None, indices: (7..14).collect() }];
        assert_eq!(move_selection_paged(Mode::List, 6, 14, &rows, Action::Down), Some(7));
        assert_eq!(move_selection_paged(Mode::List, 7, 14, &rows, Action::Up), Some(6));
        assert_eq!(move_selection_paged(Mode::List, 0, 14, &rows, Action::Up), None);
        assert_eq!(move_selection_paged(Mode::List, 13, 14, &rows, Action::Down), None);
        // No pages, no entries: nothing moves.
        assert_eq!(move_selection_paged(Mode::Grid, 0, 0, &[], Action::Right), None);
    }
}
