// SPDX-License-Identifier: MIT
//! The detail screen for one widget: its name in the family title bar, and `WidgetState.lines` as a scrollable list
//! of surface cards, one health pastille per line. The frame and the bars keep the reference geometry at every size.

use crate::font::Fonts;
use crate::i18n::{Lang, Str};
use crate::painter::Painter;
use crate::style::{ThemeKind, CONTENT_TOP, FOOT_H, INSET};
use zerolab_core::widget::{Line, WidgetState};
use zerostack_platform::Canvas;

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

/// Draws the detail screen of one widget: `name` as the title, the widget's health dot, and its `lines` with a
/// health pastille on each row. `scroll` is the index of the first visible line (clamped so the last page is full).
/// Works for any canvas size, an empty line list and the fontless fallback.
pub fn draw_detail(canvas: &mut Canvas, fonts: &Fonts, state: &WidgetState, name: &str, scroll: usize, theme: ThemeKind, lang: Lang) {
    let m = Metrics::new(canvas.w, canvas.h);
    let t = theme.theme();
    canvas.fill_rect(0, 0, canvas.w.max(1), canvas.h.max(1), t.background);
    let mut p = Painter::new(canvas, fonts, t);
    p.frame();
    let subtitle = if state.main.trim().is_empty() { state.detail.as_str() } else { state.main.as_str() };
    p.bar(name, subtitle, lang.code());
    p.footer(
        &[("↑↓", Str::HintScroll), ("K", Str::HintTest), ("E", Str::HintExternal), ("T", Str::HintTheme), ("Esc", Str::HintBack)],
        lang,
    );

    let row_h = ((m.body_h as f32 * 0.185).round() as i32).max(6);
    let row_gap = ((row_h as f32 * 0.16).round() as i32).max(1);
    let step = row_h + row_gap;
    let visible = (((m.body_h + row_gap) / step).max(1)) as usize;
    let fallback = state.lines.is_empty().then(|| fallback_lines(state));
    let lines: &[Line] = fallback.as_deref().unwrap_or(&state.lines);
    let first = scroll.min(lines.len().saturating_sub(visible));
    let px = ((row_h as f32 * 0.42).round() as u32).max(5);
    let lh = fonts.line_height(px, false);
    let radius = (row_h as f32 * 0.17).max(1.0);
    let pad = ((row_h as f32 * 0.18).round() as i32).max(2);

    for slot in 0..visible {
        let Some(line) = lines.get(first + slot) else { break };
        let y = m.body_y + slot as i32 * step;
        p.card(m.body_x, y, m.body_w, row_h, t.border, t.surface);
        let cx = m.body_x as f32 + (row_h as f32 * 0.30);
        let cy = y as f32 + row_h as f32 * 0.5;
        p.canvas.fill_circle(cx, cy, radius, t.health(line.health));
        let tx = m.body_x + (row_h as f32 * 0.30) as i32 + radius as i32 + pad;
        let max_w = (m.body_x + m.body_w - pad - tx).max(1);
        let text = fonts.clip(&line.text, px, false, max_w);
        p.text(&text, px, false, t.text, tx, y + (row_h - lh) / 2, None);
    }
}

/// When a widget has no detail lines yet, show its main value and detail summary instead of an empty page.
fn fallback_lines(state: &WidgetState) -> Vec<Line> {
    let mut lines = Vec::new();
    if !state.main.is_empty() {
        lines.push(Line { text: state.main.clone(), health: state.health });
    }
    if !state.detail.is_empty() {
        lines.push(Line { text: state.detail.clone(), health: state.health });
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{DARK, LIGHT};
    use zerolab_core::widget::Health;

    fn state() -> WidgetState {
        let lines = vec![
            Line { text: "load 0.42".into(), health: Health::Ok },
            Line { text: "storage 88 %".into(), health: Health::Warn },
            Line { text: "packet loss".into(), health: Health::Down },
            Line { text: "users 3".into(), health: Health::Ok },
            Line { text: "containers 3/12".into(), health: Health::Warn },
            Line { text: "last backup 2 h".into(), health: Health::Ok },
            Line { text: "sensor 24 °C".into(), health: Health::Ok },
            Line { text: "unreachable host".into(), health: Health::Down },
        ];
        WidgetState { health: Health::Warn, main: "88 %".into(), detail: "storage pool".into(), lines }
    }

    fn render(w: i32, h: i32, state: &WidgetState, name: &str, scroll: usize, theme: ThemeKind, lang: Lang) -> Canvas {
        let fonts = Fonts::fallback();
        let mut c = Canvas::new(w, h, theme.theme().background);
        draw_detail(&mut c, &fonts, state, name, scroll, theme, lang);
        c
    }

    #[test]
    fn draws_on_both_screens_in_every_theme_and_language() {
        let s = state();
        for (w, h) in [(320, 170), (320, 240), (160, 85), (640, 340)] {
            for theme in [ThemeKind::Dark, ThemeKind::Light] {
                for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                    for scroll in [0, 2, 99] {
                        let c = render(w, h, &s, "NAS", scroll, theme, lang);
                        assert_eq!((c.w, c.h), (w, h));
                        assert_eq!(c.to_rgb565().len(), (w * h) as usize * 2);
                    }
                }
            }
        }
    }

    #[test]
    fn health_pastilles_use_the_three_health_colours() {
        let s = state();
        for (w, h) in [(320, 170), (320, 240)] {
            let c = render(w, h, &s, "nas", 0, ThemeKind::Dark, Lang::Fr);
            let px: Vec<u32> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter_map(|(x, y)| c.get(x, y)).collect();
            for color in [DARK.ok, DARK.warn, DARK.down] {
                assert!(px.contains(&color), "{w}x{h}: missing {color:06x}");
            }
            let light = render(w, h, &s, "nas", 0, ThemeKind::Light, Lang::En);
            assert_eq!(light.get(0, 0), Some(LIGHT.background));
        }
    }

    #[test]
    fn scrolling_changes_the_visible_lines() {
        let s = state();
        for (w, h) in [(320, 170), (320, 240)] {
            let a = render(w, h, &s, "nas", 0, ThemeKind::Dark, Lang::Fr);
            let b = render(w, h, &s, "nas", 2, ThemeKind::Dark, Lang::Fr);
            assert_ne!(a.to_rgb565(), b.to_rgb565(), "{w}x{h}");
        }
        // past the end clamps to the last page
        let end = render(320, 170, &s, "nas", 99, ThemeKind::Dark, Lang::Fr);
        let near = render(320, 170, &s, "nas", 4, ThemeKind::Dark, Lang::Fr);
        assert_eq!(end.to_rgb565(), near.to_rgb565());
    }

    #[test]
    fn empty_and_single_line_states_do_not_panic() {
        let empty = WidgetState { health: Health::Ok, main: "12 ms".into(), detail: "HTTP 200".into(), lines: Vec::new() };
        let c = render(320, 170, &empty, "nas", 3, ThemeKind::Dark, Lang::Fr);
        assert_eq!(c.get(0, 0), Some(DARK.background));
        let none = WidgetState::down("");
        let _ = render(320, 240, &none, "", 0, ThemeKind::Light, Lang::Ja);
    }
}
