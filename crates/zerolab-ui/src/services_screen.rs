// SPDX-License-Identifier: MIT
//! The Services screens: the list of saved services, the add/edit form, the connecting card, the two-factor
//! prompt and the saved/failed result. Every screen uses the family frame, title bar and footer; the body takes
//! the remaining space on both the built-in 320x170 screen and the external 320x240 panel.

use crate::font::Fonts;
use crate::i18n::{tr, Lang, Str};
use crate::painter::Painter;
use crate::style::{Theme, ThemeKind, CONTENT_TOP, FOOT_H, INSET};
use zerostack_platform::Canvas;

/// Form items in display order (also the order Tab and the up/down arrows walk through).
pub const FIELD_KIND: usize = 0;
pub const FIELD_NAME: usize = 1;
pub const FIELD_ADDRESS: usize = 2;
pub const FIELD_USER: usize = 3;
pub const FIELD_SECRET: usize = 4;
pub const FIELD_MODE: usize = 5;
pub const FIELD_CERT: usize = 6;
/// The Connect button, last on the form.
pub const FIELD_CONNECT: usize = 7;
/// Number of focusable items on the form, the Connect button included.
pub const FORM_FIELDS: usize = 8;
/// The three services the wizard knows, in `kind` order (Proxmox, Home Assistant, TrueNAS).
pub const KIND_LABELS: [&str; 3] = ["Proxmox", "Home Assistant", "TrueNAS"];
/// The two ways to sign in, in `mode` order: password, token.
pub const MODE_COUNT: usize = 2;
/// Rows shown at once on the services list: at most five services and the "+ Add" row.
const LIST_ROWS: usize = 6;

/// Readable name of a `kind` stored in a `WidgetConfig`; unknown kinds are shown as written.
pub fn kind_title(kind: &str) -> String {
    match kind.trim().to_ascii_lowercase().as_str() {
        "proxmox" => "Proxmox".to_string(),
        "homeassistant" | "home_assistant" => "Home Assistant".to_string(),
        "truenas" => "TrueNAS".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    }
}

/// Accent colour of a service row: one hue per known service, the theme primary for anything else.
fn kind_color(t: &Theme, kind: &str) -> u32 {
    match kind.trim().to_ascii_lowercase().as_str() {
        "homeassistant" | "home_assistant" => t.ok,
        "truenas" => t.warn,
        _ => t.primary,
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

/// One service in the list screen.
pub struct ListEntry<'a> {
    /// Raw `kind` of the config (`proxmox`, `homeassistant`, `truenas`), shown through [`kind_title`].
    pub kind: &'a str,
    pub name: &'a str,
    /// Address shown next to the service kind.
    pub address: &'a str,
}

/// What the services list shows. `selected` runs from 0 to `entries.len()`; `entries.len()` is the "+ Add" row.
pub struct ServicesView<'a> {
    pub lang: Lang,
    pub theme: ThemeKind,
    pub entries: &'a [ListEntry<'a>],
    pub selected: usize,
    /// Delete was pressed once on the selected service: asking for the second press.
    pub armed_delete: bool,
    /// Load/save error shown in the footer slot instead of the key hints.
    pub notice: Option<&'a str>,
}

/// Draws the list of saved services followed by the "+ Add" row.
pub fn draw_services(canvas: &mut Canvas, fonts: &Fonts, v: &ServicesView) {
    let m = Metrics::new(canvas.w, canvas.h);
    let t = v.theme.theme();
    canvas.fill_rect(0, 0, canvas.w.max(1), canvas.h.max(1), t.background);
    let mut p = Painter::new(canvas, fonts, t);
    p.frame();
    let count = v.entries.len().to_string();
    p.bar(tr(v.lang, Str::SvcTitle), &count, v.lang.code());
    if let Some(notice) = v.notice {
        p.notice(notice, t.down);
    } else if v.armed_delete {
        p.footer_colored(&[("Del", Str::SvcHintDeleteConfirm), ("Esc", Str::HintBack)], v.lang, Some(t.warn));
    } else {
        p.footer(&[("↑↓", Str::HintMove), ("Enter", Str::HintEdit), ("Del", Str::HintDelete), ("Esc", Str::HintBack)], v.lang);
    }

    let rows = LIST_ROWS as i32;
    let row_gap = ((m.body_h as f32 / 60.0).round() as i32).max(2);
    let row_h = ((m.body_h - (rows - 1) * row_gap) / rows).max(8);
    let total = v.entries.len() + 1;
    let selected = v.selected.min(total - 1);
    let first = if selected as i32 >= rows { selected + 1 - rows as usize } else { 0 };
    for slot in 0..rows as usize {
        let i = first + slot;
        if i >= total {
            break;
        }
        let y = m.body_y + slot as i32 * (row_h + row_gap);
        if i == v.entries.len() {
            draw_add_row(&mut p, &m, v.lang, y, row_h, i == selected);
        } else {
            let armed = i == selected && v.armed_delete;
            draw_service_row(&mut p, &m, &v.entries[i], y, row_h, i == selected, armed);
        }
    }
    if v.entries.is_empty() && v.notice.is_none() {
        let top = m.body_y + row_h + row_gap;
        let rem_h = (m.body_y + m.body_h - top).max(1);
        let px = 10;
        let text = tr(v.lang, Str::SvcEmptyList);
        let tw = p.fonts.width(text, px, false);
        let lh = p.fonts.line_height(px, false);
        let x = m.body_x + (m.body_w - tw) / 2;
        let y = top + (rem_h - lh) / 2;
        p.text(text, px, false, t.dim, x, y, None);
    }
}

fn draw_service_row(p: &mut Painter, m: &Metrics, e: &ListEntry, y: i32, row_h: i32, selected: bool, armed: bool) {
    let t = p.theme;
    let bw = if selected { 2 } else { 1 };
    let border = if selected {
        if armed {
            t.down
        } else {
            t.primary
        }
    } else {
        t.border
    };
    p.rect(m.body_x, y, m.body_w, row_h, border);
    p.rect(m.body_x + bw, y + bw, m.body_w - 2 * bw, row_h - 2 * bw, t.surface);

    let pad = ((row_h as f32 * 0.16).round() as i32).max(2);
    let bar_w = ((m.body_w as f32 * 0.012).round() as i32).max(2);
    let ix = m.body_x + bw + pad;
    let iy = y + bw + pad;
    let ih = (row_h - 2 * bw - 2 * pad).max(1);
    let kind = kind_title(e.kind);
    let bar_color = if armed { t.down } else { kind_color(t, e.kind) };
    p.canvas.fill_rounded(ix, iy, bar_w, ih, bar_color);

    let name_px = ((row_h as f32 * 0.48).round() as u32).max(6);
    let detail_px = ((row_h as f32 * 0.40).round() as u32).max(5);
    let name_lh = p.fonts.line_height(name_px, true);
    let detail_lh = p.fonts.line_height(detail_px, false);
    let tx = ix + bar_w + pad;

    let detail = if e.address.trim().is_empty() { kind } else { format!("{kind} · {}", e.address.trim()) };
    let detail_max = ((m.body_w as f32 * 0.48).round() as i32).max(1);
    let detail = p.fonts.clip(&detail, detail_px, false, detail_max);
    let dw = p.fonts.width(&detail, detail_px, false);
    let right = m.body_x + m.body_w - bw - pad;
    let detail_x = (right - dw).max(tx);
    let name_max = (detail_x - pad - tx).max(1);
    let raw_name = if e.name.trim().is_empty() { kind_title(e.kind) } else { e.name.trim().to_string() };
    let name = p.fonts.clip(&raw_name, name_px, true, name_max);
    let name_color = if armed { t.down } else { t.text };
    p.text(&name, name_px, true, name_color, tx, y + (row_h - name_lh) / 2, None);
    p.text(&detail, detail_px, false, t.dim, detail_x, y + (row_h - detail_lh) / 2, None);
}

fn draw_add_row(p: &mut Painter, m: &Metrics, lang: Lang, y: i32, row_h: i32, selected: bool) {
    let t = p.theme;
    let bw = if selected { 2 } else { 1 };
    let border = if selected { t.primary } else { t.border };
    p.rect(m.body_x, y, m.body_w, row_h, border);
    p.rect(m.body_x + bw, y + bw, m.body_w - 2 * bw, row_h - 2 * bw, t.surface);
    let px = ((row_h as f32 * 0.48).round() as u32).max(6);
    let lh = p.fonts.line_height(px, true);
    let text = tr(lang, Str::SvcAdd);
    let tw = p.fonts.width(text, px, true);
    let color = if selected { t.primary } else { t.dim };
    p.text(text, px, true, color, m.body_x + (m.body_w - tw) / 2, y + (row_h - lh) / 2, None);
}

/// What the add/edit form shows. `focus` is one of the `FIELD_*` constants, the Connect button included.
pub struct FormView<'a> {
    pub lang: Lang,
    pub theme: ThemeKind,
    /// Editing a saved service (title "Edit service") rather than adding a new one.
    pub editing: bool,
    /// Index into [`KIND_LABELS`].
    pub kind: usize,
    pub name: &'a str,
    pub address: &'a str,
    pub user: &'a str,
    /// The secret already masked with stars; never the secret itself.
    pub secret: &'a str,
    /// 0 = password, 1 = token.
    pub mode: usize,
    /// Accept the self-signed certificate (`curl -k`).
    pub insecure: bool,
    pub focus: usize,
    /// Validation error shown in the footer slot instead of the key hints.
    pub error: Option<Str>,
}

fn choice_text(fonts: &Fonts, label: &str, focused: bool, px: u32, max_w: i32) -> String {
    let full = if focused { format!("← {label} →") } else { label.to_string() };
    fonts.clip(&full, px, false, max_w)
}

/// Draws the service form: Service, Name, Address, User, Password, Sign in with, Certificate, Connect.
/// All eight rows fit on both screens; the focused row has the primary border.
pub fn draw_service_form(canvas: &mut Canvas, fonts: &Fonts, v: &FormView) {
    let m = Metrics::new(canvas.w, canvas.h);
    let t = v.theme.theme();
    canvas.fill_rect(0, 0, canvas.w.max(1), canvas.h.max(1), t.background);
    let mut p = Painter::new(canvas, fonts, t);
    p.frame();
    let title = tr(v.lang, if v.editing { Str::SvcEdit } else { Str::SvcNew });
    p.bar(title, "", v.lang.code());
    if let Some(error) = v.error {
        p.notice(tr(v.lang, error), t.down);
    } else {
        p.footer(&[("Tab", Str::HintField), ("Enter", Str::HintConnect), ("Esc", Str::HintBack)], v.lang);
    }

    let labels = [
        Str::SvcFieldKind,
        Str::SvcFieldName,
        Str::SvcFieldAddress,
        Str::SvcFieldUser,
        Str::SvcFieldSecret,
        Str::SvcFieldMode,
        Str::SvcFieldCert,
    ];
    let rows = FORM_FIELDS as i32;
    let gap = ((m.body_h as f32 * 0.012).round() as i32).max(1);
    let row_h = ((m.body_h - (rows - 1) * gap) / rows).max(8);
    let px = ((row_h as f32 * 0.50).round() as u32).max(6);
    let lh = p.fonts.line_height(px, false);
    let pad = ((row_h as f32 * 0.28).round() as i32).max(2);
    let mut label_w = 0;
    for s in labels {
        label_w = label_w.max(p.fonts.width(tr(v.lang, s), px, false));
    }
    label_w = label_w.min((m.body_w as f32 * 0.42).round() as i32);
    let focus = if v.focus < FORM_FIELDS { v.focus } else { FIELD_CONNECT };

    for (i, label) in labels.iter().enumerate() {
        let y = m.body_y + i as i32 * (row_h + gap);
        let chosen = i == focus;
        let border = if chosen { t.primary } else { t.border };
        let fill = if chosen { t.surface_alt } else { t.surface };
        p.rect(m.body_x, y, m.body_w, row_h, border);
        p.rect(m.body_x + 1, y + 1, m.body_w - 2, row_h - 2, fill);

        let lx = m.body_x + 1 + pad;
        let shown_label = p.fonts.clip(tr(v.lang, *label), px, false, label_w.max(1));
        let label_color = if chosen { t.primary } else { t.dim };
        p.text(&shown_label, px, false, label_color, lx, y + (row_h - lh) / 2, None);

        let vx = lx + label_w + pad;
        let vmax = (m.body_x + m.body_w - 1 - pad - vx).max(1);
        let (value, bold, color) = match i {
            FIELD_KIND => (choice_text(p.fonts, KIND_LABELS[v.kind.min(KIND_LABELS.len() - 1)], chosen, px, vmax), true, t.text),
            FIELD_NAME => (p.fonts.clip(v.name, px, false, vmax), false, if v.name.is_empty() { t.dim } else { t.text }),
            FIELD_ADDRESS => (p.fonts.clip(v.address, px, false, vmax), false, if v.address.is_empty() { t.dim } else { t.text }),
            FIELD_USER => (p.fonts.clip(v.user, px, false, vmax), false, if v.user.is_empty() { t.dim } else { t.text }),
            FIELD_SECRET => (p.fonts.clip(v.secret, px, false, vmax), false, if v.secret.is_empty() { t.dim } else { t.text }),
            FIELD_MODE => {
                let mode = if v.mode == 0 { Str::SvcModePassword } else { Str::SvcModeToken };
                (choice_text(p.fonts, tr(v.lang, mode), chosen, px, vmax), false, t.text)
            }
            FIELD_CERT => {
                let cert = if v.insecure { Str::SvcCertSelf } else { Str::SvcCertValid };
                (choice_text(p.fonts, tr(v.lang, cert), chosen, px, vmax), false, t.text)
            }
            _ => (String::new(), false, t.text),
        };
        p.text(&value, px, bold, color, vx, y + (row_h - lh) / 2, None);
    }

    // The Connect button takes the last row.
    let y = m.body_y + (FORM_FIELDS - 1) as i32 * (row_h + gap);
    let chosen = focus == FIELD_CONNECT;
    let bw = if chosen { 2 } else { 1 };
    let border = if chosen { t.primary } else { t.border };
    let fill = if chosen { t.primary } else { t.surface };
    p.rect(m.body_x, y, m.body_w, row_h, border);
    p.rect(m.body_x + bw, y + bw, m.body_w - 2 * bw, row_h - 2 * bw, fill);
    let bpx = ((row_h as f32 * 0.52).round() as u32).max(6);
    let blh = p.fonts.line_height(bpx, true);
    let text = tr(v.lang, Str::SvcConnect);
    let tw = p.fonts.width(text, bpx, true);
    let color = if chosen { t.background } else { t.primary };
    p.text(text, bpx, true, color, m.body_x + (m.body_w - tw) / 2, y + (row_h - blh) / 2, None);
}

/// Kind of card the status screen shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusKind {
    /// A sign-in is running in its own thread.
    Connecting,
    /// The service was saved.
    Success,
    /// The sign-in or the save failed; `message` says why.
    Failure,
}

/// What the connecting / result card shows.
pub struct StatusView<'a> {
    pub lang: Lang,
    pub theme: ThemeKind,
    pub kind: StatusKind,
    /// Already translated title ("Connecting…", "Service saved", "Connection failed").
    pub title: &'a str,
    /// Service kind and name ("Proxmox · Homelab"), or empty.
    pub subject: &'a str,
    pub address: &'a str,
    /// The note returned with the token, or the error; wrapped to the card width.
    pub message: &'a str,
}

/// Draws the connecting / saved / failed card: title bar, coloured card, subject and wrapped message.
pub fn draw_service_status(canvas: &mut Canvas, fonts: &Fonts, v: &StatusView) {
    let m = Metrics::new(canvas.w, canvas.h);
    let t = v.theme.theme();
    canvas.fill_rect(0, 0, canvas.w.max(1), canvas.h.max(1), t.background);
    let mut p = Painter::new(canvas, fonts, t);
    p.frame();
    p.bar(v.title, "", v.lang.code());
    let accent = match v.kind {
        StatusKind::Connecting => t.accent,
        StatusKind::Success => t.ok,
        StatusKind::Failure => t.down,
    };
    match v.kind {
        StatusKind::Connecting => p.footer(&[("Esc", Str::HintCancel)], v.lang),
        _ => p.footer(&[("Enter", Str::HintOk), ("Esc", Str::HintBack)], v.lang),
    }

    p.rect(m.body_x, m.body_y, m.body_w, m.body_h, accent);
    p.rect(m.body_x + 2, m.body_y + 2, m.body_w - 4, m.body_h - 4, t.surface);

    let pad = ((m.body_h as f32 * 0.10).round() as i32).max(3);
    let ix = m.body_x + 2 + pad;
    let iw = (m.body_w - 4 - 2 * pad).max(1);
    let bottom = m.body_y + m.body_h - 2 - pad;
    let small_gap = ((m.body_h as f32 * 0.04).round() as i32).max(1);
    let mut y = m.body_y + 2 + pad;

    // Status dot on the left of the subject line.
    let r = (m.body_h as f32 * 0.055).max(3.0);
    let cy = y as f32 + r;
    p.canvas.fill_circle(ix as f32 + r, cy, r, accent);
    let sx = ix + (r * 2.0) as i32 + small_gap + 2;
    let sw = (ix + iw - sx).max(1);

    if !v.subject.is_empty() {
        let subject_px = ((m.body_h as f32 * 0.135).round() as u32).max(7);
        let slh = p.fonts.line_height(subject_px, true);
        let clipped = p.fonts.clip(v.subject, subject_px, true, sw);
        p.text(&clipped, subject_px, true, t.text, sx, y, None);
        y = (y + slh.max((r * 2.0) as i32)) + small_gap;
    } else {
        y += (r * 2.0) as i32 + small_gap;
    }

    if !v.address.is_empty() {
        let apx = ((m.body_h as f32 * 0.10).round() as u32).max(6);
        let alh = p.fonts.line_height(apx, false);
        if y + alh <= bottom + 1 {
            let clipped = p.fonts.clip(v.address, apx, false, iw);
            p.text(&clipped, apx, false, t.dim, ix, y, None);
            y += alh + small_gap;
        }
    }

    if !v.message.is_empty() {
        let mpx = ((m.body_h as f32 * 0.115).round() as u32).max(7);
        let mlh = p.fonts.line_height(mpx, false);
        let lines = p.fonts.wrap(v.message, mpx, false, iw);
        for line in lines {
            if y + mlh > bottom + 1 {
                break;
            }
            let clipped = p.fonts.clip(&line, mpx, false, iw);
            p.text(&clipped, mpx, false, t.text, ix, y, None);
            y += mlh;
        }
    }

    // While connecting, a row of three dots under the address shows something is in flight.
    if v.kind == StatusKind::Connecting {
        let dot_r = ((m.body_h as f32 * 0.035).max(2.0)).min(r);
        let dy = (bottom as f32 - dot_r).max(y as f32 + dot_r);
        for k in 0..3 {
            let dx = ix as f32 + dot_r + (k as f32) * (dot_r * 3.0);
            p.canvas.fill_circle(dx, dy, dot_r, accent);
        }
    }
}

/// What the two-factor prompt shows.
pub struct OtpView<'a> {
    pub lang: Lang,
    pub theme: ThemeKind,
    /// Service kind and name ("Proxmox · Homelab"), or empty.
    pub subject: &'a str,
    /// What has been typed so far (shown as is).
    pub code: &'a str,
}

/// Draws the two-factor code prompt: the subject, the label and one input box with the code typed so far.
pub fn draw_otp(canvas: &mut Canvas, fonts: &Fonts, v: &OtpView) {
    let m = Metrics::new(canvas.w, canvas.h);
    let t = v.theme.theme();
    canvas.fill_rect(0, 0, canvas.w.max(1), canvas.h.max(1), t.background);
    let mut p = Painter::new(canvas, fonts, t);
    p.frame();
    p.bar(tr(v.lang, Str::SvcOtpTitle), "", v.lang.code());
    p.footer(&[("Enter", Str::HintValidate), ("Esc", Str::HintBack)], v.lang);

    p.rect(m.body_x, m.body_y, m.body_w, m.body_h, t.accent);
    p.rect(m.body_x + 2, m.body_y + 2, m.body_w - 4, m.body_h - 4, t.surface);
    let pad = ((m.body_h as f32 * 0.10).round() as i32).max(3);
    let ix = m.body_x + 2 + pad;
    let iw = (m.body_w - 4 - 2 * pad).max(1);
    let bottom = m.body_y + m.body_h - 2 - pad;
    let small_gap = ((m.body_h as f32 * 0.05).round() as i32).max(1);
    let mut y = m.body_y + 2 + pad;

    if !v.subject.is_empty() {
        let subject_px = ((m.body_h as f32 * 0.135).round() as u32).max(7);
        let slh = p.fonts.line_height(subject_px, true);
        let clipped = p.fonts.clip(v.subject, subject_px, true, iw);
        p.text(&clipped, subject_px, true, t.text, ix, y, None);
        y += slh + small_gap;
    }
    let label_px = ((m.body_h as f32 * 0.105).round() as u32).max(6);
    let label_lh = p.fonts.line_height(label_px, false);
    if y + label_lh <= bottom + 1 {
        let clipped = p.fonts.clip(tr(v.lang, Str::SvcOtpLabel), label_px, false, iw);
        p.text(&clipped, label_px, false, t.dim, ix, y, None);
        y += label_lh + small_gap;
    }

    let box_h = ((bottom - y).max(1) as f32 * 0.55).round() as i32;
    let box_h = box_h.max(12.min((bottom - y).max(1))).clamp(1, (bottom - y).max(1));
    let box_border = t.primary;
    p.rect(ix, y, iw, box_h, box_border);
    p.rect(ix + 1, y + 1, iw - 2, box_h - 2, t.surface_alt);
    let code_px = ((box_h as f32 * 0.58).round() as u32).max(7);
    let clh = p.fonts.line_height(code_px, true);
    let cpad = ((box_h as f32 * 0.25).round() as i32).max(3);
    let shown = if v.code.is_empty() { "______".to_string() } else { v.code.to_string() };
    let shown = p.fonts.clip(&shown, code_px, true, (iw - 2 * cpad).max(1));
    let color = if v.code.is_empty() { t.dim } else { t.text };
    p.text(&shown, code_px, true, color, ix + cpad, y + (box_h - clh) / 2, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{DARK, LIGHT};

    fn entries() -> Vec<ListEntry<'static>> {
        vec![
            ListEntry { kind: "proxmox", name: "Homelab", address: "https://pve.example.test:8006" },
            ListEntry { kind: "homeassistant", name: "Maison", address: "https://ha.example.test" },
            ListEntry { kind: "truenas", name: "NAS", address: "https://nas.example.test" },
        ]
    }

    fn render(w: i32, h: i32, theme: ThemeKind, f: impl FnOnce(&mut Canvas, &Fonts)) -> Canvas {
        let fonts = Fonts::fallback();
        let mut c = Canvas::new(w, h, 0);
        f(&mut c, &fonts);
        assert_eq!((c.w, c.h), (w, h));
        assert_eq!(c.to_rgb565().len(), (w * h) as usize * 2);
        let _ = theme;
        c
    }

    #[test]
    fn kind_titles_and_colours() {
        assert_eq!(kind_title("proxmox"), "Proxmox");
        assert_eq!(kind_title(" HomeAssistant "), "Home Assistant");
        assert_eq!(kind_title("home_assistant"), "Home Assistant");
        assert_eq!(kind_title("TRUENAS"), "TrueNAS");
        assert_eq!(kind_title("pihole"), "Pihole");
        assert_eq!(kind_title(""), "");
        assert_ne!(kind_color(&DARK, "proxmox"), kind_color(&DARK, "homeassistant"));
        assert_ne!(kind_color(&DARK, "truenas"), kind_color(&DARK, "homeassistant"));
    }

    #[test]
    fn services_list_draws_on_both_screens_in_every_theme_and_language() {
        let list = entries();
        for (w, h) in [(320, 170), (320, 240), (160, 85)] {
            for theme in [ThemeKind::Dark, ThemeKind::Light] {
                for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                    for selected in [0, 1, 3, 99] {
                        for armed in [false, true] {
                            let v = ServicesView { lang, theme, entries: &list, selected, armed_delete: armed, notice: None };
                            let c = render(w, h, theme, |c, f| draw_services(c, f, &v));
                            assert_eq!(c.get(0, 0), Some(theme.theme().background), "{w}x{h} {lang:?} {selected}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn services_list_selection_arming_empty_and_notice_change_the_pixels() {
        let list = entries();
        let base = ServicesView { lang: Lang::En, theme: ThemeKind::Dark, entries: &list, selected: 0, armed_delete: false, notice: None };
        let a = render(320, 170, ThemeKind::Dark, |c, f| draw_services(c, f, &base));
        let moved = ServicesView { selected: 2, ..base };
        let b = render(320, 170, ThemeKind::Dark, |c, f| draw_services(c, f, &moved));
        assert_ne!(a.to_rgb565(), b.to_rgb565());
        let armed = ServicesView { armed_delete: true, ..base };
        let c = render(320, 170, ThemeKind::Dark, |c, f| draw_services(c, f, &armed));
        assert_ne!(a.to_rgb565(), c.to_rgb565());
        // armed uses the down colour on the row and the footer label
        let px: Vec<u32> = (0..170 * 320).map(|i| c.get(i % 320, i / 320).unwrap()).collect();
        assert!(px.contains(&DARK.down));
        // the "+ Add" row is the last selection and looks different from the first service
        let add = ServicesView { selected: list.len(), ..base };
        let d = render(320, 170, ThemeKind::Dark, |c, f| draw_services(c, f, &add));
        assert_ne!(a.to_rgb565(), d.to_rgb565());
        // empty list + notice
        let none: [ListEntry; 0] = [];
        let empty = ServicesView { entries: &none, selected: 0, notice: None, ..base };
        let e = render(320, 240, ThemeKind::Dark, |c, f| draw_services(c, f, &empty));
        let notice = ServicesView { entries: &none, selected: 0, notice: Some("services.json: boom"), ..base };
        let g = render(320, 240, ThemeKind::Dark, |c, f| draw_services(c, f, &notice));
        assert_ne!(e.to_rgb565(), g.to_rgb565());
        // long list scrolls to the selection without panicking and shows a different page near the end
        let many: Vec<ListEntry> =
            (0..12).map(|_| ListEntry { kind: "proxmox", name: "Node", address: "https://node.example.test" }).collect();
        let top = ServicesView { entries: &many, selected: 0, ..base };
        let end = ServicesView { entries: &many, selected: many.len(), ..base };
        let ct = render(320, 170, ThemeKind::Dark, |c, f| draw_services(c, f, &top));
        let ce = render(320, 170, ThemeKind::Dark, |c, f| draw_services(c, f, &end));
        assert_ne!(ct.to_rgb565(), ce.to_rgb565());
    }

    #[test]
    fn form_draws_in_every_state_and_focus_changes_the_pixels() {
        for (w, h) in [(320, 170), (320, 240), (160, 85), (40, 24)] {
            for theme in [ThemeKind::Dark, ThemeKind::Light] {
                for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                    for focus in 0..FORM_FIELDS {
                        let v = FormView {
                            lang,
                            theme,
                            editing: focus % 2 == 1,
                            kind: focus % KIND_LABELS.len(),
                            name: "Homelab",
                            address: "https://pve.example.test:8006",
                            user: "admin@pam",
                            secret: "********",
                            mode: focus % MODE_COUNT,
                            insecure: focus % 2 == 0,
                            focus,
                            error: None,
                        };
                        let c = render(w, h, theme, |c, f| draw_service_form(c, f, &v));
                        assert_eq!(c.get(0, 0), Some(theme.theme().background), "{w}x{h} {lang:?} {focus}");
                    }
                }
            }
        }
    }

    #[test]
    fn form_focus_error_and_button_change_the_pixels() {
        let base = FormView {
            lang: Lang::En,
            theme: ThemeKind::Dark,
            editing: false,
            kind: 0,
            name: "Homelab",
            address: "https://pve.example.test:8006",
            user: "admin@pam",
            secret: "***",
            mode: 0,
            insecure: true,
            focus: FIELD_NAME,
            error: None,
        };
        let a = render(320, 170, ThemeKind::Dark, |c, f| draw_service_form(c, f, &base));
        let b = render(320, 170, ThemeKind::Dark, |c, f| draw_service_form(c, f, &FormView { focus: FIELD_SECRET, ..base }));
        assert_ne!(a.to_rgb565(), b.to_rgb565());
        let button = render(320, 170, ThemeKind::Dark, |c, f| draw_service_form(c, f, &FormView { focus: FIELD_CONNECT, ..base }));
        assert_ne!(a.to_rgb565(), button.to_rgb565());
        // the focused Connect button is filled with the primary colour
        let px: Vec<u32> = (0..170 * 320).map(|i| button.get(i % 320, i / 320).unwrap()).collect();
        assert!(px.contains(&DARK.primary));
        let error = render(320, 170, ThemeKind::Dark, |c, f| draw_service_form(c, f, &FormView { error: Some(Str::SvcErrName), ..base }));
        assert_ne!(a.to_rgb565(), error.to_rgb565());
        let px: Vec<u32> = (0..170 * 320).map(|i| error.get(i % 320, i / 320).unwrap()).collect();
        assert!(px.contains(&DARK.down));
        // the stars are drawn as text: with the real fonts a longer mask changes the pixels
        if let Ok(fonts) = Fonts::load(Lang::En) {
            let mut one = Canvas::new(320, 170, 0);
            draw_service_form(&mut one, &fonts, &base);
            let mut many = Canvas::new(320, 170, 0);
            draw_service_form(&mut many, &fonts, &FormView { secret: "********", ..base });
            assert_ne!(one.to_rgb565(), many.to_rgb565(), "more stars change the value drawn");
        }
    }

    #[test]
    fn status_card_uses_connecting_success_and_failure_colours() {
        for (w, h) in [(320, 170), (320, 240)] {
            for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                for (kind, color) in
                    [(StatusKind::Connecting, DARK.accent), (StatusKind::Success, DARK.ok), (StatusKind::Failure, DARK.down)]
                {
                    let v = StatusView {
                        lang,
                        theme: ThemeKind::Dark,
                        kind,
                        title: "title",
                        subject: "Proxmox · Homelab",
                        address: "https://pve.example.test:8006",
                        message: "a note that can wrap on several lines when it is long enough to need it",
                    };
                    let c = render(w, h, ThemeKind::Dark, |c, f| draw_service_status(c, f, &v));
                    let px: Vec<u32> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter_map(|(x, y)| c.get(x, y)).collect();
                    assert!(px.contains(&color), "{w}x{h} {lang:?} {kind:?} missing {color:06x}");
                }
            }
        }
    }

    #[test]
    fn status_and_otp_survive_empty_text_and_tiny_canvas() {
        for kind in [StatusKind::Connecting, StatusKind::Success, StatusKind::Failure] {
            let v = StatusView { lang: Lang::Zh, theme: ThemeKind::Light, kind, title: "", subject: "", address: "", message: "" };
            let c = render(320, 240, ThemeKind::Light, |c, f| draw_service_status(c, f, &v));
            assert_eq!(c.get(0, 0), Some(LIGHT.background));
            let _ = render(32, 18, ThemeKind::Light, |c, f| draw_service_status(c, f, &v));
        }
        let otp = OtpView { lang: Lang::Fr, theme: ThemeKind::Dark, subject: "Proxmox · Homelab", code: "" };
        // the code is drawn as text: with the real fonts typing digits changes the pixels
        if let Ok(fonts) = Fonts::load(Lang::Fr) {
            let mut empty = Canvas::new(320, 170, 0);
            draw_otp(&mut empty, &fonts, &otp);
            let mut typed = Canvas::new(320, 170, 0);
            draw_otp(&mut typed, &fonts, &OtpView { code: "123456", ..otp });
            assert_ne!(empty.to_rgb565(), typed.to_rgb565());
        }
        for (w, h) in [(320, 240), (80, 48)] {
            for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                let v = OtpView { lang, ..otp };
                let c = render(w, h, ThemeKind::Dark, |c, f| draw_otp(c, f, &v));
                assert_eq!(c.get(0, 0), Some(DARK.background));
            }
        }
    }
}
