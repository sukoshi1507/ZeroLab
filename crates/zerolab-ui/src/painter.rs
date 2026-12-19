// SPDX-License-Identifier: MIT
//! The family look shared by every screen: cream frame, title bar with the language key, footer of key caps.
//! The same code draws the built-in 320x170 screen and the external 320x240 panel; only the body grows.

use crate::font::Fonts;
use crate::i18n::{tr, Lang, Str};
use crate::style::{Theme, BAR_H, CONTENT_TOP, FOOT_H, INSET};
use zerostack_platform::{Canvas, Rgb};

/// The key that changes the language, at the right of every title bar.
const LANG_KEY: &str = "F2";
const KEY_PX: u32 = 9;
const KEY_H: i32 = 13;

pub struct Painter<'a> {
    pub canvas: &'a mut Canvas,
    pub fonts: &'a Fonts,
    pub theme: &'a Theme,
}

impl<'a> Painter<'a> {
    pub fn new(canvas: &'a mut Canvas, fonts: &'a Fonts, theme: &'a Theme) -> Self {
        Self { canvas, fonts, theme }
    }

    pub fn w(&self) -> i32 {
        self.canvas.w.max(1)
    }

    pub fn h(&self) -> i32 {
        self.canvas.h.max(1)
    }

    pub fn inner_w(&self) -> i32 {
        (self.w() - 2 * INSET).max(1)
    }

    /// Top of the footer bar: fixed from the bottom, so the body takes every extra row on a tall panel.
    pub fn footer_y(&self) -> i32 {
        self.h() - INSET - FOOT_H
    }

    /// The body between the title bar and the footer, inset like the bars.
    pub fn body(&self) -> (i32, i32, i32, i32) {
        let x = INSET;
        let y = CONTENT_TOP;
        let w = self.inner_w();
        let h = (self.footer_y() - 2 - y).max(1);
        (x, y, w, h)
    }

    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb) {
        if w > 0 && h > 0 {
            self.canvas.fill_rect(x, y, w, h, c);
        }
    }

    /// One line, cut with "..." when `max_w` is given and the text is longer.
    pub fn text(&mut self, s: &str, px: u32, bold: bool, color: Rgb, x: i32, y: i32, max_w: Option<i32>) {
        match max_w {
            Some(w) if w > 0 => {
                let clipped = self.fonts.clip(s, px, bold, w);
                self.fonts.draw(self.canvas, &clipped, x, y, px, bold, color);
            }
            Some(_) => {}
            None => {
                self.fonts.draw(self.canvas, s, x, y, px, bold, color);
            }
        }
    }

    /// Wrapped text; returns the number of lines drawn.
    pub fn paragraph(&mut self, s: &str, px: u32, color: Rgb, x: i32, y: i32, w: i32) -> usize {
        if w <= 0 {
            return 0;
        }
        let lines = self.fonts.wrap(s, px, false, w);
        let lh = self.fonts.line_height(px, false);
        for (i, l) in lines.iter().enumerate() {
            self.fonts.draw(self.canvas, l, x, y + i as i32 * lh, px, false, color);
        }
        lines.len()
    }

    pub fn text_centered(&mut self, s: &str, px: u32, bold: bool, color: Rgb, x: i32, y: i32, w: i32, h: i32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let tw = self.fonts.width(s, px, bold);
        let th = self.fonts.line_height(px, bold);
        self.fonts.draw(self.canvas, s, x + (w - tw) / 2, y + (h - th) / 2, px, bold, color);
    }

    pub fn text_right(&mut self, s: &str, px: u32, bold: bool, color: Rgb, right: i32, y: i32) {
        let w = self.fonts.width(s, px, bold);
        self.text(s, px, bold, color, right - w, y, None);
    }

    /// Cream outline, red band, dark line, orange studs: the same frame as ZeroTag, ZeroJanKenPon and ZeroTivi.
    pub fn frame(&mut self) {
        let (w, h) = (self.w(), self.h());
        let (cream, accent, background, primary) = (self.theme.cream, self.theme.accent, self.theme.background, self.theme.primary);
        self.rect(0, 0, w, 1, cream);
        self.rect(0, h - 1, w, 1, cream);
        self.rect(0, 0, 1, h, cream);
        self.rect(w - 1, 0, 1, h, cream);
        self.rect(1, 1, w - 2, 2, accent);
        self.rect(1, h - 3, w - 2, 2, accent);
        self.rect(1, 1, 2, h - 2, accent);
        self.rect(w - 3, 1, 2, h - 2, accent);
        self.rect(3, 3, w - 6, 1, background);
        self.rect(3, h - 4, w - 6, 1, background);
        self.rect(3, 3, 1, h - 6, background);
        self.rect(w - 4, 3, 1, h - 6, background);
        for (x, y) in [(0, 0), (w - 2, 0), (0, h - 2), (w - 2, h - 2)] {
            self.rect(x, y, 2, 2, background);
        }
        for (x, y) in [(INSET, INSET), (w - INSET - 2, INSET), (INSET, h - INSET - 2), (w - INSET - 2, h - INSET - 2)] {
            self.rect(x, y, 2, 2, primary);
        }
    }

    /// Left edge of the `F2` capsule and of the language code at the right of a title bar.
    fn lang_layout(&self, code: &str) -> (i32, i32, String) {
        let code = code.to_uppercase();
        let kw = self.fonts.width(LANG_KEY, KEY_PX, false) + 8;
        let x = self.w() - INSET - 6 - kw - 3 - self.fonts.width(&code, KEY_PX, false);
        (x, kw, code)
    }

    /// Right edge reserved by the `F2` capsule and the language code.
    pub fn lang_right(&self, code: &str) -> i32 {
        let (x, kw, code) = self.lang_layout(code);
        x + kw + 3 + self.fonts.width(&code, KEY_PX, false)
    }

    /// The key that changes the language, with the current one: `[F2] FR`.
    pub fn lang_key(&mut self, code: &str) {
        let (x, kw, code) = self.lang_layout(code);
        let (surface, cream, text, dim) = (self.theme.surface, self.theme.cream, self.theme.text, self.theme.dim);
        self.canvas.bordered(x, INSET + 2, kw, KEY_H, surface, 2, cream);
        self.text_centered(LANG_KEY, KEY_PX, false, text, x + 2, INSET + 4, kw - 4, 9);
        self.text(&code, KEY_PX, false, dim, x + kw + 3, INSET + 2, None);
    }

    fn bar_to(&mut self, title: &str, subtitle: &str, right: i32) {
        let (surface, accent, primary, text, dim) =
            (self.theme.surface, self.theme.accent, self.theme.primary, self.theme.text, self.theme.dim);
        self.rect(INSET, INSET, self.inner_w(), BAR_H, surface);
        self.rect(INSET, INSET + BAR_H - 1, self.inner_w(), 1, accent);
        self.canvas.fill_circle(INSET as f32 + 11.0, INSET as f32 + 8.5, 3.5, primary);
        self.text(title, 12, true, text, INSET + 22, INSET + 2, None);
        let sx = INSET + 22 + self.fonts.width(title, 12, true) + 8;
        self.text(subtitle, 10, false, dim, sx, INSET + 3, Some(right - sx));
    }

    /// Title bar: status dot, bold title, dim subtitle, then the language key at the right.
    pub fn bar(&mut self, title: &str, subtitle: &str, code: &str) {
        let right = self.lang_layout(code).0 - 6;
        self.bar_to(title, subtitle, right);
        self.lang_key(code);
    }

    /// Width of the three health counters (dot, number), in the order drawn.
    fn counts_width(&self, counts: [usize; 3]) -> i32 {
        let mut total = 0;
        for (i, n) in counts.iter().enumerate() {
            if i > 0 {
                total += 7;
            }
            total += 6 + 2 + self.fonts.width(&n.to_string(), KEY_PX, true);
        }
        total
    }

    fn draw_counts(&mut self, counts: [usize; 3], right: i32) {
        let (text, lh) = (self.theme.text, self.fonts.line_height(KEY_PX, true));
        let ty = INSET + (BAR_H - lh) / 2;
        let cy = INSET as f32 + BAR_H as f32 / 2.0;
        let mut x_right = right;
        // Largest first from the right: red, yellow, green.
        for (i, (health, n)) in [
            (zerolab_core::widget::Health::Down, counts[2]),
            (zerolab_core::widget::Health::Warn, counts[1]),
            (zerolab_core::widget::Health::Ok, counts[0]),
        ]
        .into_iter()
        .enumerate()
        {
            if i > 0 {
                x_right -= 7;
            }
            let label = n.to_string();
            let tw = self.fonts.width(&label, KEY_PX, true);
            let left = x_right - tw;
            self.text(&label, KEY_PX, true, text, left, ty, None);
            let cx = left as f32 - 2.0 - 3.0;
            self.canvas.fill_circle(cx, cy, 3.0, self.theme.health(health));
            x_right = left - 2 - 6;
        }
    }

    /// Title bar with the health counters just left of the language key (dashboard and companion).
    pub fn bar_counts(&mut self, title: &str, subtitle: &str, code: &str, counts: [usize; 3]) {
        let lang_x = self.lang_layout(code).0;
        let counts_w = self.counts_width(counts);
        let counts_right = lang_x - 8;
        let counts_left = counts_right - counts_w;
        self.bar_to(title, subtitle, counts_left - 6);
        self.draw_counts(counts, counts_right);
        self.lang_key(code);
    }

    /// The footer background: dark bar with a thin border line at its top.
    pub fn footer_bg(&mut self) {
        let y = self.footer_y();
        let (bar, border) = (self.theme.bar, self.theme.border);
        self.rect(INSET, y, self.inner_w(), FOOT_H, bar);
        self.rect(INSET, y, self.inner_w(), 1, border);
    }

    /// Largest text size (9 px down to 5) at which the hints fit the footer width.
    pub fn footer_px(&self, hints: &[(&str, Str)], lang: Lang) -> u32 {
        let mut px = KEY_PX;
        while px > 5 && self.footer_width(hints, lang, px) > self.inner_w() - 12 {
            px -= 1;
        }
        px
    }

    pub fn footer_width(&self, hints: &[(&str, Str)], lang: Lang, px: u32) -> i32 {
        hints.iter().map(|(k, l)| self.fonts.width(k, px, false) + 8 + 3 + self.fonts.width(tr(lang, *l), px, false) + 6).sum::<i32>() - 6
    }

    fn draw_hints(&mut self, hints: &[(&str, Str)], lang: Lang, mut x: i32, px: u32, label_color: Rgb) {
        let y0 = self.footer_y();
        let lh = self.fonts.line_height(px, false);
        let ly = y0 + 3 + (KEY_H - lh) / 2;
        let (surface, cream, text) = (self.theme.surface, self.theme.cream, self.theme.text);
        for (key, label) in hints {
            let kw = self.fonts.width(key, px, false) + 8;
            self.canvas.bordered(x, y0 + 3, kw, KEY_H, surface, 2, cream);
            self.text_centered(key, px, false, text, x + 2, y0 + 5, kw - 4, 9);
            let lx = x + kw + 3;
            let text = tr(lang, *label);
            self.text(text, px, false, label_color, lx, ly, None);
            x = lx + self.fonts.width(text, px, false) + 6;
        }
    }

    /// Footer: key caps with their labels, left aligned after the frame inset like the family screens.
    pub fn footer(&mut self, hints: &[(&str, Str)], lang: Lang) {
        self.footer_colored(hints, lang, None);
    }

    /// Same footer, with the labels in another colour (the armed delete warning).
    pub fn footer_colored(&mut self, hints: &[(&str, Str)], lang: Lang, label_color: Option<Rgb>) {
        self.footer_bg();
        let px = self.footer_px(hints, lang);
        self.draw_hints(hints, lang, INSET + 6, px, label_color.unwrap_or(self.theme.dim));
    }

    /// Footer with a free line on the left and key hints at the right (the companion view).
    pub fn footer_split(&mut self, left: &str, hints: &[(&str, Str)], lang: Lang) {
        self.footer_bg();
        let px = self.footer_px(hints, lang);
        let hints_w = self.footer_width(hints, lang, px);
        let hints_x = (self.w() - INSET - 6 - hints_w).max(INSET + 6);
        let lh = self.fonts.line_height(px, false);
        let ly = self.footer_y() + 3 + (KEY_H - lh) / 2;
        let max_w = (hints_x - 8 - (INSET + 6)).max(1);
        self.text(left, px, false, self.theme.dim, INSET + 6, ly, Some(max_w));
        self.draw_hints(hints, lang, hints_x, px, self.theme.dim);
    }

    /// A one-line message in the footer slot, with a coloured marker so it reads as a state, not a hint.
    pub fn notice(&mut self, text: &str, color: Rgb) {
        self.footer_bg();
        let y0 = self.footer_y();
        self.rect(INSET, y0, 3, FOOT_H, color);
        let px = KEY_PX;
        let lh = self.fonts.line_height(px, true);
        let max_w = (self.inner_w() - 14).max(1);
        let clipped = self.fonts.clip(text, px, true, max_w);
        let tw = self.fonts.width(&clipped, px, true);
        self.text(&clipped, px, true, color, INSET + (self.inner_w() - tw) / 2, y0 + (FOOT_H - lh) / 2, None);
    }

    /// The body panel used by the detail, report, services and companion screens.
    pub fn card(&mut self, x: i32, y: i32, w: i32, h: i32, border: Rgb, fill: Rgb) {
        self.rect(x, y, w, h, border);
        self.rect(x + 1, y + 1, w - 2, h - 2, fill);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{DARK, LIGHT};

    fn render(w: i32, h: i32, theme: &Theme) -> Canvas {
        let fonts = Fonts::fallback();
        let mut c = Canvas::new(w, h, theme.background);
        let mut p = Painter::new(&mut c, &fonts, theme);
        p.frame();
        p.bar("ZeroLab", "Grille", "fr");
        p.footer(&[("Enter", Str::HintView), ("Esc", Str::HintBack)], Lang::Fr);
        c
    }

    #[test]
    fn the_frame_keeps_the_family_corners_and_studs() {
        let fonts = Fonts::fallback();
        let mut c = Canvas::new(320, 170, DARK.background);
        let mut p = Painter::new(&mut c, &fonts, &DARK);
        p.frame();
        assert_eq!(c.get(0, 0), Some(DARK.background));
        assert_eq!(c.get(1, 1), Some(DARK.background));
        assert_eq!(c.get(2, 1), Some(DARK.accent));
        assert_eq!(c.get(3, 3), Some(DARK.background));
        assert_eq!(c.get(INSET, INSET), Some(DARK.primary));
        assert_eq!(c.get(320 - INSET - 2, 170 - INSET - 2), Some(DARK.primary));
    }

    #[test]
    fn the_title_bar_and_footer_keep_the_reference_geometry_on_both_screens() {
        for h in [170, 240] {
            let c = render(320, h, &DARK);
            // title bar surface and accent line
            assert_eq!(c.get(INSET + 2, INSET + 2), Some(DARK.surface));
            assert_eq!(c.get(INSET + 2, INSET + BAR_H - 1), Some(DARK.accent));
            // footer bar starts at the same distance from the bottom
            assert_eq!(c.get(INSET + 2, h - INSET - FOOT_H + 1), Some(DARK.bar));
            // the body keeps the same top, and only its height grows
            let fonts = Fonts::fallback();
            let mut canvas = Canvas::new(320, h, 0);
            let p = Painter::new(&mut canvas, &fonts, &DARK);
            assert_eq!(p.body().1, CONTENT_TOP);
            assert_eq!(p.body().3, if h == 170 { 122 } else { 192 });
        }
    }

    #[test]
    fn both_themes_draw_the_frame_and_no_screen_panics_at_tiny_sizes() {
        for theme in [&DARK, &LIGHT] {
            for (w, h) in [(320, 170), (320, 240), (160, 85), (40, 24), (32, 18)] {
                let _ = render(w, h, theme);
            }
        }
    }

    #[test]
    fn counters_and_language_key_sit_at_the_right_of_the_bar() {
        let fonts = Fonts::fallback();
        let mut c = Canvas::new(320, 170, 0);
        let right = {
            let mut p = Painter::new(&mut c, &fonts, &DARK);
            p.frame();
            p.bar_counts("ZeroLab", "Grille", "ja", [5, 1, 2]);
            // the language capsule is the last thing on the bar, before the right inset
            p.lang_right("ja")
        };
        let px: Vec<u32> = (0..320 * 170).map(|i| c.get(i % 320, i / 320).unwrap()).collect();
        for color in [DARK.ok, DARK.warn, DARK.down] {
            assert!(px.contains(&color), "missing {color:06x}");
        }
        assert!(right <= 320 - INSET - 6 + 1);
        assert!(right > 320 - 70);
    }
}
