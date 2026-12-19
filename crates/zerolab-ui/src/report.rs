// SPDX-License-Identifier: MIT
//! The connection report screen: the widget name in the family title bar, one surface card per diagnostic step with
//! a green / red / grey pastille, and the translated advice below. The frame and the bars keep the reference geometry.

use crate::font::Fonts;
use crate::i18n::{step_label, tr, Lang, Str};
use crate::painter::Painter;
use crate::style::{Theme, ThemeKind, CONTENT_TOP, FOOT_H, INSET};
use zerolab_core::diagnose::{Advice, Outcome, Step, TestReport};
use zerolab_core::widget::Health;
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

fn overall_health(report: &TestReport) -> Health {
    if report.steps.iter().any(|s| matches!(s.outcome, Outcome::Fail(_))) {
        Health::Down
    } else {
        Health::Ok
    }
}

/// The advice rendered in `lang`; `Other` keeps its (already redacted) detail after a short prefix.
fn advice_text(advice: &Advice, lang: Lang) -> String {
    match advice {
        Advice::Dns => tr(lang, Str::AdviceDns).to_string(),
        Advice::Refused => tr(lang, Str::AdviceRefused).to_string(),
        Advice::Timeout => tr(lang, Str::AdviceTimeout).to_string(),
        Advice::Tls => tr(lang, Str::AdviceTls).to_string(),
        Advice::Auth => tr(lang, Str::AdviceAuth).to_string(),
        Advice::NotFound => tr(lang, Str::AdviceNotFound).to_string(),
        Advice::Other(msg) => {
            let msg = msg.trim();
            if msg.is_empty() {
                tr(lang, Str::AdviceOther).trim_end_matches([':', '：']).to_string()
            } else {
                format!("{} {}", tr(lang, Str::AdviceOther), msg)
            }
        }
    }
}

/// Draws the connection report for `name`: every step as a card (green pass, red fail with its message,
/// grey skipped) and, when present, the advice box at the bottom. Works for any canvas size, an empty
/// step list and the fontless fallback.
pub fn draw_report(canvas: &mut Canvas, fonts: &Fonts, report: &TestReport, name: &str, theme: ThemeKind, lang: Lang) {
    let m = Metrics::new(canvas.w, canvas.h);
    let t = theme.theme();
    canvas.fill_rect(0, 0, canvas.w.max(1), canvas.h.max(1), t.background);
    let mut p = Painter::new(canvas, fonts, t);
    p.frame();
    let health = overall_health(report);
    let state = match health {
        Health::Ok => Str::StateOk,
        Health::Warn => Str::StateWarn,
        Health::Down => Str::StateDown,
    };
    p.bar(name, tr(lang, state), lang.code());
    p.footer(&[("E", Str::HintExternal), ("T", Str::HintTheme), ("Esc", Str::HintBack)], lang);

    let pad = ((m.body_w as f32 * 0.02).round() as i32).max(2);
    let step_gap = ((m.body_h as f32 * 0.025).round() as i32).max(1);

    let advice_px = 9;
    let advice_lh = fonts.line_height(advice_px, false);
    let advice_pad = ((m.body_h as f32 * 0.055).round() as i32).max(3);
    let advice_max_w = (m.body_w - 2 * (pad + 4)).max(1);
    let advice_lines: Vec<String> = match &report.advice {
        Some(advice) => fonts.wrap(&advice_text(advice, lang), advice_px, false, advice_max_w),
        None => Vec::new(),
    };
    let max_advice_h = (m.body_h * 45 / 100).max(advice_lh + 2 * advice_pad).min(m.body_h.max(1));
    let advice_h = if advice_lines.is_empty() { 0 } else { (advice_lines.len() as i32 * advice_lh + 2 * advice_pad).min(max_advice_h) };
    let advice_y = m.body_y + m.body_h - advice_h;
    let steps_h = (m.body_h - advice_h - if advice_h > 0 { step_gap } else { 0 }).max(1);

    let n = report.steps.len() as i32;
    if n > 0 {
        let max_row_h = ((m.body_h as f32 * 0.20).round() as i32).max(6);
        let row_h = ((steps_h - (n - 1) * step_gap) / n).clamp(6, max_row_h);
        let text_px = ((row_h as f32 * 0.42).round() as u32).max(5);
        let lh = fonts.line_height(text_px, false);
        let radius = (row_h as f32 * 0.17).max(1.0);
        for (i, step) in report.steps.iter().enumerate() {
            let y = m.body_y + i as i32 * (row_h + step_gap);
            if y + row_h > m.body_y + steps_h + 1 {
                break;
            }
            draw_step_row(&mut p, &m, step, y, row_h, text_px, lh, radius, pad, lang);
        }
    }

    if advice_h > 0 {
        draw_advice(&mut p, &m, &advice_lines, advice_y, advice_h, advice_px, advice_lh, advice_pad, pad);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_step_row(p: &mut Painter, m: &Metrics, step: &Step, y: i32, row_h: i32, px: u32, lh: i32, radius: f32, pad: i32, lang: Lang) {
    p.card(m.body_x, y, m.body_w, row_h, p.theme.border, p.theme.surface);

    let (dot, text_color) = match &step.outcome {
        Outcome::Pass => (p.theme.ok, p.theme.text),
        Outcome::Fail(_) => (p.theme.down, p.theme.text),
        Outcome::Skipped => (p.theme.dim, p.theme.dim),
    };
    let cx = m.body_x as f32 + (row_h as f32 * 0.30);
    let cy = y as f32 + row_h as f32 * 0.5;
    p.canvas.fill_circle(cx, cy, radius, dot);

    let tx = m.body_x + (row_h as f32 * 0.30) as i32 + radius as i32 + pad;
    let max_w = (m.body_x + m.body_w - pad - tx).max(1);
    let text = step_text(lang, step);
    let clipped = p.fonts.clip(&text, px, false, max_w);
    p.text(&clipped, px, false, text_color, tx, y + (row_h - lh) / 2, None);
}

/// The line of one step row: the translated label, followed by the failure message when the step failed.
fn step_text(lang: Lang, step: &Step) -> String {
    let label = step_label(lang, &step.label);
    match &step.outcome {
        Outcome::Fail(msg) if !msg.trim().is_empty() => format!("{label}: {}", msg.trim()),
        _ => label.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_advice(p: &mut Painter, m: &Metrics, lines: &[String], y: i32, h: i32, px: u32, lh: i32, pad: i32, content_pad: i32) {
    let t: &Theme = p.theme;
    p.rect(m.body_x, y, m.body_w, h, t.accent);
    p.rect(m.body_x + 2, y + 2, m.body_w - 4, h - 4, t.surface);

    let tx = m.body_x + content_pad + 4;
    let max_w = (m.body_w - 2 * (content_pad + 4)).max(1);
    let mut ly = y + pad;
    for line in lines {
        if ly + lh > y + h - pad + 1 {
            break;
        }
        let clipped = p.fonts.clip(line, px, false, max_w);
        p.text(&clipped, px, false, t.text, tx, ly, None);
        ly += lh;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{DARK, LIGHT};

    fn report(advice: Option<Advice>) -> TestReport {
        TestReport {
            steps: vec![
                Step { label: "config".into(), outcome: Outcome::Pass },
                Step { label: "dns+connect".into(), outcome: Outcome::Fail("connection refused".into()) },
                Step { label: "réponse".into(), outcome: Outcome::Skipped },
            ],
            advice,
        }
    }

    fn render(w: i32, h: i32, report: &TestReport, name: &str, theme: ThemeKind, lang: Lang) -> Canvas {
        let fonts = Fonts::fallback();
        let mut c = Canvas::new(w, h, theme.theme().background);
        draw_report(&mut c, &fonts, report, name, theme, lang);
        c
    }

    #[test]
    fn draws_on_both_screens_in_every_theme_and_language() {
        let samples = [None, Some(Advice::Dns), Some(Advice::Auth), Some(Advice::Other("HTTP 500".into()))];
        for (w, h) in [(320, 170), (320, 240), (160, 85), (640, 340)] {
            for theme in [ThemeKind::Dark, ThemeKind::Light] {
                for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                    for advice in &samples {
                        let r = report(advice.clone());
                        let c = render(w, h, &r, "NAS", theme, lang);
                        assert_eq!((c.w, c.h), (w, h));
                        assert_eq!(c.to_rgb565().len(), (w * h) as usize * 2);
                        assert_eq!(c.get(0, 0), Some(theme.theme().background));
                    }
                }
            }
        }
    }

    #[test]
    fn pass_fail_skip_use_green_red_grey_pastilles_and_advice_accent() {
        let r = report(Some(Advice::Refused));
        for (w, h) in [(320, 170), (320, 240)] {
            let c = render(w, h, &r, "nas", ThemeKind::Dark, Lang::Fr);
            let px: Vec<u32> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter_map(|(x, y)| c.get(x, y)).collect();
            for color in [DARK.ok, DARK.down, DARK.dim, DARK.accent] {
                assert!(px.contains(&color), "{w}x{h}: missing {color:06x}");
            }
        }
    }

    #[test]
    fn advice_box_changes_the_pixels() {
        for (w, h) in [(320, 170), (320, 240)] {
            let none = render(w, h, &report(None), "nas", ThemeKind::Dark, Lang::En);
            let refused = render(w, h, &report(Some(Advice::Refused)), "nas", ThemeKind::Dark, Lang::En);
            assert_ne!(none.to_rgb565(), refused.to_rgb565(), "{w}x{h}");
        }
        let refused = render(320, 170, &report(Some(Advice::Refused)), "nas", ThemeKind::Dark, Lang::En);
        let auth = render(320, 170, &report(Some(Advice::Auth)), "nas", ThemeKind::Dark, Lang::Ja);
        assert_ne!(refused.to_rgb565(), auth.to_rgb565());
    }

    #[test]
    fn empty_report_and_name_do_not_panic() {
        let empty = TestReport { steps: Vec::new(), advice: None };
        let c = render(320, 170, &empty, "", ThemeKind::Dark, Lang::Fr);
        assert_eq!(c.get(0, 0), Some(DARK.background));
        let only_advice = TestReport { steps: Vec::new(), advice: Some(Advice::Other("boom".into())) };
        let c = render(320, 240, &only_advice, "x", ThemeKind::Light, Lang::Zh);
        assert_eq!(c.get(0, 0), Some(LIGHT.background));
        // tiny canvas: no panic, still fills the background
        let tiny = render(40, 24, &report(Some(Advice::Timeout)), "nas", ThemeKind::Dark, Lang::Ja);
        assert_eq!(tiny.get(0, 0), Some(DARK.background));
    }

    #[test]
    fn advice_texts_exist_in_every_language() {
        let all = [
            Advice::Dns,
            Advice::Refused,
            Advice::Timeout,
            Advice::Tls,
            Advice::Auth,
            Advice::NotFound,
            Advice::Other("HTTP 500".into()),
            Advice::Other("  ".into()),
        ];
        for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
            for advice in &all {
                let text = advice_text(advice, lang);
                assert!(!text.trim().is_empty(), "{lang:?} {advice:?}");
                assert!(!text.contains('\n'), "{lang:?} {advice:?}");
            }
            assert!(advice_text(&Advice::Other("boom".into()), lang).contains("boom"));
        }
        assert_ne!(advice_text(&Advice::Dns, Lang::Fr), advice_text(&Advice::Dns, Lang::En));
        assert_ne!(advice_text(&Advice::Auth, Lang::Ja), advice_text(&Advice::Auth, Lang::Zh));
    }

    #[test]
    fn step_rows_show_the_labels_in_the_user_language() {
        let r = report(Some(Advice::Refused));
        let cases = [
            (Lang::Fr, ["Configuration", "DNS + connexion: connection refused", "Réponse"]),
            (Lang::En, ["Configuration", "DNS + connect: connection refused", "Response"]),
            (Lang::Ja, ["設定", "DNS + 接続: connection refused", "応答"]),
            (Lang::Zh, ["配置", "DNS + 连接: connection refused", "响应"]),
        ];
        for (lang, expected) in cases {
            let shown: Vec<String> = r.steps.iter().map(|s| step_text(lang, s)).collect();
            assert_eq!(shown, expected, "{lang:?}");
        }
        // an empty failure message shows the label alone; an unknown label is kept as is
        let empty_fail = Step { label: "config".into(), outcome: Outcome::Fail("  ".into()) };
        assert_eq!(step_text(Lang::En, &empty_fail), "Configuration");
        let custom = Step { label: "custom".into(), outcome: Outcome::Pass };
        assert_eq!(step_text(Lang::Ja, &custom), "custom");
    }

    #[test]
    fn overall_health_is_down_when_any_step_fails() {
        assert_eq!(overall_health(&report(None)), Health::Down);
        let ok = TestReport {
            steps: vec![
                Step { label: "config".into(), outcome: Outcome::Pass },
                Step { label: "dns+connect".into(), outcome: Outcome::Skipped },
            ],
            advice: None,
        };
        assert_eq!(overall_health(&ok), Health::Ok);
        assert_eq!(overall_health(&TestReport { steps: Vec::new(), advice: None }), Health::Ok);
    }
}
