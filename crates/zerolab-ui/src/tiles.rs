// SPDX-License-Identifier: MIT
//! The home screen: the family frame, a title bar with the health counts and the language key, either a 3x2 grid of
//! 6 tiles or a list of 7 rows, a footer of key caps and a help page. The frame and the bars keep the reference
//! thickness on both the 320x170 built-in screen and the 320x240 external panel; only the body grows.

use crate::font::Fonts;
use crate::i18n::{tr, Lang, Str};
use crate::painter::Painter;
use crate::style::{ThemeKind, CONTENT_TOP, FOOT_H, INSET};
use zerolab_core::widget::{Health, WidgetState};
use zerostack_platform::Canvas;

/// Tiles on a grid page (3 columns x 2 rows).
pub const GRID_TILES: usize = 6;
/// Rows on a list page.
pub const LIST_ROWS: usize = 7;

/// One tile of the dashboard: the widget's name and its latest state.
pub struct Entry<'a> {
    pub name: &'a str,
    pub state: &'a WidgetState,
}

impl<'a> Entry<'a> {
    pub fn new(name: &'a str, state: &'a WidgetState) -> Self {
        Self { name, state }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Grid,
    List,
}

impl Mode {
    pub fn next(self) -> Mode {
        match self {
            Mode::Grid => Mode::List,
            Mode::List => Mode::Grid,
        }
    }
}

/// What the home screen shows.
pub struct View<'a> {
    pub lang: Lang,
    pub theme: ThemeKind,
    pub mode: Mode,
    /// Index into `entries` of the selected tile or row.
    pub selected: usize,
    pub entries: &'a [Entry<'a>],
    /// Show the help page instead of the tiles.
    pub help: bool,
}

impl<'a> View<'a> {
    pub fn new(entries: &'a [Entry<'a>]) -> Self {
        Self { lang: Lang::default(), theme: ThemeKind::default(), mode: Mode::Grid, selected: 0, entries, help: false }
    }
}

/// Position and size of the fixed parts. The frame and the bars keep the reference geometry at every canvas size;
/// the body takes what is left between them.
struct Metrics {
    w: i32,
    h: i32,
    body_x: i32,
    body_y: i32,
    body_w: i32,
    body_h: i32,
    foot_y: i32,
}

impl Metrics {
    fn new(w: i32, h: i32) -> Self {
        let w = w.max(1);
        let h = h.max(1);
        let foot_y = h - INSET - FOOT_H;
        let body_x = INSET;
        let body_y = CONTENT_TOP;
        let body_w = (w - 2 * INSET).max(1);
        let body_h = (foot_y - 2 - body_y).max(1);
        Self { w, h, body_x, body_y, body_w, body_h, foot_y }
    }

    fn footer_y(&self) -> i32 {
        self.foot_y
    }
}

/// Draws one screen. No-op-safe for any canvas size, any number of entries (0 included) and the fallback fonts.
pub fn draw(canvas: &mut Canvas, fonts: &Fonts, view: &View) {
    let m = Metrics::new(canvas.w, canvas.h);
    let theme = view.theme.theme();
    canvas.fill_rect(0, 0, m.w, m.h, theme.background);
    let mut p = Painter::new(canvas, fonts, theme);
    p.frame();
    if view.help {
        draw_help(&mut p, &m, view);
        return;
    }
    let subtitle = tr(
        view.lang,
        match view.mode {
            Mode::Grid => Str::ModeGrid,
            Mode::List => Str::ModeList,
        },
    );
    p.bar_counts(tr(view.lang, Str::Title), subtitle, view.lang.code(), counts(view.entries));
    match view.mode {
        Mode::Grid => draw_grid(&mut p, &m, view),
        Mode::List => draw_list(&mut p, &m, view),
    }
}

/// Largest first: rows, then the header bar, footer and content.
fn counts(entries: &[Entry]) -> [usize; 3] {
    let mut c = [0usize; 3];
    for e in entries {
        c[match e.state.health {
            Health::Ok => 0,
            Health::Warn => 1,
            Health::Down => 2,
        }] += 1;
    }
    c
}

/// The dashboard footer: every key that acts on the grid or the list, kept short enough to stay at full size
/// on 320x170. Help (H) is listed on the help page itself.
const FOOTER_HINTS: [(&str, Str); 6] = [
    ("←→↑↓", Str::HintMove),
    ("Enter", Str::HintView),
    ("K", Str::HintTest),
    ("E", Str::HintExternal),
    ("L", Str::HintMode),
    ("T", Str::HintTheme),
];

fn draw_grid(p: &mut Painter, m: &Metrics, view: &View) {
    p.footer(&FOOTER_HINTS, view.lang);
    if view.entries.is_empty() {
        draw_empty(p, m, view.lang);
        return;
    }
    let cols = 3i32;
    let rows = 2i32;
    let gap = 3;
    let tile_w = (m.body_w - (cols - 1) * gap) / cols;
    let tile_h = (m.body_h - (rows - 1) * gap) / rows;
    let selected = view.selected.min(view.entries.len() - 1);
    let page = selected / GRID_TILES;
    let first = page * GRID_TILES;
    for slot in 0..GRID_TILES {
        let i = first + slot;
        let col = (slot as i32) % cols;
        let row = (slot as i32) / cols;
        let x = m.body_x + col * (tile_w + gap);
        let y = m.body_y + row * (tile_h + gap);
        match view.entries.get(i) {
            Some(e) => draw_tile(p, x, y, tile_w, tile_h, e, i == selected),
            None => p.card(x, y, tile_w, tile_h, p.theme.border, p.theme.bar),
        }
    }
}

fn draw_tile(p: &mut Painter, x: i32, y: i32, w: i32, h: i32, e: &Entry, selected: bool) {
    let (border, fill) = if selected { (p.theme.primary, p.theme.surface) } else { (p.theme.border, p.theme.surface) };
    let bw = if selected { 2 } else { 1 };
    p.rect(x, y, w, h, border);
    p.rect(x + bw, y + bw, w - 2 * bw, h - 2 * bw, fill);

    let ix = x + bw;
    let iy = y + bw;
    let iw = w - 2 * bw;
    let ih = h - 2 * bw;
    let pad = ((h as f32 * 0.10).round() as i32).max(3);
    let bar_h = ((h as f32 * 0.070).round() as i32).max(2);
    let bar_w = (iw - 2 * pad).max(1);
    p.canvas.fill_rounded(ix + pad, iy + pad, bar_w, bar_h, p.theme.health(e.state.health));

    let name_px = ((h as f32 * 0.150).round() as u32).max(6);
    let main_px = ((h as f32 * 0.285).round() as u32).max(7);
    let detail_px = ((h as f32 * 0.120).round() as u32).max(5);
    let max_w = (iw - 2 * pad).max(1);
    let name_y = iy + pad + bar_h + ((h as f32 * 0.022).round() as i32);
    let name_lh = p.fonts.line_height(name_px, false);
    let detail_y = iy + ih - pad - p.fonts.line_height(detail_px, false);

    // Three separate bands: name on top, main number in the middle, detail at the bottom. The main number shrinks
    // (down to half its size) before being cut at a word boundary, so it never spills over the detail line.
    let gap = ((h as f32 * 0.018).round() as i32).max(1);
    let band_top = name_y + name_lh;
    let band_bottom = (detail_y - gap).max(band_top + 1);
    let band_h = (band_bottom - band_top).max(1);
    let main_min = ((main_px as f32 * 0.4).round() as u32).max(6);
    let (main, main_px) = fit_main(p.fonts, &e.state.main, main_px, main_min, max_w, band_h);
    let main_lh = p.fonts.line_height(main_px, true);
    let main_y = band_top + ((band_h - main_lh) / 2).max(0);

    let name = p.fonts.clip(e.name, name_px, false, max_w);
    p.text(&name, name_px, false, p.theme.dim, ix + pad, name_y, None);
    if main_lh <= band_h && !main.is_empty() {
        p.text(&main, main_px, true, p.theme.text, ix + pad, main_y, None);
    }
    let detail = p.fonts.clip(&e.state.detail, detail_px, false, max_w);
    p.text(&detail, detail_px, false, p.theme.dim, ix + pad, detail_y, None);
}

/// Fits the main value in `max_w` x `max_h`: start at `base_px`, try smaller sizes down to `min_px`, and only when
/// the smallest size still does not fit, cut at the last whole word (character clip as a last resort).
fn fit_main(fonts: &Fonts, text: &str, base_px: u32, min_px: u32, max_w: i32, max_h: i32) -> (String, u32) {
    let mut px = base_px.max(min_px);
    let fits = |px: u32| fonts.line_height(px, true) <= max_h && fonts.width(text, px, true) <= max_w;
    while px > min_px && !fits(px) {
        px -= 1;
    }
    if fits(px) {
        return (text.to_owned(), px);
    }
    // Height can still force a smaller size on very short tiles.
    while px > 4 && fonts.line_height(px, true) > max_h {
        px -= 1;
    }
    if fonts.width(text, px, true) <= max_w {
        (text.to_owned(), px)
    } else {
        (cut_at_word(fonts, text, px, true, max_w), px)
    }
}

/// Cuts `text` at the last whole word that fits `max_w`; if not even the first word fits, falls back to `clip`.
fn cut_at_word(fonts: &Fonts, text: &str, px: u32, bold: bool, max_w: i32) -> String {
    if fonts.width(text, px, bold) <= max_w {
        return text.to_owned();
    }
    let mut best = String::new();
    for word in text.split_whitespace() {
        let candidate = if best.is_empty() { word.to_owned() } else { format!("{best} {word}") };
        if fonts.width(&candidate, px, bold) <= max_w {
            best = candidate;
        } else {
            break;
        }
    }
    if best.is_empty() {
        fonts.clip(text, px, bold, max_w)
    } else {
        best
    }
}

fn draw_list(p: &mut Painter, m: &Metrics, view: &View) {
    p.footer(&FOOTER_HINTS, view.lang);
    if view.entries.is_empty() {
        draw_empty(p, m, view.lang);
        return;
    }
    let rows = LIST_ROWS as i32;
    let row_gap = 2;
    let row_h = ((m.body_h - (rows - 1) * row_gap) / rows).max(8);
    let selected = view.selected.min(view.entries.len() - 1);
    let first = if selected >= LIST_ROWS { selected + 1 - LIST_ROWS } else { 0 };
    let bar_w = ((m.body_w as f32 * 0.010).round() as i32).max(2);
    let pad = ((row_h as f32 * 0.12).round() as i32).max(2);
    for slot in 0..LIST_ROWS {
        let i = first + slot;
        let Some(e) = view.entries.get(i) else { break };
        let y = m.body_y + slot as i32 * (row_h + row_gap);
        let chosen = i == selected;
        let bw = if chosen { 2 } else { 1 };
        let border = if chosen { p.theme.primary } else { p.theme.border };
        let fill = p.theme.surface;
        p.rect(m.body_x, y, m.body_w, row_h, border);
        p.rect(m.body_x + bw, y + bw, m.body_w - 2 * bw, row_h - 2 * bw, fill);

        let bx = m.body_x + bw + pad;
        let by = y + bw + pad;
        let bh = (row_h - 2 * bw - 2 * pad).max(1);
        p.canvas.fill_rounded(bx, by, bar_w, bh, p.theme.health(e.state.health));

        let text_x = bx + bar_w + pad;
        let main_px = ((row_h as f32 * 0.56).round() as u32).max(5);
        let name_px = ((row_h as f32 * 0.50).round() as u32).max(5);
        let detail_px = ((row_h as f32 * 0.40).round() as u32).max(4);
        let main_w = p.fonts.width(&e.state.main, main_px, true).min((m.body_w as f32 * 0.34).round() as i32);
        let main_x = m.body_x + m.body_w - bw - pad - main_w;
        let main = p.fonts.clip(&e.state.main, main_px, true, (main_w + 1).max(1));
        let main_y = y + (row_h - p.fonts.line_height(main_px, true)) / 2;
        p.text(&main, main_px, true, p.theme.text, main_x, main_y, None);

        let text_w = (main_x - text_x - pad).max(1);
        let name = p.fonts.clip(e.name, name_px, false, text_w);
        let detail = p.fonts.clip(&e.state.detail, detail_px, false, text_w);
        p.text(&name, name_px, false, p.theme.text, text_x, y + bw + ((row_h as f32 * 0.04).round() as i32), None);
        let detail_y = (y + row_h - bw - detail_px as i32 - ((row_h as f32 * 0.04).round() as i32)).max(y + bw);
        p.text(&detail, detail_px, false, p.theme.dim, text_x, detail_y, None);
    }
}

fn draw_empty(p: &mut Painter, m: &Metrics, lang: Lang) {
    let px = ((m.h as f32 * 0.065).round() as u32).max(6);
    let text = tr(lang, Str::Empty);
    let tw = p.fonts.width(text, px, false);
    let lh = p.fonts.line_height(px, false);
    let x = m.body_x + (m.body_w - tw) / 2;
    let y = m.body_y + (m.body_h - lh) / 2;
    p.text(text, px, false, p.theme.dim, x, y, None);
}

fn draw_help(p: &mut Painter, m: &Metrics, view: &View) {
    p.bar_counts(tr(view.lang, Str::Title), tr(view.lang, Str::HelpTitle), view.lang.code(), counts(view.entries));
    p.footer(&[("T", Str::HintTheme), ("Esc", Str::HintBack)], view.lang);
    let body = tr(view.lang, Str::HelpBody);
    let max_w = (m.body_w - 8).max(1);
    let mut px = 9;
    let mut lines = p.fonts.wrap(body, px, false, max_w);
    while px > 5 {
        let lh = p.fonts.line_height(px, false);
        if lines.len() as i32 * lh <= m.body_h - 4 {
            break;
        }
        px -= 1;
        lines = p.fonts.wrap(body, px, false, max_w);
    }
    let lh = p.fonts.line_height(px, false);
    let mut y = m.body_y + 2;
    for line in &lines {
        if y + lh > m.footer_y() - 2 {
            break;
        }
        p.text(line, px, false, p.theme.dim, m.body_x + 4, y, None);
        y += lh;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{DARK, LIGHT};

    fn state(health: Health, main: &str, detail: &str) -> WidgetState {
        WidgetState { health, main: main.to_string(), detail: detail.to_string(), lines: Vec::new() }
    }

    /// Sample answers, no real address or credential.
    fn sample() -> Vec<WidgetState> {
        vec![
            state(Health::Ok, "12 ms", "HTTP 200"),
            state(Health::Ok, "42 %", "queries blocked"),
            state(Health::Warn, "88 %", "storage pool"),
            state(Health::Down, "down", "unreachable"),
            state(Health::Ok, "3 / 12", "containers up"),
            state(Health::Warn, "612 ms", "response time"),
            state(Health::Ok, "24 °C", "sensor living room"),
            state(Health::Down, "down", "curl: timeout"),
        ]
    }

    fn entries<'a>(names: &'a [&'a str], states: &'a [WidgetState]) -> Vec<Entry<'a>> {
        names.iter().zip(states).map(|(n, s)| Entry::new(n, s)).collect()
    }

    fn render(w: i32, h: i32, view: &View, fonts: &Fonts) -> Canvas {
        let mut c = Canvas::new(w, h, view.theme.theme().background);
        draw(&mut c, fonts, view);
        c
    }

    #[test]
    fn draws_grid_and_list_on_both_screens() {
        let states = sample();
        let names = ["nas", "pihole", "proxmox", "router", "docker", "adguard", "home", "backup"];
        let list = entries(&names, &states);
        let fonts = Fonts::fallback();
        for (w, h) in [(320, 170), (320, 240), (160, 85), (640, 340)] {
            for mode in [Mode::Grid, Mode::List] {
                for theme in [ThemeKind::Dark, ThemeKind::Light] {
                    for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                        for selected in [0, 2, 5, 7, 99] {
                            let view = View { lang, theme, mode, selected, entries: &list, help: false };
                            let c = render(w, h, &view, &fonts);
                            assert_eq!(c.w, w);
                            assert_eq!(c.h, h);
                            assert!(c.to_rgb565().len() == (w * h) as usize * 2);
                        }
                    }
                }
            }
            let help = View { help: true, ..View::new(&list) };
            assert!(render(w, h, &help, &fonts).get(0, 0).is_some());
        }
    }

    #[test]
    fn empty_and_short_lists_do_not_panic() {
        let fonts = Fonts::fallback();
        let none: Vec<Entry> = Vec::new();
        for mode in [Mode::Grid, Mode::List] {
            let view = View { mode, ..View::new(&none) };
            let c = render(320, 170, &view, &fonts);
            assert_eq!(c.get(0, 0), Some(DARK.background));
        }
        let states = sample();
        let names = ["one"];
        let one = entries(&names, &states);
        for mode in [Mode::Grid, Mode::List] {
            let view = View { mode, selected: 4, ..View::new(&one) };
            assert!(render(320, 240, &view, &fonts).get(0, 0).is_some());
        }
    }

    #[test]
    fn selection_changes_the_pixels() {
        let states = sample();
        let names = ["nas", "pihole", "proxmox", "router", "docker", "adguard"];
        let list = entries(&names, &states);
        let fonts = Fonts::fallback();
        for mode in [Mode::Grid, Mode::List] {
            let a = View { mode, selected: 0, ..View::new(&list) };
            let b = View { mode, selected: 1, ..View::new(&list) };
            let ca = render(320, 170, &a, &fonts);
            let cb = render(320, 170, &b, &fonts);
            assert_ne!(ca.to_rgb565(), cb.to_rgb565(), "{mode:?}");
        }
    }

    #[test]
    fn header_counts_health_colours_and_help_differs() {
        let states = sample();
        assert_eq!(counts(&entries(&["a", "b", "c", "d"], &states)), [2, 1, 1]);
        let names = ["nas", "pihole", "proxmox", "router", "docker", "adguard"];
        let list = entries(&names, &states);
        let fonts = Fonts::fallback();
        let view = View { mode: Mode::Grid, ..View::new(&list) };
        let c = render(320, 170, &view, &fonts);
        // the three health colours appear in the image (bars and header dots)
        let px: Vec<u32> = (0..170 * 320).map(|i| c.get(i % 320, i / 320).unwrap()).collect();
        for color in [DARK.ok, DARK.warn, DARK.down] {
            assert!(px.contains(&color), "missing {color:06x}");
        }
        let help_view = View { help: true, ..View::new(&list) };
        let ch = render(320, 170, &help_view, &fonts);
        assert_ne!(c.to_rgb565(), ch.to_rgb565());
    }

    #[test]
    fn themes_and_modes_differ() {
        let states = sample();
        let names = ["nas", "pihole", "proxmox", "router", "docker", "adguard"];
        let list = entries(&names, &states);
        let fonts = Fonts::fallback();
        let grid = View { mode: Mode::Grid, ..View::new(&list) };
        let rows = View { mode: Mode::List, ..View::new(&list) };
        let g = render(320, 170, &grid, &fonts);
        let l = render(320, 170, &rows, &fonts);
        assert_ne!(g.to_rgb565(), l.to_rgb565());
        let light_view = View { theme: ThemeKind::Light, ..View::new(&list) };
        let light = render(320, 170, &light_view, &fonts);
        assert_eq!(light.get(0, 0), Some(LIGHT.background));
        assert_ne!(g.to_rgb565(), light.to_rgb565());
    }

    /// FNV-1a 64 of the RGB565 framebuffer, for the non-regression hash.
    fn hash_rgb565(c: &Canvas) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in c.to_rgb565() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    #[test]
    fn footer_and_help_show_the_real_shortcuts() {
        let keys: Vec<&str> = FOOTER_HINTS.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, ["←→↑↓", "Enter", "K", "E", "L", "T"]);
        let labels: Vec<Str> = FOOTER_HINTS.iter().map(|(_, l)| *l).collect();
        assert_eq!(labels, [Str::HintMove, Str::HintView, Str::HintTest, Str::HintExternal, Str::HintMode, Str::HintTheme]);
        // the help lists every key, including the ; . , / keys printed under the arrows
        for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
            let help = tr(lang, Str::HelpBody);
            for token in ["←→↑↓", "F Z X C", "Enter", "K", "E", "L", "T", "H", "Esc"] {
                assert!(help.contains(token), "{lang:?}: {token:?} missing from {help}");
            }
        }
        // the help is drawn on both screens and in every language without panicking
        let states = sample();
        let names = ["nas", "pihole", "proxmox", "router", "docker", "adguard"];
        let list = entries(&names, &states);
        let fonts = Fonts::fallback();
        for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
            let view = View { lang, help: true, ..View::new(&list) };
            for (w, h) in [(320, 170), (320, 240)] {
                let c = render(w, h, &view, &fonts);
                assert_eq!(c.get(0, 0), Some(DARK.background));
            }
        }
    }

    #[test]
    fn footer_fits_at_a_readable_size_with_real_fonts() {
        for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
            let Ok(fonts) = Fonts::load(lang) else { return };
            for (w, h) in [(320, 170), (320, 240)] {
                let mut c = Canvas::new(w, h, 0);
                let p = Painter::new(&mut c, &fonts, &DARK);
                let px = p.footer_px(&FOOTER_HINTS, lang);
                assert!(px >= 7, "{lang:?} {w}x{h}: footer shrinks to {px}px");
                assert!(p.footer_width(&FOOTER_HINTS, lang, px) <= p.inner_w() - 12, "{lang:?} {w}x{h}");
            }
            // the help body keeps every line above the footer at a readable size
            for (w, h) in [(320, 170), (320, 240)] {
                let mut c = Canvas::new(w, h, 0);
                let p = Painter::new(&mut c, &fonts, &DARK);
                let m = Metrics::new(w, h);
                let body = tr(lang, Str::HelpBody);
                let max_w = (m.body_w - 8).max(1);
                let mut px = 9;
                let mut lines = p.fonts.wrap(body, px, false, max_w);
                while px > 5 {
                    let lh = p.fonts.line_height(px, false);
                    if lines.len() as i32 * lh <= m.body_h - 4 {
                        break;
                    }
                    px -= 1;
                    lines = p.fonts.wrap(body, px, false, max_w);
                }
                let lh = p.fonts.line_height(px, false);
                assert!(px >= 9, "{lang:?} {w}x{h}: help body shrinks to {px}px");
                assert!(m.body_y + 2 + lines.len() as i32 * lh <= m.footer_y() - 2, "{lang:?} {w}x{h}");
                assert!(lines.len() <= 7, "{lang:?} {w}x{h}: {} lines", lines.len());
                let joined = lines.join(" ");
                for token in ["←→↑↓", "F", "Z", "X", "K", "E", "L", "T", "Enter", "Esc"] {
                    assert!(joined.contains(token), "{lang:?} {w}x{h}: {token:?} in {joined}");
                }
            }
        }
    }

    /// Fixed sample (fallback fonts, so it is the same on every machine): 320x170, dark, French, selected 1.
    #[test]
    fn non_regression_hash() {
        let states = sample();
        let names = ["nas", "pihole", "proxmox", "router", "docker", "adguard"];
        let list = entries(&names, &states);
        let fonts = Fonts::fallback();
        let view = View { mode: Mode::Grid, selected: 1, ..View::new(&list) };
        let c = render(320, 170, &view, &fonts);
        let h = hash_rgb565(&c);
        assert_eq!(h, 0x016f_a9d8_f324_d1f5, "hash={h:#018x}");
        let tall = render(320, 240, &view, &fonts);
        let h240 = hash_rgb565(&tall);
        assert_eq!(h240, 0x185e_2fe8_bc75_10ad, "hash240={h240:#018x}");
    }

    #[test]
    fn main_value_shrinks_before_being_cut_at_a_word() {
        let f = Fonts::fallback();
        // wide enough for the full value once the font shrinks
        let (main, px) = fit_main(&f, "20.2 % blocked", 16, 8, 86, 30);
        assert_eq!(main, "20.2 % blocked");
        assert!((8..16).contains(&px));
        assert!(f.width(&main, px, true) <= 86);
        // still too wide at the smallest size: last whole word, never ellipsis
        let phrase = "a very long value that never fits anywhere";
        let (main, px) = fit_main(&f, phrase, 16, 8, 40, 30);
        assert!(!main.contains("..."));
        assert!(!main.is_empty() && phrase.starts_with(&main));
        assert!(f.width(&main, px, true) <= 40);
        // height shrinks the font even for a short word
        let (main, px) = fit_main(&f, "down", 16, 8, 86, 16);
        assert_eq!(main, "down");
        assert!(f.line_height(px, true) <= 16);
        // a single unbreakable token falls back to the character clip
        let (main, px) = fit_main(&f, "abcdefghijklmnopqrstuvwxyz", 16, 8, 40, 30);
        assert!(f.width(&main, px, true) <= 40);
    }
}
