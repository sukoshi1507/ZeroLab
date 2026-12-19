// SPDX-License-Identifier: MIT
//! The built-in screen while the dashboard is shown on the external 320x240 panel: a compact companion view.
//! It has a header with the green/yellow/red counts, the most severe tile (its name and value), the time of the last
//! update and the `E` reminder. The SPI bus is shared with the external panel, so the loop draws it at 10 Hz only and
//! the framebuffer writes only the rows that changed.

use std::time::{SystemTime, UNIX_EPOCH};

use zerolab_core::widget::{Health, WidgetState};
use zerolab_ui::tiles::{page_of, paginate};
use zerolab_ui::{tr, Fonts, Painter, Str};
use zerostack_platform::Canvas;

use crate::view::App;

/// How many tiles of each health colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    pub ok: usize,
    pub warn: usize,
    pub down: usize,
}

/// Counts the tiles per health colour.
pub fn counts(states: &[WidgetState]) -> Counts {
    let mut c = Counts::default();
    for state in states {
        match state.health {
            Health::Ok => c.ok += 1,
            Health::Warn => c.warn += 1,
            Health::Down => c.down += 1,
        }
    }
    c
}

fn rank(health: Health) -> u8 {
    match health {
        Health::Ok => 0,
        Health::Warn => 1,
        Health::Down => 2,
    }
}

/// The most severe tile (down before warning before ok); ties keep the first one.
#[cfg(test)]
pub fn most_severe(states: &[WidgetState]) -> Option<(usize, &WidgetState)> {
    let mut best: Option<(usize, &WidgetState)> = None;
    for (index, state) in states.iter().enumerate() {
        let better = best.is_none_or(|(_, current)| rank(state.health) > rank(current.health));
        if better {
            best = Some((index, state));
        }
    }
    best
}

/// The most severe tile among `indices` (down before warning before ok); ties keep the first in display order.
pub fn most_severe_in<'a>(states: &'a [WidgetState], indices: &[usize]) -> Option<(usize, &'a WidgetState)> {
    let mut best: Option<(usize, &WidgetState)> = None;
    for &index in indices {
        let Some(state) = states.get(index) else { continue };
        let better = best.is_none_or(|(_, current)| rank(state.health) > rank(current.health));
        if better {
            best = Some((index, state));
        }
    }
    best
}

/// `HH:MM:SS` in UTC from a wall-clock instant, or `--:--:--` when there is none.
pub fn clock_hms(time: Option<SystemTime>) -> String {
    match time.and_then(|t| t.duration_since(UNIX_EPOCH).ok()) {
        Some(elapsed) => {
            let s = elapsed.as_secs();
            format!("{:02}:{:02}:{:02}", (s / 3600) % 24, (s / 60) % 60, s % 60)
        }
        None => "--:--:--".to_string(),
    }
}

/// The six test bands (red, green, blue, yellow, magenta, white) shown while the first activation is asked about.
pub fn draw_mire(canvas: &mut Canvas) {
    const COLORS: [u32; 6] = [0xFF0000, 0x00FF00, 0x0000FF, 0xFFFF00, 0xFF00FF, 0xFFFFFF];
    let h = canvas.h.max(1);
    for (i, color) in COLORS.iter().enumerate() {
        let y0 = i as i32 * h / 6;
        let y1 = (i as i32 + 1) * h / 6;
        canvas.fill_rect(0, y0, canvas.w, y1 - y0, *color);
    }
}

/// Title-bar subtitle of the companion: the selected page's name when it has one, and `N/M` whenever there is more
/// than one page (the same page model as the external 320x240 dashboard).
fn page_subtitle(page: Option<&zerolab_ui::tiles::Page>, current: usize, total: usize) -> String {
    match (page.and_then(|p| p.name.as_deref()), total > 1) {
        (Some(name), true) => format!("{name} {}/{}", current + 1, total),
        (Some(name), false) => name.to_string(),
        (None, true) => format!("{}/{}", current + 1, total),
        (None, false) => String::new(),
    }
}

/// Draws the companion view: family frame, title bar with health counts and language key, the most severe tile
/// as a surface card and a footer with the last update time and the `E` reminder.
pub fn draw(canvas: &mut Canvas, fonts: &Fonts, app: &App, names: &[String], states: &[WidgetState], last_update: Option<SystemTime>) {
    let t = app.theme.theme();
    let (w, h) = (canvas.w.max(1), canvas.h.max(1));
    canvas.fill_rect(0, 0, w, h, t.background);
    let mut p = Painter::new(canvas, fonts, t);
    p.frame();

    // Only tiles that have a name count, like the dashboard entries.
    let count = names.len().min(states.len());
    let c = counts(&states[..count]);
    // Same pagination as the external 320x240 dashboard (and its current mode): the companion shows the selected
    // tile's page, its name and `N/M`, and the most severe tile of that page.
    let page_names: Vec<Option<&str>> =
        (0..count).map(|i| app.configs.get(i).and_then(|c| c.as_ref()).and_then(|c| c.page_name())).collect();
    let pages = paginate(&page_names, app.mode, app.h);
    let selected = app.selected_index(count);
    let current_page = selected.and_then(|index| page_of(&pages, index)).unwrap_or(0);
    let page = pages.get(current_page);
    let subtitle = page_subtitle(page, current_page, pages.len());
    p.bar_counts(tr(app.lang, Str::Title), &subtitle, app.lang.code(), [c.ok, c.warn, c.down]);

    let (content_x, content_y, content_w, content_h) = p.body();
    let severe = page.and_then(|page| most_severe_in(&states[..count], &page.indices));
    let border = severe.map_or(p.theme.border, |(_, state)| p.theme.health(state.health));
    let lw = 2;
    p.rect(content_x, content_y, content_w, content_h, border);
    p.rect(content_x + lw, content_y + lw, content_w - 2 * lw, content_h - 2 * lw, p.theme.surface);
    let pad = ((content_h as f32 * 0.10).round() as i32).max(3);
    let inner_x = content_x + lw + pad;
    let inner_w = (content_w - 2 * lw - 2 * pad).max(1);
    let inner_y = content_y + lw + pad;
    let inner_h = (content_h - 2 * lw - 2 * pad).max(1);
    match severe {
        Some((index, state)) => {
            let name_px = ((inner_h as f32 * 0.18).round() as u32).max(6);
            let main_px = ((inner_h as f32 * 0.34).round() as u32).max(8);
            let detail_px = ((inner_h as f32 * 0.14).round() as u32).max(5);
            let name = names.get(index).map(String::as_str).unwrap_or(tr(app.lang, Str::CompanionService));
            let name_lh = p.fonts.line_height(name_px, false);
            let state_label = match state.health {
                Health::Ok => tr(app.lang, Str::StateOk),
                Health::Warn => tr(app.lang, Str::StateWarn),
                Health::Down => tr(app.lang, Str::StateDown),
            };
            let state_w = p.fonts.width(state_label, name_px, true);
            let name_max = (inner_w - state_w - pad).max(1);
            let name = p.fonts.clip(name, name_px, false, name_max);
            p.text(&name, name_px, false, p.theme.dim, inner_x, inner_y, None);
            p.text_right(state_label, name_px, true, p.theme.health(state.health), inner_x + inner_w, inner_y);

            let detail_lh = p.fonts.line_height(detail_px, false);
            let detail_y = inner_y + inner_h - detail_lh;
            let band_top = inner_y + name_lh;
            let band_h = (detail_y - band_top).max(1);
            let mut px = main_px;
            while px > 6 && (p.fonts.width(&state.main, px, true) > inner_w || p.fonts.line_height(px, true) > band_h) {
                px -= 1;
            }
            let main = p.fonts.clip(&state.main, px, true, inner_w);
            let main_lh = p.fonts.line_height(px, true);
            let main_y = band_top + ((band_h - main_lh) / 2).max(0);
            p.text(&main, px, true, p.theme.text, inner_x, main_y, None);

            let detail = p.fonts.clip(&state.detail, detail_px, false, inner_w);
            p.text(&detail, detail_px, false, p.theme.dim, inner_x, detail_y, None);
        }
        None => {
            let px = ((inner_h as f32 * 0.18).round() as u32).max(6);
            let text = tr(app.lang, Str::Empty);
            p.text_centered(text, px, false, p.theme.dim, inner_x, inner_y, inner_w, inner_h);
        }
    }

    // Footer: last update on the left, `E` reminder on the right.
    let label = format!("{} {}", tr(app.lang, Str::CompanionUpdate), clock_hms(last_update));
    p.footer_split(&label, &[("E", Str::HintBack)], app.lang);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::time::Duration;
    use zerolab_ui::{Lang, Mode, ThemeKind};

    fn state(health: Health, main: &str) -> WidgetState {
        WidgetState { health, main: main.into(), detail: "detail".into(), lines: Vec::new() }
    }

    fn sample() -> (Vec<String>, Vec<WidgetState>) {
        let names = ["NAS", "Pi-hole", "Proxmox", "Routeur"].iter().map(|n| n.to_string()).collect();
        let states = vec![state(Health::Ok, "12 ms"), state(Health::Warn, "88 %"), state(Health::Down, "down"), state(Health::Ok, "3/12")];
        (names, states)
    }

    #[test]
    fn counts_and_most_severe_follow_health() {
        let (_, states) = sample();
        let c = counts(&states);
        assert_eq!((c.ok, c.warn, c.down), (2, 1, 1));
        let (index, worst) = most_severe(&states).unwrap();
        assert_eq!((index, worst.health), (2, Health::Down));
        // ties keep the first
        let tie = vec![state(Health::Warn, "a"), state(Health::Warn, "b")];
        assert_eq!(most_severe(&tie).unwrap().0, 0);
        assert!(most_severe(&[]).is_none());
    }

    #[test]
    fn clock_formats_hms_and_none() {
        assert_eq!(clock_hms(None), "--:--:--");
        let t = UNIX_EPOCH + Duration::from_secs(3_723); // 01:02:03
        assert_eq!(clock_hms(Some(t)), "01:02:03");
    }

    #[test]
    fn companion_draws_the_colours_and_changes_with_the_worst_tile() {
        let (names, mut states) = sample();
        let app = App::new(Lang::Fr, ThemeKind::Dark, Mode::Grid, 170, vec![None; states.len()]);
        let fonts = Fonts::fallback();
        let at = Some(UNIX_EPOCH + Duration::from_secs(3_723));
        let mut c = Canvas::new(320, 170, 0);
        draw(&mut c, &fonts, &app, &names, &states, at);
        let px: Vec<u32> = (0..170).flat_map(|y| (0..320).map(move |x| (x, y))).filter_map(|(x, y)| c.get(x, y)).collect();
        let theme = ThemeKind::Dark.theme();
        for color in [theme.ok, theme.warn, theme.down] {
            assert!(px.contains(&color), "missing {color:06x}");
        }
        let colors: HashSet<u32> = px.iter().copied().collect();
        assert!(colors.len() > 4);
        let before = c.to_rgb565();
        // index 2 was the only down tile: making it ok leaves the warning tile (index 1) as the worst, and the frame
        // colour changes from red to yellow even with the placeholder font that draws no glyphs
        states[2].health = Health::Ok;
        assert_eq!(most_severe(&states).unwrap().0, 1);
        draw(&mut c, &fonts, &app, &names, &states, at);
        let after = c.to_rgb565();
        assert_ne!(before, after, "the companion follows the worst tile");
        // no tiles still draws
        let mut empty = Canvas::new(320, 170, 0);
        draw(&mut empty, &fonts, &app, &[], &[], None);
        assert!(empty.to_rgb565().iter().any(|b| *b != 0));
    }

    #[test]
    fn companion_page_subtitle_and_worst_tile_follow_the_external_pagination() {
        let page_named = zerolab_ui::tiles::Page { name: Some("Réseau".into()), indices: vec![0] };
        let page_plain = zerolab_ui::tiles::Page { name: None, indices: vec![0] };
        assert_eq!(page_subtitle(None, 0, 1), "");
        assert_eq!(page_subtitle(Some(&page_named), 0, 1), "Réseau");
        assert_eq!(page_subtitle(None, 1, 3), "2/3");
        assert_eq!(page_subtitle(Some(&page_named), 2, 3), "Réseau 3/3");
        assert_eq!(page_subtitle(Some(&page_plain), 0, 2), "1/2");

        // 14 tiles: the external grid pages are 9 + 5 (320x240), so the companion shows the page of the selected
        // global tile's most severe entry, not the worst of the whole dashboard.
        let names: Vec<String> = (0..14).map(|i| format!("w{i}")).collect();
        let mut states = vec![state(Health::Ok, "1"); 14];
        states[0] = state(Health::Down, "first page");
        states[10] = state(Health::Warn, "second page");
        let mut app = App::new(Lang::En, ThemeKind::Dark, Mode::Grid, 240, vec![None; 14]);
        let fonts = Fonts::fallback();
        let at = Some(UNIX_EPOCH + Duration::from_secs(3_723));
        let mut first = Canvas::new(320, 170, 0);
        draw(&mut first, &fonts, &app, &names, &states, at);
        app.selected = 12; // second page (indices 9..13)
        let mut second = Canvas::new(320, 170, 0);
        draw(&mut second, &fonts, &app, &names, &states, at);
        assert_ne!(first.to_rgb565(), second.to_rgb565(), "the companion follows the selected page");
        // Selected index 12 lies on page 2; only that page's warning tile is shown (not the first-page down tile).
        let pages = paginate(&names.iter().map(|_| None).collect::<Vec<_>>(), app.mode, app.h);
        assert_eq!(pages.iter().map(|p| p.len()).collect::<Vec<_>>(), [9, 5]);
        let selected_page = page_of(&pages, app.selected_index(14).unwrap()).unwrap();
        assert_eq!(selected_page, 1);
        let (worst_index, worst) = most_severe_in(&states[..14], &pages[selected_page].indices).unwrap();
        assert_eq!((worst_index, worst.health), (10, Health::Warn));
    }

    #[test]
    fn the_mire_has_six_bands() {
        let mut c = Canvas::new(320, 240, 0);
        draw_mire(&mut c);
        let mut bands = Vec::new();
        for y in 0..240 {
            let col = c.get(0, y).unwrap();
            if bands.last() != Some(&col) {
                bands.push(col);
            }
        }
        assert_eq!(bands.len(), 6);
    }
}
