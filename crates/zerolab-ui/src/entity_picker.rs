// SPDX-License-Identifier: MIT
//! The Home Assistant entity picker: a scrollable list of entities with a check box on each row, a filter field on
//! top and a "N selected" counter in the title bar. The same code draws the built-in 320x170 screen and the external
//! 320x240 panel; only the list grows.

use crate::font::Fonts;
use crate::i18n::{tr, Lang, Str};
use crate::painter::Painter;
use crate::style::{ThemeKind, CONTENT_TOP, FOOT_H, INSET};
use zerolab_core::widgets::homeassistant::EntityInfo;
use zerostack_platform::{Canvas, Rgb};

/// Which part of the picker takes the keys: the filter text field or the list of entities.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Focus {
    Filter,
    #[default]
    List,
}

impl Focus {
    pub fn next(self) -> Focus {
        match self {
            Focus::Filter => Focus::List,
            Focus::List => Focus::Filter,
        }
    }
}

/// True when `e` passes `filter`: every whitespace-separated word must appear (case-insensitively) in the name, the
/// id, the domain, the state or the unit. An empty filter matches everything.
pub fn matches_filter(e: &EntityInfo, filter: &str) -> bool {
    let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return true;
    }
    let mut haystack = format!("{} {} {} {}", e.name.to_lowercase(), e.id.to_lowercase(), e.domain.to_lowercase(), e.state.to_lowercase());
    if let Some(unit) = e.unit.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        haystack.push(' ');
        haystack.push_str(&unit.to_lowercase());
    }
    words.iter().all(|word| haystack.contains(word.as_str()))
}

/// Indices of the entities that pass the filter, in their sorted order.
pub fn visible_indices(entries: &[EntityInfo], filter: &str) -> Vec<usize> {
    entries.iter().enumerate().filter(|(_, e)| matches_filter(e, filter)).map(|(i, _)| i).collect()
}

/// Moves the cursor by `delta` rows in a list of `count` visible rows, clamped to the first and last row.
pub fn move_cursor(cursor: usize, count: usize, delta: isize) -> usize {
    if count == 0 {
        return 0;
    }
    let max = count - 1;
    let current = cursor.min(max) as isize;
    (current + delta).clamp(0, max as isize) as usize
}

/// The state shown on the row, with its unit when the entity has one.
pub fn state_text(e: &EntityInfo) -> String {
    match e.unit.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        Some(unit) => format!("{} {unit}", e.state),
        None => e.state.clone(),
    }
}

struct Metrics {
    body_x: i32,
    body_y: i32,
    body_w: i32,
    body_h: i32,
}

impl Metrics {
    fn new(w: i32, h: i32) -> Self {
        let w = w.max(1);
        let h = h.max(1);
        let foot_y = h - INSET - FOOT_H;
        let body_y = CONTENT_TOP;
        Self { body_x: INSET, body_y, body_w: (w - 2 * INSET).max(1), body_h: (foot_y - 2 - body_y).max(1) }
    }
}

/// What the picker shows.
pub struct PickerView<'a> {
    pub lang: Lang,
    pub theme: ThemeKind,
    /// Every entity, in the core's order (domain, then name).
    pub entries: &'a [EntityInfo],
    /// Checked flag for each entity of `entries` (same length and order).
    pub checked: &'a [bool],
    /// Indices of `entries` that pass the filter; the cursor walks this list.
    pub visible: &'a [usize],
    /// Position in `visible` of the highlighted row.
    pub cursor: usize,
    /// Filter text typed so far (empty shows the placeholder).
    pub filter: &'a str,
    pub focus: Focus,
    /// Save error shown in the footer slot instead of the key hints.
    pub notice: Option<&'a str>,
}

fn checked_count(view: &PickerView) -> usize {
    view.checked.iter().filter(|c| **c).count()
}

/// Draws the picker: the filter field, then the visible entities with a check box, name, domain and state.
pub fn draw_entity_picker(canvas: &mut Canvas, fonts: &Fonts, v: &PickerView) {
    let m = Metrics::new(canvas.w, canvas.h);
    let t = v.theme.theme();
    canvas.fill_rect(0, 0, canvas.w.max(1), canvas.h.max(1), t.background);
    let mut p = Painter::new(canvas, fonts, t);
    p.frame();
    let counter = format!("{} {}", checked_count(v), tr(v.lang, Str::PickerSelected));
    p.bar(tr(v.lang, Str::PickerTitle), &counter, v.lang.code());
    if let Some(notice) = v.notice {
        p.notice(notice, t.down);
    } else {
        p.footer(&[("Space", Str::PickerCheck), ("Tab", Str::PickerFilter), ("Esc", Str::HintCancel), ("F2", Str::HintValidate)], v.lang);
    }

    // The filter field takes the first band of the body.
    let filter_h = ((m.body_h as f32 * 0.17).round() as i32).clamp(12, 24).min(m.body_h);
    let gap = ((m.body_h as f32 * 0.025).round() as i32).max(1);
    let focused = v.focus == Focus::Filter;
    let border = if focused { t.primary } else { t.border };
    let fill = if focused { t.surface_alt } else { t.surface };
    p.rect(m.body_x, m.body_y, m.body_w, filter_h, border);
    p.rect(m.body_x + 1, m.body_y + 1, m.body_w - 2, filter_h - 2, fill);
    let fpx = ((filter_h as f32 * 0.50).round() as u32).max(7);
    let flh = p.fonts.line_height(fpx, false);
    let fpad = ((filter_h as f32 * 0.22).round() as i32).max(3);
    let text = if v.filter.is_empty() {
        tr(v.lang, Str::PickerFilter).to_string()
    } else if focused {
        format!("{}|", v.filter)
    } else {
        v.filter.to_string()
    };
    let color = if v.filter.is_empty() { t.dim } else { t.text };
    let shown = p.fonts.clip(&text, fpx, false, (m.body_w - 2 - 2 * fpad).max(1));
    p.text(&shown, fpx, false, color, m.body_x + 1 + fpad, m.body_y + (filter_h - flh) / 2, None);

    // The list takes what is left, from one row per ~22 px on the built-in screen to seven rows on the panel.
    let list_y = m.body_y + filter_h + gap;
    let list_h = (m.body_y + m.body_h - list_y).max(1);
    let rows = (((list_h + 2) / 22).max(1) as usize).min(8);
    let row_gap = ((list_h as f32 * 0.02).round() as i32).max(1);
    let row_h = ((list_h - (rows as i32 - 1) * row_gap) / rows as i32).max(8);
    if v.visible.is_empty() {
        let px = ((row_h as f32 * 0.42).round() as u32).max(6);
        let lh = p.fonts.line_height(px, false);
        let text = tr(v.lang, Str::PickerEmpty);
        let tw = p.fonts.width(text, px, false);
        p.text(text, px, false, t.dim, m.body_x + (m.body_w - tw) / 2, list_y + (list_h - lh) / 2, None);
        return;
    }
    let cursor = v.cursor.min(v.visible.len() - 1);
    let first = if cursor >= rows { cursor + 1 - rows } else { 0 };
    for slot in 0..rows {
        let Some(&index) = v.visible.get(first + slot) else { break };
        let y = list_y + slot as i32 * (row_h + row_gap);
        let selected = first + slot == cursor;
        draw_row(&mut p, &m, v, index, y, row_h, selected);
    }
}

fn draw_row(p: &mut Painter, m: &Metrics, v: &PickerView, index: usize, y: i32, row_h: i32, selected: bool) {
    let t = p.theme;
    let Some(e) = v.entries.get(index) else { return };
    let checked = v.checked.get(index).copied().unwrap_or(false);
    let bw = if selected { 2 } else { 1 };
    let border = if selected { t.primary } else { t.border };
    let fill = if selected { t.surface_alt } else { t.surface };
    p.rect(m.body_x, y, m.body_w, row_h, border);
    p.rect(m.body_x + bw, y + bw, m.body_w - 2 * bw, row_h - 2 * bw, fill);

    let pad = ((row_h as f32 * 0.18).round() as i32).max(2);
    let side = ((row_h as f32 * 0.46).round() as i32).clamp(7, 13);
    let bx = m.body_x + bw + pad;
    let by = y + (row_h - side) / 2;
    if checked {
        p.rect(bx, by, side, side, t.ok);
        let inner = (side / 3).max(1);
        p.rect(bx + inner, by + inner, side - 2 * inner, side - 2 * inner, t.background);
    } else {
        p.rect(bx, by, side, side, t.dim);
        p.rect(bx + 1, by + 1, side - 2, side - 2, fill);
    }

    let name_px = ((row_h as f32 * 0.46).round() as u32).max(6);
    let detail_px = ((row_h as f32 * 0.36).round() as u32).max(5);
    let name_lh = p.fonts.line_height(name_px, true);
    let detail_lh = p.fonts.line_height(detail_px, false);
    let tx = bx + side + pad;
    let right = m.body_x + m.body_w - bw - pad;

    let detail = format!("{} · {}", e.domain, state_text(e));
    let detail_max = ((m.body_w as f32 * 0.42).round() as i32).max(1);
    let detail = p.fonts.clip(&detail, detail_px, false, detail_max);
    let dw = p.fonts.width(&detail, detail_px, false);
    let detail_x = (right - dw).max(tx);
    let name_max = (detail_x - pad - tx).max(1);
    let name = p.fonts.clip(&e.name, name_px, true, name_max);
    p.text(&name, name_px, true, t.text, tx, y + (row_h - name_lh) / 2, None);
    p.text(&detail, detail_px, false, t.dim, detail_x, y + (row_h - detail_lh) / 2, None);
}

/// The loading, failure and "edit config.json" cards: the family frame, a coloured card and a wrapped message.
pub fn draw_picker_message(canvas: &mut Canvas, fonts: &Fonts, lang: Lang, theme: ThemeKind, message: &str, accent: Rgb) {
    let m = Metrics::new(canvas.w, canvas.h);
    let t = theme.theme();
    canvas.fill_rect(0, 0, canvas.w.max(1), canvas.h.max(1), t.background);
    let mut p = Painter::new(canvas, fonts, t);
    p.frame();
    p.bar(tr(lang, Str::PickerTitle), "", lang.code());
    p.footer(&[("Esc", Str::HintBack)], lang);

    p.card(m.body_x, m.body_y, m.body_w, m.body_h, accent, t.surface);
    let pad = ((m.body_h as f32 * 0.10).round() as i32).max(3);
    let inner_x = m.body_x + 2 + pad;
    let inner_w = (m.body_w - 4 - 2 * pad).max(1);
    let inner_h = (m.body_h - 4 - 2 * pad).max(1);
    let px = ((m.body_h as f32 * 0.12).round() as u32).clamp(7, 12);
    let lines = p.fonts.wrap(message, px, false, inner_w);
    let lh = p.fonts.line_height(px, false).max(1);
    let total = lines.len() as i32 * lh;
    let mut y = m.body_y + 2 + pad + ((inner_h - total) / 2).max(0);
    let bottom = m.body_y + m.body_h - 2 - pad;
    for line in &lines {
        if y + lh > bottom + 1 {
            break;
        }
        p.text_centered(line, px, false, t.text, inner_x, y, inner_w, lh);
        y += lh;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::DARK;

    fn entity(id: &str, name: &str, state: &str, unit: Option<&str>) -> EntityInfo {
        EntityInfo {
            id: id.to_string(),
            name: name.to_string(),
            domain: id.split_once('.').map(|(d, _)| d).unwrap_or("").to_string(),
            state: state.to_string(),
            unit: unit.map(str::to_string),
        }
    }

    fn entries() -> Vec<EntityInfo> {
        vec![
            entity("binary_sensor.front_door", "Front door", "off", None),
            entity("light.kitchen", "Kitchen light", "on", None),
            entity("sensor.living_temp", "Living temperature", "21.5", Some("°C")),
            entity("person.alice", "Alice", "home", None),
        ]
    }

    fn render(w: i32, h: i32, f: impl FnOnce(&mut Canvas, &Fonts)) -> Canvas {
        let fonts = Fonts::fallback();
        let mut c = Canvas::new(w, h, 0);
        f(&mut c, &fonts);
        assert_eq!((c.w, c.h), (w, h));
        assert_eq!(c.to_rgb565().len(), (w * h) as usize * 2);
        c
    }

    #[test]
    fn the_filter_matches_name_id_domain_and_state_without_case() {
        let e = entries();
        assert!(matches_filter(&e[0], ""));
        assert!(matches_filter(&e[0], "   "));
        assert!(matches_filter(&e[0], "door"));
        assert!(matches_filter(&e[0], "FRONT"));
        assert!(matches_filter(&e[0], "binary_sensor"));
        assert!(matches_filter(&e[0], "off"));
        assert!(!matches_filter(&e[0], "kitchen"));
        // several words must all match, in any order
        assert!(matches_filter(&e[2], "living °c"));
        assert!(matches_filter(&e[2], "21.5 temp"));
        assert!(!matches_filter(&e[2], "living kitchen"));

        assert_eq!(visible_indices(&e, ""), vec![0, 1, 2, 3]);
        assert_eq!(visible_indices(&e, "li"), vec![1, 2, 3], "light, living and Alice");
        assert_eq!(visible_indices(&e, "person"), vec![3]);
        assert!(visible_indices(&e, "nothing").is_empty());
    }

    #[test]
    fn the_cursor_moves_within_the_visible_rows_and_clamps() {
        assert_eq!(move_cursor(0, 5, 1), 1);
        assert_eq!(move_cursor(4, 5, 1), 4);
        assert_eq!(move_cursor(0, 5, -1), 0);
        assert_eq!(move_cursor(99, 5, -1), 3);
        assert_eq!(move_cursor(3, 0, 1), 0);
        assert_eq!(move_cursor(3, 0, -1), 0);
        assert_eq!(Focus::List.next(), Focus::Filter);
        assert_eq!(Focus::Filter.next(), Focus::List);
    }

    #[test]
    fn the_state_carries_its_unit() {
        assert_eq!(state_text(&entries()[2]), "21.5 °C");
        assert_eq!(state_text(&entries()[1]), "on");
        let mut blank = entries()[2].clone();
        blank.unit = Some("  ".to_string());
        assert_eq!(state_text(&blank), "21.5");
    }

    #[test]
    fn the_picker_draws_on_both_screens_in_every_theme_and_language() {
        let e = entries();
        let checked = [true, false, true, false];
        for (w, h) in [(320, 170), (320, 240), (160, 85), (40, 24)] {
            for theme in [ThemeKind::Dark, ThemeKind::Light] {
                for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                    for focus in [Focus::Filter, Focus::List] {
                        for filter in ["", "li"] {
                            let visible = visible_indices(&e, filter);
                            let v = PickerView {
                                lang,
                                theme,
                                entries: &e,
                                checked: &checked,
                                visible: &visible,
                                cursor: 1,
                                filter,
                                focus,
                                notice: None,
                            };
                            let c = render(w, h, |c, f| draw_entity_picker(c, f, &v));
                            assert_eq!(c.get(0, 0), Some(theme.theme().background), "{w}x{h} {lang:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_selection_the_filter_and_the_focus_change_the_pixels() {
        let e = entries();
        let checked = [false, false, false, false];
        let visible = visible_indices(&e, "");
        let base = PickerView {
            lang: Lang::En,
            theme: ThemeKind::Dark,
            entries: &e,
            checked: &checked,
            visible: &visible,
            cursor: 0,
            filter: "",
            focus: Focus::List,
            notice: None,
        };
        let a = render(320, 170, |c, f| draw_entity_picker(c, f, &base));
        let selected = [true, false, false, false];
        let b = render(320, 170, |c, f| draw_entity_picker(c, f, &PickerView { checked: &selected, ..base }));
        assert_ne!(a.to_rgb565(), b.to_rgb565());
        // the checked box uses the ok colour
        let px: Vec<u32> = (0..170 * 320).map(|i| b.get(i % 320, i / 320).unwrap()).collect();
        assert!(px.contains(&DARK.ok));
        let moved = render(320, 170, |c, f| draw_entity_picker(c, f, &PickerView { cursor: 2, ..base }));
        assert_ne!(a.to_rgb565(), moved.to_rgb565());
        let focused = render(320, 170, |c, f| draw_entity_picker(c, f, &PickerView { focus: Focus::Filter, ..base }));
        assert_ne!(a.to_rgb565(), focused.to_rgb565());
        let filtered = visible_indices(&e, "li");
        let typed = render(320, 170, |c, f| draw_entity_picker(c, f, &PickerView { filter: "li", visible: &filtered, ..base }));
        assert_ne!(a.to_rgb565(), typed.to_rgb565());
        // an empty filter result shows the "no entity" line, and a notice replaces the hints
        let none = render(320, 240, |c, f| draw_entity_picker(c, f, &PickerView { filter: "zz", visible: &[], ..base }));
        assert_ne!(a.to_rgb565(), none.to_rgb565());
        let notice = render(320, 240, |c, f| draw_entity_picker(c, f, &PickerView { notice: Some("services.json: boom"), ..base }));
        assert_ne!(a.to_rgb565(), notice.to_rgb565());
        // a long list scrolls to the cursor without panicking
        let many: Vec<EntityInfo> = (0..40).map(|i| entity("sensor.x", &format!("Sensor {i}"), "on", None)).collect();
        let all = visible_indices(&many, "");
        let top = render(320, 170, |c, f| draw_entity_picker(c, f, &PickerView { entries: &many, checked: &[], visible: &all, ..base }));
        let end = render(320, 170, |c, f| {
            draw_entity_picker(c, f, &PickerView { entries: &many, checked: &[], visible: &all, cursor: 39, ..base })
        });
        assert_ne!(top.to_rgb565(), end.to_rgb565());
    }

    #[test]
    fn the_message_cards_draw_in_every_language_and_size() {
        for (w, h) in [(320, 170), (320, 240), (80, 48)] {
            for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                for accent in [DARK.accent, DARK.down, DARK.warn] {
                    let c = render(w, h, |c, f| draw_picker_message(c, f, lang, ThemeKind::Dark, "a message", accent));
                    assert_eq!(c.get(0, 0), Some(DARK.background));
                }
            }
        }
    }
}
