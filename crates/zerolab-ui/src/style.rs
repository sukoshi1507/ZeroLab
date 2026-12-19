// SPDX-License-Identifier: MIT
//! Palette (the warm ZeroStack family look) and the fixed frame / bar geometry shared by every screen.

use zerolab_core::widget::Health;
use zerostack_platform::Rgb;

/// Geometry of the family look, the same on the built-in 320x170 screen and the external 320x240 panel.
/// The extra height of the external panel goes to the body, never to the frame or the bars.
pub const INSET: i32 = 4;
pub const BAR_H: i32 = 18;
pub const FOOT_H: i32 = 18;
/// First row below the title bar (title bar ends at INSET + BAR_H - 1, then a 1 px gap).
pub const CONTENT_TOP: i32 = INSET + BAR_H + 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub background: Rgb,
    pub surface: Rgb,
    pub surface_alt: Rgb,
    pub bar: Rgb,
    pub border: Rgb,
    pub text: Rgb,
    pub dim: Rgb,
    pub accent: Rgb,
    pub primary: Rgb,
    pub second: Rgb,
    pub gold: Rgb,
    pub cream: Rgb,
    pub ok: Rgb,
    pub warn: Rgb,
    pub down: Rgb,
}

impl Theme {
    pub fn health(&self, health: Health) -> Rgb {
        match health {
            Health::Ok => self.ok,
            Health::Warn => self.warn,
            Health::Down => self.down,
        }
    }
}

/// Dark: the exact ZeroStack family palette (near-black warm background, cream frame, red band, orange primary).
pub const DARK: Theme = Theme {
    background: 0x101016,
    surface: 0x201718,
    surface_alt: 0x2a1d1e,
    bar: 0x0b0b10,
    border: 0x52403a,
    text: 0xf1ebd8,
    dim: 0xa79f9a,
    accent: 0xc2452a,
    primary: 0xffa05a,
    second: 0x6fe3ff,
    gold: 0xffd75e,
    cream: 0xece6d3,
    ok: 0x45d17a,
    warn: 0xf2c14e,
    down: 0xef5b5b,
};

/// Light: the same ZeroStack family frame in white and green — off-white paper background, white cards,
/// nearly black green ink, a dark green contour and key caps, a green band and bar line, discreet gold studs
/// and status dot. Health colours stay apart from the darker interface green (the ok green is brighter).
pub const LIGHT: Theme = Theme {
    background: 0xf4f8f2,
    surface: 0xffffff,
    surface_alt: 0xe3efe5,
    bar: 0xe8f1e9,
    border: 0xa3c7ad,
    text: 0x14231a,
    dim: 0x4a6152,
    accent: 0x1f7a4d,
    primary: 0xb8860b,
    second: 0x0f766e,
    gold: 0x9a7209,
    cream: 0x1e5b3a,
    ok: 0x22c55e,
    warn: 0xd98a0b,
    down: 0xb83232,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemeKind {
    #[default]
    Dark,
    Light,
}

impl ThemeKind {
    pub fn theme(self) -> &'static Theme {
        match self {
            ThemeKind::Dark => &DARK,
            ThemeKind::Light => &LIGHT,
        }
    }

    pub fn next(self) -> ThemeKind {
        match self {
            ThemeKind::Dark => ThemeKind::Light,
            ThemeKind::Light => ThemeKind::Dark,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            ThemeKind::Dark => "dark",
            ThemeKind::Light => "light",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(v: u32) -> f64 {
        let s = (v & 0xFF) as f64 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }

    /// WCAG relative luminance of a 0xRRGGBB colour.
    fn luminance(c: Rgb) -> f64 {
        0.2126 * channel(c >> 16) + 0.7152 * channel(c >> 8) + 0.0722 * channel(c)
    }

    /// WCAG contrast ratio between two 0xRRGGBB colours (from 1:1 to 21:1).
    fn contrast(a: Rgb, b: Rgb) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn text_contrast_meets_wcag_in_both_themes() {
        for kind in [ThemeKind::Dark, ThemeKind::Light] {
            let t = kind.theme();
            let text_surface = contrast(t.text, t.surface);
            let dim_surface = contrast(t.dim, t.surface);
            let text_background = contrast(t.text, t.background);
            let dim_background = contrast(t.dim, t.background);
            assert!(text_surface >= 7.0, "{kind:?}: text/surface {text_surface:.2}:1");
            assert!(dim_surface >= 4.5, "{kind:?}: dim/surface {dim_surface:.2}:1");
            assert!(text_background >= 7.0, "{kind:?}: text/background {text_background:.2}:1");
            assert!(dim_background >= 4.5, "{kind:?}: dim/background {dim_background:.2}:1");
        }
    }

    fn green_dominates(c: Rgb) -> bool {
        let (r, g, b) = (c >> 16 & 0xFF, c >> 8 & 0xFF, c & 0xFF);
        g > r && g > b
    }

    #[test]
    fn light_theme_is_white_and_green_with_health_colours_apart_from_the_accent() {
        // off-white paper, pure white surfaces, dark green ink
        assert!(luminance(LIGHT.background) > 0.85);
        assert_eq!(LIGHT.surface, 0xffffff);
        assert!(luminance(LIGHT.text) < 0.03);
        // the frame band and the bar line are a clear green, darker than the ok health green
        assert!(green_dominates(LIGHT.accent));
        assert!(luminance(LIGHT.ok) > luminance(LIGHT.accent));
        assert_ne!(LIGHT.ok, LIGHT.accent);
        assert_ne!(LIGHT.ok, LIGHT.primary);
        // the key caps and frame contour stay readable as dark green outlines
        assert!(contrast(LIGHT.cream, LIGHT.surface) >= 4.5);
        // health colours stay distinct from the interface accent and from each other
        for (name, c) in [("ok", LIGHT.ok), ("warn", LIGHT.warn), ("down", LIGHT.down)] {
            assert_ne!(c, LIGHT.accent, "{name} blends into the accent");
        }
        assert_ne!(LIGHT.ok, LIGHT.warn);
        assert_ne!(LIGHT.warn, LIGHT.down);
        assert_ne!(LIGHT.ok, LIGHT.down);
    }

    #[test]
    fn health_colours_are_green_yellow_red_in_both_themes() {
        for kind in [ThemeKind::Dark, ThemeKind::Light] {
            let t = kind.theme();
            let (ok, warn, down) = (t.health(Health::Ok), t.health(Health::Warn), t.health(Health::Down));
            assert_ne!(ok, warn);
            assert_ne!(warn, down);
            assert_ne!(ok, down);
            // green dominates red and vice versa
            assert!((ok >> 8 & 0xFF) > (ok >> 16 & 0xFF));
            assert!((down >> 16 & 0xFF) > (down >> 8 & 0xFF));
            // yellow: red and green strong, blue weak
            assert!((warn >> 16 & 0xFF) > 0x90 && (warn >> 8 & 0xFF) > 0x80 && (warn & 0xFF) < 0x80);
        }
    }

    #[test]
    fn dark_theme_is_the_exact_zerostack_family_palette() {
        assert_eq!(DARK.background, 0x101016);
        assert_eq!(DARK.surface, 0x201718);
        assert_eq!(DARK.bar, 0x0b0b10);
        assert_eq!(DARK.border, 0x52403a);
        assert_eq!(DARK.text, 0xf1ebd8);
        assert_eq!(DARK.cream, 0xece6d3);
        assert_eq!(DARK.accent, 0xc2452a);
        assert_eq!(DARK.primary, 0xffa05a);
        assert_eq!(DARK.second, 0x6fe3ff);
        assert_eq!(DARK.gold, 0xffd75e);
        assert_eq!(DARK.dim, 0xa79f9a);
    }

    #[test]
    fn reference_geometry_is_fixed() {
        assert_eq!((INSET, BAR_H, FOOT_H), (4, 18, 18));
        assert_eq!(CONTENT_TOP, 24);
    }

    #[test]
    fn themes_toggle_and_differ() {
        assert_eq!(ThemeKind::Dark.next(), ThemeKind::Light);
        assert_eq!(ThemeKind::Light.next(), ThemeKind::Dark);
        assert_ne!(DARK.background, LIGHT.background);
        assert_ne!(DARK.text, LIGHT.text);
        assert_eq!(ThemeKind::default().code(), "dark");
    }
}
