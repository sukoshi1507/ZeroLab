// SPDX-License-Identifier: MIT
//! Text rendering with the system Noto Sans CJK (Regular and Medium/Bold, like the C++ version): Latin, accents,
//! Japanese and Chinese from one family. The files are memory-mapped, glyphs are outlined on demand by ab_glyph
//! and cached. When no font file is installed (tests, a machine without fonts-noto-cjk) [`Fonts::fallback`] gives
//! approximate metrics and draws nothing, so every screen still runs without panicking.

use crate::i18n::Lang;
use ab_glyph::{point, Font, FontRef, PxScale, ScaleFont};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use zerostack_platform::Canvas;
use zerostack_platform::Rgb;

// Debian's fonts-noto-cjk ships only Regular and Bold (no Medium); Arch's noto-fonts-cjk ships all three. Each list
// is tried in order, so the app starts with whatever the system has.
const REGULAR: [&str; 6] = [
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Medium.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Medium.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc",
];
const MEDIUM: [&str; 6] = [
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Medium.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Medium.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
];

/// The font files are mapped once and never unmapped (they live as long as the process). Only the pages that are
/// touched become resident: a Noto CJK collection is ~19 MB and the device has 352 MB of RAM, so reading the whole
/// file (or parsing every outline up front) is not an option.
fn map_font(paths: &[&str]) -> Result<&'static [u8], String> {
    static MAPS: OnceLock<Mutex<HashMap<String, &'static [u8]>>> = OnceLock::new();
    let mut maps = MAPS.get_or_init(Default::default).lock().unwrap();
    for p in paths {
        if let Some(data) = maps.get(*p) {
            return Ok(*data);
        }
        if let Ok(file) = std::fs::File::open(p) {
            // SAFETY: read-only mapping of a system font file that is not modified while the app runs.
            if let Ok(map) = unsafe { memmap2::Mmap::map(&file) } {
                let data: &'static [u8] = Box::leak(Box::new(map));
                maps.insert((*p).to_owned(), data);
                return Ok(data);
            }
        }
    }
    Err(format!("Noto Sans CJK not found (install fonts-noto-cjk; looked in {})", paths.join(", ")))
}

/// A rasterised glyph: offset of its bitmap from the pen position on the baseline, size, coverage.
struct Glyph {
    x: i32,
    y: i32,
    w: usize,
    h: usize,
    coverage: Vec<u8>,
    advance: f32,
}

struct Loaded {
    regular: FontRef<'static>,
    bold: FontRef<'static>,
    face: u32,
    cache: RefCell<HashMap<(char, u32, bool), Glyph>>,
}

fn open_face(paths: &[&str], face: u32) -> Result<FontRef<'static>, String> {
    // face in the collection: 0 = Japanese, 2 = Simplified Chinese (same Latin letters, different Han glyphs)
    FontRef::try_from_slice_and_index(map_font(paths)?, face).map_err(|e| format!("{}: {e}", paths[0]))
}

impl Loaded {
    fn load(lang: Lang) -> Result<Self, String> {
        let face = lang.cjk_face();
        Ok(Self { regular: open_face(&REGULAR, face)?, bold: open_face(&MEDIUM, face)?, face, cache: RefCell::new(HashMap::new()) })
    }

    fn font(&self, bold: bool) -> &FontRef<'static> {
        if bold {
            &self.bold
        } else {
            &self.regular
        }
    }

    /// ab_glyph scales by the height of the font box (ascent - descent); an em-based size like FreeType's pixel
    /// size needs the conversion through the units per em.
    fn scale(&self, px: u32, bold: bool) -> PxScale {
        let f = self.font(bold);
        PxScale::from(px as f32 * f.height_unscaled() / f.units_per_em().unwrap_or(1000.0))
    }

    fn ascent(&self, px: u32, bold: bool) -> i32 {
        self.font(bold).as_scaled(self.scale(px, bold)).ascent().round() as i32
    }

    fn line_height(&self, px: u32, bold: bool) -> i32 {
        self.font(bold).as_scaled(self.scale(px, bold)).height().round() as i32
    }

    fn glyph<R>(&self, c: char, px: u32, bold: bool, f: impl FnOnce(&Glyph) -> R) -> R {
        let mut cache = self.cache.borrow_mut();
        let g = cache.entry((c, px, bold)).or_insert_with(|| {
            let font = self.font(bold);
            let scale = self.scale(px, bold);
            let id = font.glyph_id(c);
            let advance = font.as_scaled(scale).h_advance(id);
            let mut g = Glyph { x: 0, y: 0, w: 0, h: 0, coverage: Vec::new(), advance };
            if let Some(og) = font.outline_glyph(id.with_scale_and_position(scale, point(0.0, 0.0))) {
                let b = og.px_bounds();
                g.x = b.min.x.floor() as i32;
                g.y = b.min.y.floor() as i32;
                g.w = (b.max.x.ceil() - b.min.x.floor()) as usize;
                g.h = (b.max.y.ceil() - b.min.y.floor()) as usize;
                g.coverage = vec![0; g.w * g.h];
                og.draw(|x, y, cov| {
                    if (x as usize) < g.w && (y as usize) < g.h {
                        g.coverage[y as usize * g.w + x as usize] = (cov * 255.0).round() as u8;
                    }
                });
            }
            g
        });
        f(g)
    }

    fn advance(&self, c: char, px: u32, bold: bool) -> f32 {
        self.glyph(c, px, bold, |g| g.advance)
    }

    fn draw(&self, canvas: &mut Canvas, text: &str, x: i32, y: i32, px: u32, bold: bool, color: Rgb) -> i32 {
        let baseline = y + self.ascent(px, bold);
        let mut pen = x as f32;
        for c in text.chars() {
            let adv = self.glyph(c, px, bold, |g| {
                let gx = pen.round() as i32 + g.x;
                let gy = baseline + g.y;
                for row in 0..g.h {
                    for col in 0..g.w {
                        canvas.blend(gx + col as i32, gy + row as i32, color, g.coverage[row * g.w + col]);
                    }
                }
                g.advance
            });
            pen += adv;
        }
        (pen - x as f32).round() as i32
    }
}

/// Text renderer: either the real Noto CJK fonts or the fontless fallback (approximate metrics, no pixels).
pub struct Fonts {
    loaded: Option<Loaded>,
}

impl Fonts {
    /// Opens the fonts for `lang` (French and English use the Japanese face, whose Latin letters are the same).
    pub fn load(lang: Lang) -> Result<Self, String> {
        Ok(Self { loaded: Some(Loaded::load(lang)?) })
    }

    /// The real fonts when installed, the fontless fallback otherwise.
    pub fn load_or_fallback(lang: Lang) -> Self {
        Self::load(lang).unwrap_or_else(|_| Self::fallback())
    }

    /// No font at all: deterministic approximate metrics, `draw` does nothing. Used by tests and as a last resort.
    pub fn fallback() -> Self {
        Self { loaded: None }
    }

    pub fn is_fallback(&self) -> bool {
        self.loaded.is_none()
    }

    /// True when the loaded face is the right one for `lang` (no reload needed between fr, en and ja).
    pub fn serves(&self, lang: Lang) -> bool {
        self.loaded.as_ref().is_some_and(|l| l.face == lang.cjk_face())
    }

    /// Height of one line (ascent + descent), as LVGL's lv_font_get_line_height.
    pub fn line_height(&self, px: u32, bold: bool) -> i32 {
        match &self.loaded {
            Some(l) => l.line_height(px, bold),
            None => (px + px / 3).max(1) as i32,
        }
    }

    fn advance_char(&self, c: char, px: u32, bold: bool) -> f32 {
        match &self.loaded {
            Some(l) => l.advance(c, px, bold),
            None => px as f32 * 0.55,
        }
    }

    pub fn width(&self, text: &str, px: u32, bold: bool) -> i32 {
        text.chars().map(|c| self.advance_char(c, px, bold)).sum::<f32>().round() as i32
    }

    /// Draws `text` with its top-left corner at (x, y); returns the width taken. The fallback draws nothing.
    pub fn draw(&self, canvas: &mut Canvas, text: &str, x: i32, y: i32, px: u32, bold: bool, color: Rgb) -> i32 {
        match &self.loaded {
            Some(l) => l.draw(canvas, text, x, y, px, bold, color),
            None => self.width(text, px, bold),
        }
    }

    /// Cuts `text` with "..." so that it fits `max_w` (LVGL's DOTS long mode); unchanged when it already fits.
    pub fn clip(&self, text: &str, px: u32, bold: bool, max_w: i32) -> String {
        if self.width(text, px, bold) <= max_w {
            return text.to_owned();
        }
        let dots = self.width("...", px, bold);
        let mut out = String::new();
        let mut w = 0.0;
        for c in text.chars() {
            let a = self.advance_char(c, px, bold);
            if (w + a).round() as i32 + dots > max_w {
                break;
            }
            w += a;
            out.push(c);
        }
        out.push_str("...");
        out
    }

    /// Greedy word wrap to `max_w`. Breaks at spaces; a word (or Japanese text, which has no spaces) longer than the
    /// line is broken between characters. Explicit newlines are kept.
    pub fn wrap(&self, text: &str, px: u32, bold: bool, max_w: i32) -> Vec<String> {
        let mut lines = Vec::new();
        for para in text.split('\n') {
            let mut line = String::new();
            for word in para.split(' ') {
                let candidate = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
                if self.width(&candidate, px, bold) <= max_w {
                    line = candidate;
                    continue;
                }
                if !line.is_empty() {
                    lines.push(std::mem::take(&mut line));
                }
                // the word alone may still be too long: break it between characters
                let mut cur = String::new();
                for c in word.chars() {
                    cur.push(c);
                    if self.width(&cur, px, bold) > max_w && cur.chars().count() > 1 {
                        cur.pop();
                        lines.push(std::mem::take(&mut cur));
                        cur.push(c);
                    }
                }
                line = cur;
            }
            lines.push(line);
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::DARK;

    #[test]
    fn both_lists_cover_the_same_files() {
        let mut a = REGULAR.to_vec();
        let mut b = MEDIUM.to_vec();
        a.sort();
        b.sort();
        assert_eq!(a, b);
    }

    /// Any Noto Sans CJK file (even only Regular or Bold, as on Debian) must be enough to start.
    #[test]
    fn loads_with_whatever_noto_file_exists() {
        if REGULAR.iter().any(|p| std::path::Path::new(p).exists()) {
            for lang in [Lang::Fr, Lang::Ja, Lang::Zh] {
                if let Err(e) = Fonts::load(lang) {
                    panic!("a Noto Sans CJK file exists but the fonts do not load: {e}");
                }
            }
        }
    }

    #[test]
    fn fallback_has_metrics_and_draws_nothing() {
        let f = Fonts::fallback();
        assert!(f.is_fallback() && !f.serves(Lang::Fr));
        assert!(f.line_height(10, false) >= 10);
        assert!(f.width("Network", 10, false) > f.width("Net", 10, false));
        assert_eq!(f.width("", 10, false), 0);
        let mut c = Canvas::new(40, 20, 0);
        assert_eq!(f.draw(&mut c, "abc", 0, 0, 10, false, 0xFFFFFF), f.width("abc", 10, false));
        assert!(c.to_rgb565().iter().all(|&b| b == 0));
    }

    #[test]
    fn fallback_clip_and_wrap() {
        let f = Fonts::fallback();
        let clipped = f.clip("A very long network name for a small screen", 11, false, 100);
        assert!(clipped.ends_with("...") && f.width(&clipped, 11, false) <= 100, "{clipped}");
        assert_eq!(f.clip("Earth", 11, false, 100), "Earth");
        let lines = f.wrap("Entrée rejoint le réseau saisi.", 9, false, 60);
        assert!(lines.len() >= 2 && lines.iter().all(|l| f.width(l, 9, false) <= 60), "{lines:?}");
        assert_eq!(f.wrap("a\nb", 9, false, 100), vec!["a".to_string(), "b".to_string()]);
    }

    fn fonts() -> Option<Fonts> {
        Fonts::load(Lang::Ja).ok() // skipped on a machine without Noto CJK
    }

    #[test]
    fn real_font_metrics_are_sane_and_it_draws_ink() {
        let Some(f) = fonts() else { return };
        assert!(f.serves(Lang::Fr) && f.serves(Lang::Ja) && !f.serves(Lang::Zh));
        assert!(f.line_height(10, false) >= 10 && f.line_height(10, false) <= 16);
        assert!(f.width("Network", 10, false) > f.width("Net", 10, false));
        assert!(f.width("日本語", 10, false) >= 25);
        let mut c = Canvas::new(80, 24, 0);
        assert!(f.draw(&mut c, "ZeroLab", 2, 2, 14, true, DARK.text) > 0);
        assert!(c.to_rgb565().iter().any(|&b| b != 0));
    }

    #[test]
    fn chinese_face_is_selected_by_language() {
        let (Some(ja), Ok(zh)) = (fonts(), Fonts::load(Lang::Zh)) else { return };
        assert!(ja.serves(Lang::Ja) && !ja.serves(Lang::Zh));
        assert!(zh.serves(Lang::Zh) && !zh.serves(Lang::En));
        if fonts().is_some() {
            assert!(!Fonts::load_or_fallback(Lang::Fr).is_fallback());
        }
    }
}
