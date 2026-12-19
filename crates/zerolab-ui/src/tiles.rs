// SPDX-License-Identifier: MIT
//! The home screen: the family frame, a title bar with the health counts and the language key, either a 3-column
//! paginated grid of tiles or a paginated list, a footer of key caps and a help page. The frame and the bars keep the
//! reference thickness on both the 320x170 built-in screen and the 320x240 external panel; only the body grows, so
//! the external panel fits a 3x3 grid (9 tiles) while the built-in screen fits 3x2 (6 tiles).

use crate::font::Fonts;
use crate::i18n::{tr, Lang, Str};
use crate::painter::Painter;
use crate::style::{ThemeKind, CONTENT_TOP, FOOT_H, INSET};
use zerolab_core::widget::{Health, WidgetState};
use zerostack_platform::Canvas;

/// Tiles on a grid page at the reference 320x170 size (3 columns x 2 rows); taller screens add rows.
pub const GRID_TILES: usize = 6;
/// Rows on a list page at the reference 320x170 size; taller screens add rows.
pub const LIST_ROWS: usize = 7;
/// Width of the CardputerZero panels the app is laid out for (both screens are 320 wide).
const PANEL_W: i32 = 320;

/// One tile of the dashboard: the widget's name, its latest state and the optional named page it belongs to.
pub struct Entry<'a> {
    pub name: &'a str,
    pub state: &'a WidgetState,
    pub page: Option<&'a str>,
}

impl<'a> Entry<'a> {
    pub fn new(name: &'a str, state: &'a WidgetState) -> Self {
        Self { name, state, page: None }
    }

    /// A tile assigned to a named page (blank names are ignored).
    pub fn named(name: &'a str, state: &'a WidgetState, page: &'a str) -> Self {
        Self::new(name, state).with_page(Some(page))
    }

    pub fn with_page(mut self, page: Option<&'a str>) -> Self {
        self.page = page.map(str::trim).filter(|name| !name.is_empty());
        self
    }
}

/// One displayed page: its optional name and the global indices of its entries, in display order.
///
/// Named pages come first in order of first appearance (widgets sharing a name are grouped together, even when
/// separated in `config.json`). Widgets without a page are collected afterwards into automatic pages filled in
/// configuration order. A named page larger than one screen is split into consecutive pages keeping the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub name: Option<String>,
    pub indices: Vec<usize>,
}

impl Page {
    pub fn len(&self) -> usize {
        self.indices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }
}

/// Grid rows derived from the actual tile layout: add a row while a tile stays at least half as tall as wide.
fn grid_rows(body_w: i32, body_h: i32) -> i32 {
    const COLS: i32 = 3;
    const GAP: i32 = 3;
    let tile_w = ((body_w - (COLS - 1) * GAP) / COLS).max(1);
    let mut rows = 1;
    while rows < 12 {
        let candidate = rows + 1;
        let tile_h = (body_h - (candidate - 1) * GAP) / candidate;
        if tile_h <= 0 || tile_h * 2 < tile_w {
            break;
        }
        rows = candidate;
    }
    rows
}

/// List rows derived from the row geometry: add rows while a row keeps at least one twentieth of the body width
/// (at 320x170 this gives exactly the historical 7 rows; the 320x240 panel gets 11).
fn list_rows(body_w: i32, body_h: i32) -> i32 {
    const ROW_GAP: i32 = 2;
    let min_row_h = (body_w / 20).max(8);
    let mut rows = 1;
    while rows < 32 {
        let candidate = rows + 1;
        let row_h = (body_h - (candidate - 1) * ROW_GAP) / candidate;
        if row_h < min_row_h {
            break;
        }
        rows = candidate;
    }
    rows
}

/// How many tiles or rows fit on one page for a screen of height `h` (panel width 320).
pub fn page_capacity(mode: Mode, h: i32) -> usize {
    page_capacity_on(mode, PANEL_W, h)
}

/// How many tiles or rows fit on one page for an arbitrary canvas size.
pub fn page_capacity_on(mode: Mode, w: i32, h: i32) -> usize {
    let m = Metrics::new(w, h);
    let capacity = match mode {
        Mode::Grid => 3 * grid_rows(m.body_w, m.body_h),
        Mode::List => list_rows(m.body_w, m.body_h),
    };
    (capacity.max(1)) as usize
}

/// Splits entries into pages using the capacity of a 320-wide screen of height `h`.
pub fn paginate(page_names: &[Option<&str>], mode: Mode, h: i32) -> Vec<Page> {
    paginate_with_capacity(page_names, page_capacity(mode, h))
}

/// Splits entries into pages with an explicit page capacity.
pub fn paginate_with_capacity(page_names: &[Option<&str>], capacity: usize) -> Vec<Page> {
    let capacity = capacity.max(1);
    let mut named: Vec<(String, Vec<usize>)> = Vec::new();
    let mut automatic: Vec<usize> = Vec::new();
    for (index, raw) in page_names.iter().enumerate() {
        match raw.map(str::trim).filter(|name| !name.is_empty()) {
            Some(name) => {
                if let Some((_, indices)) = named.iter_mut().find(|(existing, _)| existing == name) {
                    indices.push(index);
                } else {
                    named.push((name.to_string(), vec![index]));
                }
            }
            None => automatic.push(index),
        }
    }
    let mut pages = Vec::new();
    for (name, indices) in named {
        for chunk in indices.chunks(capacity) {
            pages.push(Page { name: Some(name.clone()), indices: chunk.to_vec() });
        }
    }
    for chunk in automatic.chunks(capacity) {
        pages.push(Page { name: None, indices: chunk.to_vec() });
    }
    pages
}

/// The index of the page holding the entry with global index `index`.
pub fn page_of(pages: &[Page], index: usize) -> Option<usize> {
    pages.iter().position(|page| page.indices.contains(&index))
}

pub fn page_names<'a>(entries: &'a [Entry<'a>]) -> Vec<Option<&'a str>> {
    entries.iter().map(|entry| entry.page).collect()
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
    let page_names = page_names(view.entries);
    let pages = paginate_with_capacity(&page_names, page_capacity_on(view.mode, m.w, m.h));
    let selected = if view.entries.is_empty() { 0 } else { view.selected.min(view.entries.len() - 1) };
    let current_page = page_of(&pages, selected).unwrap_or(0);
    let page_name = pages.get(current_page).and_then(|page| page.name.as_deref());
    let subtitle = page_subtitle(
        p.fonts,
        view.lang,
        view.mode,
        page_name,
        current_page,
        pages.len(),
        subtitle_avail(&m, p.fonts, view.lang, view.entries),
    );
    p.bar_counts(tr(view.lang, Str::Title), &subtitle, view.lang.code(), counts(view.entries));
    match view.mode {
        Mode::Grid => draw_grid(&mut p, &m, view, &pages, selected),
        Mode::List => draw_list(&mut p, &m, view, &pages, selected),
    }
}

/// Available width for the title-bar subtitle between the title and the health counts.
fn subtitle_avail(m: &Metrics, fonts: &Fonts, lang: Lang, entries: &[Entry]) -> i32 {
    let code = lang.code().to_uppercase();
    let kw = fonts.width("F2", 9, false) + 8;
    let lang_x = m.w - INSET - 6 - kw - 3 - fonts.width(&code, 9, false);
    let c = counts(entries);
    let mut counts_w = 0;
    for (i, n) in c.iter().enumerate() {
        if i > 0 {
            counts_w += 7;
        }
        counts_w += 6 + 2 + fonts.width(&n.to_string(), 9, true);
    }
    let right = lang_x - 8 - counts_w - 6;
    let sx = m.body_x + 22 + fonts.width(tr(lang, Str::Title), 12, true) + 8;
    (right - sx).max(0)
}

/// Title-bar subtitle: mode, optional page name when it fits (otherwise the name replaces the mode), and `N/M` when
/// the dashboard has more than one page. With a single unnamed page it is exactly the mode label, as before.
fn page_subtitle(fonts: &Fonts, lang: Lang, mode: Mode, name: Option<&str>, current: usize, total: usize, avail: i32) -> String {
    let mode_text = tr(
        lang,
        match mode {
            Mode::Grid => Str::ModeGrid,
            Mode::List => Str::ModeList,
        },
    );
    let indicator = (total > 1).then(|| format!("{}/{}", current + 1, total));
    let name = name.map(str::trim).filter(|name| !name.is_empty());
    let fits = |text: &str| fonts.width(text, 10, false) <= avail;
    // `Fonts::clip` can still be wider than `max_w` when even "..." does not fit; never return an overflowing string.
    let clip = |text: &str, max_w: i32| {
        if max_w <= 0 {
            return String::new();
        }
        let clipped = fonts.clip(text, 10, false, max_w);
        if fonts.width(&clipped, 10, false) <= max_w {
            clipped
        } else {
            String::new()
        }
    };
    match (name, indicator) {
        (None, None) => mode_text.to_string(),
        (None, Some(ind)) => {
            let text = format!("{mode_text} {ind}");
            if fits(&text) {
                return text;
            }
            // Even on a very narrow canvas the `N/M` indicator stays visible when there is room for it.
            let suffix = format!(" {ind}");
            let suffix_w = fonts.width(&suffix, 10, false);
            if suffix_w < avail {
                format!("{}{suffix}", clip(mode_text, avail - suffix_w))
            } else {
                clip(&text, avail)
            }
        }
        (Some(name), None) => {
            let both = format!("{mode_text} · {name}");
            if fits(&both) {
                both
            } else {
                clip(name, avail)
            }
        }
        (Some(name), Some(ind)) => {
            let both = format!("{mode_text} · {name} {ind}");
            if fits(&both) {
                return both;
            }
            // Too long: the page name replaces the mode, and the indicator always stays visible.
            let suffix = format!(" {ind}");
            let suffix_w = fonts.width(&suffix, 10, false);
            if suffix_w < avail {
                format!("{}{suffix}", clip(name, avail - suffix_w))
            } else {
                clip(&both, avail)
            }
        }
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

/// The dashboard footer on a single page: every key that acts on the grid or the list, kept short enough to stay at
/// full size on 320x170. Help (H) is listed on the help page itself.
const FOOTER_HINTS: [(&str, Str); 6] = [
    ("←→↑↓", Str::HintMove),
    ("Enter", Str::HintView),
    ("K", Str::HintTest),
    ("E", Str::HintExternal),
    ("L", Str::HintMode),
    ("T", Str::HintTheme),
];

/// The multi-page footer: page navigation (Tab, 1-9) plus the mode/theme keys, kept to five hints so it stays
/// readable at 320x170 in every language. The help page lists every key.
const PAGED_FOOTER_HINTS: [(&str, Str); 5] =
    [("←→↑↓", Str::HintMove), ("Tab", Str::HintPage), ("1-9", Str::HintPages), ("L", Str::HintMode), ("T", Str::HintTheme)];

fn footer_hints(paged: bool) -> &'static [(&'static str, Str)] {
    if paged {
        &PAGED_FOOTER_HINTS
    } else {
        &FOOTER_HINTS
    }
}

fn draw_grid(p: &mut Painter, m: &Metrics, view: &View, pages: &[Page], selected: usize) {
    p.footer(footer_hints(pages.len() > 1), view.lang);
    if view.entries.is_empty() {
        draw_empty(p, m, view.lang);
        return;
    }
    let cols = 3i32;
    let rows = grid_rows(m.body_w, m.body_h);
    let gap = 3;
    let tile_w = (m.body_w - (cols - 1) * gap) / cols;
    let tile_h = (m.body_h - (rows - 1) * gap) / rows;
    let slots = (cols * rows) as usize;
    let current = page_of(pages, selected).unwrap_or(0);
    let page = &pages[current];
    for slot in 0..slots {
        let col = (slot as i32) % cols;
        let row = (slot as i32) / cols;
        let x = m.body_x + col * (tile_w + gap);
        let y = m.body_y + row * (tile_h + gap);
        match page.indices.get(slot).and_then(|&i| view.entries.get(i).map(|e| (i, e))) {
            Some((i, e)) => draw_tile(p, x, y, tile_w, tile_h, e, i == selected),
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

fn draw_list(p: &mut Painter, m: &Metrics, view: &View, pages: &[Page], selected: usize) {
    p.footer(footer_hints(pages.len() > 1), view.lang);
    if view.entries.is_empty() {
        draw_empty(p, m, view.lang);
        return;
    }
    let rows = list_rows(m.body_w, m.body_h);
    let row_gap = 2;
    let row_h = ((m.body_h - (rows - 1) * row_gap) / rows).max(8);
    let bar_w = ((m.body_w as f32 * 0.010).round() as i32).max(2);
    let pad = ((row_h as f32 * 0.12).round() as i32).max(2);
    let current = page_of(pages, selected).unwrap_or(0);
    let page = &pages[current];
    for slot in 0..rows as usize {
        let Some(&i) = page.indices.get(slot) else { break };
        let Some(e) = view.entries.get(i) else { continue };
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
        let paged_keys: Vec<&str> = PAGED_FOOTER_HINTS.iter().map(|(k, _)| *k).collect();
        assert_eq!(paged_keys, ["←→↑↓", "Tab", "1-9", "L", "T"]);
        let paged_labels: Vec<Str> = PAGED_FOOTER_HINTS.iter().map(|(_, l)| *l).collect();
        assert_eq!(paged_labels, [Str::HintMove, Str::HintPage, Str::HintPages, Str::HintMode, Str::HintTheme]);
        // the help lists every key, including the ; . , / keys printed under the arrows
        for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
            let help = tr(lang, Str::HelpBody);
            for token in ["←→↑↓", "F Z X C", "Enter", "K", "E", "L", "T", "H", "Esc", "Tab", "1-9", ","] {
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
                let px = p.footer_px(&PAGED_FOOTER_HINTS, lang);
                assert!(px >= 7, "{lang:?} {w}x{h}: paged footer shrinks to {px}px");
                assert!(p.footer_width(&PAGED_FOOTER_HINTS, lang, px) <= p.inner_w() - 12, "{lang:?} {w}x{h}");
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
                for token in ["←→↑↓", "F", "Z", "X", "K", "E", "L", "T", "Enter", "Esc", "Tab", "1-9", ","] {
                    assert!(joined.contains(token), "{lang:?} {w}x{h}: {token:?} in {joined}");
                }
            }
        }
    }

    #[test]
    fn page_capacities_follow_the_actual_layout() {
        // 3 columns x 2 rows on the built-in 320x170 screen, 3x3 on the external 320x240 panel.
        assert_eq!(page_capacity(Mode::Grid, 170), 6);
        assert_eq!(page_capacity(Mode::Grid, 240), 9);
        // 7 list rows at 170 and more at 240, derived from the same body geometry.
        assert_eq!(page_capacity(Mode::List, 170), 7);
        assert!(page_capacity(Mode::List, 240) > 7);
        assert_eq!(page_capacity_on(Mode::Grid, 320, 1), 3, "at least one row on tiny screens");
        assert_eq!(page_capacity_on(Mode::List, 1, 1), 1);
    }

    #[test]
    fn paginate_partitions_tiles_into_full_pages_and_a_remainder() {
        for (count, expected) in [(0usize, vec![]), (1, vec![1]), (6, vec![6]), (7, vec![6, 1]), (13, vec![6, 6, 1]), (14, vec![6, 6, 2])] {
            let names = vec![None; count];
            let pages = paginate(&names, Mode::Grid, 170);
            assert_eq!(pages.iter().map(Page::len).collect::<Vec<_>>(), expected, "{count} tiles");
            let flat: Vec<usize> = pages.iter().flat_map(|p| p.indices.iter().copied()).collect();
            assert_eq!(flat, (0..count).collect::<Vec<_>>(), "{count} tiles keep config order");
            assert!(pages.iter().all(|p| p.name.is_none()), "{count} unnamed");
            for (index, _) in names.iter().enumerate() {
                let page = page_of(&pages, index).expect("every entry belongs to a page");
                assert!(pages[page].indices.contains(&index));
            }
        }
        // The taller external panel fits 9 tiles per page (14 -> 9 + 5).
        let pages = paginate(&vec![None; 14], Mode::Grid, 240);
        assert_eq!(pages.iter().map(Page::len).collect::<Vec<_>>(), [9, 5]);
        // List pages: 7 rows at 170 (14 -> 7 + 7), more on 240 (14 -> 11 + 3).
        let list170 = paginate(&vec![None; 14], Mode::List, 170);
        assert_eq!(list170.iter().map(Page::len).collect::<Vec<_>>(), [7, 7]);
        let cap240 = page_capacity(Mode::List, 240);
        let list240 = paginate(&vec![None; 14], Mode::List, 240);
        assert_eq!(list240.iter().map(Page::len).collect::<Vec<_>>(), [cap240.min(14), 14 - cap240.min(14)]);
        assert!(paginate(&[], Mode::Grid, 170).is_empty());
        assert_eq!(page_of(&[], 0), None);
    }

    #[test]
    fn named_pages_group_by_first_appearance_before_automatic_pages() {
        let names = [Some("B"), None, Some("A"), Some("B"), None, Some("A"), None, None];
        let pages = paginate_with_capacity(&names, 3);
        assert_eq!(
            pages,
            [
                Page { name: Some("B".into()), indices: vec![0, 3] },
                Page { name: Some("A".into()), indices: vec![2, 5] },
                Page { name: None, indices: vec![1, 4, 6] },
                Page { name: None, indices: vec![7] },
            ]
        );
        // Whitespace-only names are automatic; names are trimmed before grouping.
        let trimmed = [Some("  Maison "), None, Some("Maison"), Some("   ")];
        let pages = paginate_with_capacity(&trimmed, 6);
        assert_eq!(pages, [Page { name: Some("Maison".into()), indices: vec![0, 2] }, Page { name: None, indices: vec![1, 3] },]);
        // A named page larger than the screen is split, keeping its name on every chunk.
        let big = vec![Some("Réseau"); 5];
        let pages = paginate_with_capacity(&big, 2);
        assert_eq!(pages.iter().map(|p| p.name.as_deref()).collect::<Vec<_>>(), [Some("Réseau"), Some("Réseau"), Some("Réseau")]);
        assert_eq!(pages.iter().map(Page::len).collect::<Vec<_>>(), [2, 2, 1]);
        // Entry::named / with_page trim and ignore blank names.
        let states = sample();
        let e = Entry::named("x", &states[0], "  ");
        assert_eq!(e.page, None);
        let e = Entry::named("x", &states[0], " Réseau ");
        assert_eq!(e.page, Some("Réseau"));
        // Mixed named + automatic on the 320x170 layout (capacity 6).
        let mixed = [Some("Réseau"), None, Some("Maison"), None, Some("Réseau"), None, Some("Maison"), None];
        let pages = paginate(&mixed, Mode::Grid, 170);
        assert_eq!(
            pages,
            [
                Page { name: Some("Réseau".into()), indices: vec![0, 4] },
                Page { name: Some("Maison".into()), indices: vec![2, 6] },
                Page { name: None, indices: vec![1, 3, 5, 7] },
            ]
        );
    }

    #[test]
    fn title_subtitle_shows_mode_page_name_and_indicator_without_overflow() {
        let f = Fonts::fallback();
        let avail = 120;
        // Single unnamed page: exactly the historical mode label.
        assert_eq!(page_subtitle(&f, Lang::Fr, Mode::Grid, None, 0, 1, avail), "Grille");
        assert_eq!(page_subtitle(&f, Lang::En, Mode::List, None, 0, 1, avail), "List");
        // More than one page: mode + N/M.
        let multi = page_subtitle(&f, Lang::En, Mode::Grid, None, 1, 3, avail);
        assert!(multi.contains("Grid") && multi.ends_with("2/3"), "{multi:?}");
        // Named page: mode and name together when they fit.
        let named = page_subtitle(&f, Lang::En, Mode::Grid, Some("Maison"), 0, 1, avail);
        assert!(named.contains("Grid") && named.contains("Maison"), "{named:?}");
        // With an indicator too: indicator always survives, long names replace the mode.
        let full = page_subtitle(&f, Lang::En, Mode::Grid, Some("Maison"), 0, 2, avail);
        assert!(full.ends_with("1/2"), "{full:?}");
        assert!(f.width(&full, 10, false) <= avail, "{full:?}");
        let short = page_subtitle(&f, Lang::En, Mode::Grid, Some("Lab"), 0, 2, avail);
        assert!(short.contains("Grid") && short.contains("Lab") && short.ends_with("1/2"), "{short:?}");
        let narrow = page_subtitle(&f, Lang::En, Mode::Grid, Some("A very long page name indeed"), 2, 5, 60);
        assert!(narrow.ends_with("3/5"), "{narrow:?}");
        assert!(f.width(&narrow, 10, false) <= 60, "{narrow:?}");
        // Unnamed, narrower than the indicator: the mode is clipped before the indicator.
        let tight = page_subtitle(&f, Lang::En, Mode::Grid, None, 2, 5, 40);
        assert!(tight.ends_with("3/5"), "{tight:?}");
        assert!(f.width(&tight, 10, false) <= 40, "{tight:?}");
        // Pathologically narrow: nothing overflows the title bar.
        for avail in [1, 5, 10, 25] {
            for name in [None, Some("A very long page name indeed")] {
                let text = page_subtitle(&f, Lang::En, Mode::Grid, name, 2, 5, avail);
                assert!(f.width(&text, 10, false) <= avail, "{avail} {name:?}: {text:?}");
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
        // The 320x240 panel now uses its third derived grid row (9 tiles per page), so its historical hash
        // necessarily changed; it stays pinned to catch any further unintended visual drift.
        let tall = render(320, 240, &view, &fonts);
        let h240 = hash_rgb565(&tall);
        assert_eq!(h240, 0x4334_9cf9_8e17_bb11, "hash240={h240:#018x}");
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
