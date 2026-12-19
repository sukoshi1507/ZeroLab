// SPDX-License-Identifier: MIT
//! The screens of the app and their navigation: the dashboard, the detail of one widget and the connection report.
//! Also turns a demo tile into a fictional test report, without touching the network.

use std::time::{Duration, Instant};

use zerolab_core::config::WidgetConfig;
use zerolab_core::diagnose::{Advice, Outcome, Step, TestReport};
use zerolab_core::widget::{ActionInfo, Health, WidgetState};
use zerolab_ui::report::draw_report;
use zerolab_ui::tiles::{page_of, paginate, Page};
use zerolab_ui::{draw, draw_detail, tr, Entry, Fonts, Lang, Mode, Painter, Str, ThemeKind, View};
use zerostack_platform::Canvas;

use crate::keymap::{self, Action};
use crate::picker_flow::PickerFlow;
use crate::services_flow::ServicesFlow;

/// A widget action with `confirm` waits this long for the same key to be pressed again.
pub const ACTION_CONFIRM_WINDOW: Duration = Duration::from_secs(3);
/// A finished action keeps its Ok/Err band on screen this long.
pub const ACTION_RESULT_WINDOW: Duration = Duration::from_secs(3);

/// The first press of a widget action asking for a double press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingAction {
    pub index: usize,
    pub id: &'static str,
    pub key: char,
    pub at: Instant,
}

/// Tone of the short band shown over the dashboard/detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    /// Waiting for the second press.
    Confirm,
    Ok,
    Err,
}

/// A short message shown in a band for three seconds (confirmation or action result).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub text: String,
    pub kind: AlertKind,
    pub expires: Instant,
}

/// The i18n label of a widget action, from its id (or its label when the id is not known).
pub fn action_label(id: &str, label: &str) -> Str {
    match id.trim() {
        "pause5" => Str::ActionPause5,
        "pause60" => Str::ActionPause60,
        "toggle_alt_speed" => Str::ActionToggleAltSpeed,
        "enable" => {
            if label.to_ascii_lowercase().contains("protection") {
                Str::ActionEnableProtection
            } else {
                Str::ActionEnableBlocking
            }
        }
        _ => match label.trim() {
            "pause 5 min" => Str::ActionPause5,
            "pause 1 h" => Str::ActionPause60,
            "enable blocking" => Str::ActionEnableBlocking,
            "enable protection" => Str::ActionEnableProtection,
            "toggle alt speeds" => Str::ActionToggleAltSpeed,
            _ => Str::ActionGeneric,
        },
    }
}

/// Key cap text: the enable action is Shift+E so plain E keeps toggling the external screen.
fn action_cap(key: char) -> &'static str {
    match key.to_ascii_uppercase() {
        'P' => "P",
        'O' => "O",
        'E' => "Shift+E",
        'A' => "A",
        _ => "?",
    }
}

/// Translated confirmation message for a double-press action.
pub fn action_confirm_text(lang: Lang, key: char, label: &str) -> String {
    tr(lang, Str::ActionConfirm).replace("{key}", action_cap(key)).replace("{label}", label)
}

/// Translated Ok/Err result band text.
pub fn action_result_text(lang: Lang, ok: bool, message: &str) -> String {
    let template = if ok { tr(lang, Str::ActionOk) } else { tr(lang, Str::ActionErr) };
    template.replace("{msg}", message)
}

/// Where the app currently is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    Dashboard,
    Detail {
        scroll: usize,
    },
    Report {
        report: TestReport,
        back: ReportBack,
        index: usize,
    },
    /// Asking whether the external panel shows the picture (first activation).
    Confirm,
    /// The Services wizard (list, form, two-factor prompt, connecting, result); its state is in `app.services`.
    Services,
    /// The Home Assistant entity picker; its state is in `app.picker`.
    Picker,
}

/// Where Esc on the report goes back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportBack {
    Dashboard,
    Detail { scroll: usize },
}

impl ReportBack {
    fn into_screen(self) -> Screen {
        match self {
            ReportBack::Dashboard => Screen::Dashboard,
            ReportBack::Detail { scroll } => Screen::Detail { scroll },
        }
    }
}

/// What the caller has to do after an action: keep going, quit, start a connection test, switch the external screen,
/// answer the external screen confirmation, or open the Services wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Quit,
    Test,
    ToggleExternal,
    Confirm(bool),
    /// S on the dashboard: the caller loads `services.json` and creates the Services flow.
    Services,
    /// P on a Home Assistant widget: the caller opens the entity picker for the selected slot.
    Picker,
    /// Run one widget action on the poller thread; carries the i18n label for demo feedback.
    Perform {
        index: usize,
        id: &'static str,
        label: Str,
    },
}

/// All the app's state: settings, selection, screen, and each slot's configuration for the connection test.
pub struct App {
    pub lang: Lang,
    pub theme: ThemeKind,
    pub mode: Mode,
    pub selected: usize,
    pub help: bool,
    pub h: i32,
    pub screen: Screen,
    pub configs: Vec<Option<WidgetConfig>>,
    /// Available actions of each slot (empty when actions are disabled or for demo/error tiles).
    pub actions: Vec<Vec<ActionInfo>>,
    /// First press of an action that asks for a double press, within three seconds.
    pub pending: Option<PendingAction>,
    /// Confirmation or Ok/Err band shown over the dashboard/detail.
    pub alert: Option<Alert>,
    /// Short message shown over the dashboard after a fallback (external panel unavailable, ...).
    pub notice: Option<String>,
    /// The Services wizard's state, drawn while `screen` is `Screen::Services`.
    pub services: ServicesFlow,
    /// The entity picker's state, drawn while `screen` is `Screen::Picker`.
    pub picker: PickerFlow,
}

impl App {
    pub fn new(lang: Lang, theme: ThemeKind, mode: Mode, h: i32, configs: Vec<Option<WidgetConfig>>) -> Self {
        Self {
            lang,
            theme,
            mode,
            selected: 0,
            help: false,
            h,
            screen: Screen::Dashboard,
            configs,
            actions: Vec::new(),
            pending: None,
            alert: None,
            notice: None,
            services: ServicesFlow::new(None, String::new(), None),
            picker: PickerFlow::empty(),
        }
    }

    /// Shows a widget action result (or a demo answer) for three seconds.
    pub fn show_action_result(&mut self, lang: Lang, result: Result<String, String>, now: Instant) {
        let (ok, text) = match result {
            Ok(message) => (true, action_result_text(lang, true, &message)),
            Err(message) => (false, action_result_text(lang, false, &message)),
        };
        self.pending = None;
        self.alert = Some(Alert { text, kind: if ok { AlertKind::Ok } else { AlertKind::Err }, expires: now + ACTION_RESULT_WINDOW });
    }

    /// Expires the double-press window and the three-second bands; true when something changed on screen.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if let Some(pending) = self.pending {
            let elapsed = now.checked_duration_since(pending.at).unwrap_or_default();
            if elapsed > ACTION_CONFIRM_WINDOW {
                self.pending = None;
                changed = true;
            }
        }
        if let Some(alert) = &self.alert {
            if now >= alert.expires {
                self.alert = None;
                changed = true;
            }
        }
        changed
    }

    /// The selected slot, clamped to the entries that exist; `None` when there are no entries.
    pub fn selected_index(&self, count: usize) -> Option<usize> {
        (count > 0).then(|| self.selected.min(count - 1))
    }

    /// Pages of the dashboard for the current mode and screen height (named pages from `app.configs`).
    pub fn pages(&self, count: usize) -> Vec<Page> {
        let names: Vec<Option<&str>> =
            (0..count).map(|i| self.configs.get(i).and_then(|c| c.as_ref()).and_then(|c| c.page_name())).collect();
        paginate(&names, self.mode, self.h)
    }

    /// Global index of the first tile of `page` (1-based), clamped to the last page; `None` when there is no tile.
    pub fn page_start(&self, count: usize, page: usize) -> Option<usize> {
        let pages = self.pages(count);
        let last = pages.len().checked_sub(1)?;
        pages[page.saturating_sub(1).min(last)].indices.first().copied()
    }

    /// Shows a finished test report for slot `index`; Esc returns to `back`.
    pub fn show_report(&mut self, report: TestReport, back: ReportBack, index: usize) {
        self.help = false;
        self.screen = Screen::Report { report, back, index };
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tag {
    Dashboard,
    Detail(usize),
    Report,
    Confirm,
    Services,
    Picker,
}

fn screen_tag(screen: &Screen) -> Tag {
    match screen {
        Screen::Dashboard => Tag::Dashboard,
        Screen::Detail { scroll } => Tag::Detail(*scroll),
        Screen::Report { .. } => Tag::Report,
        Screen::Confirm => Tag::Confirm,
        Screen::Services => Tag::Services,
        Screen::Picker => Tag::Picker,
    }
}

/// Applies one key action: returns what the caller must do next and whether the screen changed.
pub fn apply(app: &mut App, action: Action, states: &[WidgetState]) -> (Flow, bool) {
    apply_at(app, action, states, Instant::now())
}

/// Same as [`apply`] with an explicit clock (used by tests for the double-press window).
pub fn apply_at(app: &mut App, action: Action, states: &[WidgetState], now: Instant) -> (Flow, bool) {
    match screen_tag(&app.screen) {
        Tag::Dashboard => apply_dashboard(app, action, states, now),
        Tag::Detail(scroll) => apply_detail(app, action, states, scroll, now),
        Tag::Report => apply_report(app, action),
        Tag::Confirm => match action {
            Action::Enter => (Flow::Confirm(true), false),
            Action::Escape | Action::ToggleExternal => (Flow::Confirm(false), false),
            _ => (Flow::Continue, false),
        },
        // The Services wizard takes raw keys in `main` (typing must not hit the arrow remapping); `apply` is a no-op.
        Tag::Services => (Flow::Continue, false),
        // Same for the entity picker: its filter field takes raw keys.
        Tag::Picker => (Flow::Continue, false),
    }
}

/// Runs a widget action when the slot offers one on `key`. A `confirm` action asks for a second press of the
/// same key within three seconds and shows the translated confirmation band until then.
fn try_widget_action(app: &mut App, index: usize, key: char, now: Instant) -> Option<(Flow, bool)> {
    let info = *app.actions.get(index)?.iter().find(|info| info.key.eq_ignore_ascii_case(&key))?;
    let label = action_label(info.id, info.label);
    if info.confirm {
        let confirmed = app.pending.is_some_and(|pending| {
            pending.index == index
                && pending.id == info.id
                && now.checked_duration_since(pending.at).is_some_and(|elapsed| elapsed <= ACTION_CONFIRM_WINDOW)
        });
        if confirmed {
            app.pending = None;
            app.alert = None;
            return Some((Flow::Perform { index, id: info.id, label }, true));
        }
        app.pending = Some(PendingAction { index, id: info.id, key: info.key, at: now });
        app.alert = Some(Alert {
            text: action_confirm_text(app.lang, info.key, tr(app.lang, label)),
            kind: AlertKind::Confirm,
            expires: now + ACTION_CONFIRM_WINDOW,
        });
        return Some((Flow::Continue, true));
    }
    app.pending = None;
    app.alert = None;
    Some((Flow::Perform { index, id: info.id, label }, false))
}

/// True when the slot's configuration is a Home Assistant widget (the only kind with an entity picker).
fn is_homeassistant(app: &App, index: usize) -> bool {
    app.configs
        .get(index)
        .and_then(|c| c.as_ref())
        .is_some_and(|cfg| matches!(cfg.kind.trim().to_ascii_lowercase().as_str(), "homeassistant" | "home_assistant"))
}

fn apply_dashboard(app: &mut App, action: Action, states: &[WidgetState], now: Instant) -> (Flow, bool) {
    if app.help {
        return match action {
            Action::Escape | Action::ToggleHelp => {
                app.help = false;
                (Flow::Continue, true)
            }
            Action::ToggleTheme => {
                app.theme = app.theme.next();
                (Flow::Continue, true)
            }
            Action::ToggleLang => {
                app.lang = app.lang.next();
                (Flow::Continue, true)
            }
            _ => (Flow::Continue, false),
        };
    }
    match action {
        Action::Up | Action::Down | Action::Left | Action::Right => {
            let pages = app.pages(states.len());
            match keymap::move_selection_paged(app.mode, app.selected, states.len(), &pages, action) {
                Some(next) => {
                    app.selected = next;
                    (Flow::Continue, true)
                }
                None => (Flow::Continue, false),
            }
        }
        Action::NextPage | Action::PrevPage | Action::Select(_) => {
            let pages = app.pages(states.len());
            if states.is_empty() {
                return (Flow::Continue, false);
            }
            let last = states.len() - 1;
            let current = page_of(&pages, app.selected.min(last)).unwrap_or(0);
            let target_page = match action {
                Action::NextPage if pages.len() > 1 => Some((current + 1) % pages.len()),
                Action::PrevPage if pages.len() > 1 => Some((current + pages.len() - 1) % pages.len()),
                // 1-9 go to page N; an unknown page (or the page already shown) changes nothing.
                Action::Select(page) if page < pages.len() && page != current => Some(page),
                _ => None,
            };
            let Some(target_page) = target_page else { return (Flow::Continue, false) };
            let Some(target) = pages[target_page].indices.first().copied() else { return (Flow::Continue, false) };
            let changed = target != app.selected;
            app.selected = target;
            (Flow::Continue, changed)
        }
        Action::Enter => match app.selected_index(states.len()) {
            Some(index) => {
                app.selected = index;
                app.screen = Screen::Detail { scroll: 0 };
                (Flow::Continue, true)
            }
            None => (Flow::Continue, false),
        },
        Action::Test => match app.selected_index(states.len()) {
            Some(_) => (Flow::Test, false),
            None => (Flow::Continue, false),
        },
        Action::Escape => (Flow::Quit, false),
        Action::ToggleExternal => (Flow::ToggleExternal, false),
        Action::ToggleMode => {
            app.mode = app.mode.next();
            (Flow::Continue, true)
        }
        Action::ToggleTheme => {
            app.theme = app.theme.next();
            (Flow::Continue, true)
        }
        Action::ToggleLang => {
            app.lang = app.lang.next();
            (Flow::Continue, true)
        }
        Action::ToggleHelp => {
            app.help = true;
            (Flow::Continue, true)
        }
        Action::Refresh => (Flow::Continue, false),
        Action::Services => (Flow::Services, false),
        Action::Picker => {
            if let Some(index) = app.selected_index(states.len()) {
                if let Some(outcome) = try_widget_action(app, index, 'P', now) {
                    return outcome;
                }
            }
            match app.selected_index(states.len()) {
                Some(index) if is_homeassistant(app, index) => (Flow::Picker, false),
                _ => (Flow::Continue, false),
            }
        }
        Action::WidgetKey(key) => match app.selected_index(states.len()) {
            Some(index) => try_widget_action(app, index, key, now).unwrap_or((Flow::Continue, false)),
            None => (Flow::Continue, false),
        },
    }
}

fn apply_detail(app: &mut App, action: Action, states: &[WidgetState], scroll: usize, now: Instant) -> (Flow, bool) {
    let Some(index) = app.selected_index(states.len()) else {
        app.screen = Screen::Dashboard;
        return (Flow::Continue, true);
    };
    match action {
        Action::Up | Action::Down => {
            let max = detail_max_scroll(&states[index], app.h);
            let current = scroll.min(max);
            let next = if action == Action::Down { (current + 1).min(max) } else { current.saturating_sub(1) };
            if next != scroll {
                app.screen = Screen::Detail { scroll: next };
                (Flow::Continue, true)
            } else {
                (Flow::Continue, false)
            }
        }
        Action::Escape => {
            app.screen = Screen::Dashboard;
            (Flow::Continue, true)
        }
        Action::Test => (Flow::Test, false),
        Action::Picker => {
            if let Some(outcome) = try_widget_action(app, index, 'P', now) {
                outcome
            } else if is_homeassistant(app, index) {
                (Flow::Picker, false)
            } else {
                (Flow::Continue, false)
            }
        }
        Action::WidgetKey(key) => try_widget_action(app, index, key, now).unwrap_or((Flow::Continue, false)),
        Action::ToggleExternal => (Flow::ToggleExternal, false),
        Action::ToggleTheme => {
            app.theme = app.theme.next();
            (Flow::Continue, true)
        }
        Action::ToggleLang => {
            app.lang = app.lang.next();
            (Flow::Continue, true)
        }
        _ => (Flow::Continue, false),
    }
}

fn apply_report(app: &mut App, action: Action) -> (Flow, bool) {
    match action {
        Action::Escape => {
            let back = match &app.screen {
                Screen::Report { back, .. } => *back,
                _ => ReportBack::Dashboard,
            };
            app.screen = back.into_screen();
            (Flow::Continue, true)
        }
        Action::ToggleExternal => (Flow::ToggleExternal, false),
        Action::ToggleTheme => {
            app.theme = app.theme.next();
            (Flow::Continue, true)
        }
        Action::ToggleLang => {
            app.lang = app.lang.next();
            (Flow::Continue, true)
        }
        _ => (Flow::Continue, false),
    }
}

/// Draws the current screen: dashboard (or its help), detail of the selected widget, or the connection report.
pub fn draw_screen(canvas: &mut Canvas, fonts: &Fonts, app: &App, names: &[String], states: &[WidgetState]) {
    let count = names.len().min(states.len());
    match &app.screen {
        Screen::Dashboard => draw_dashboard(canvas, fonts, app, names, states),
        Screen::Detail { scroll } => match app.selected_index(count) {
            Some(index) => {
                draw_detail(canvas, fonts, &states[index], &names[index], *scroll, app.theme, app.lang);
                draw_detail_actions_footer(canvas, fonts, app, index);
            }
            None => draw_dashboard(canvas, fonts, app, names, states),
        },
        Screen::Report { report, index, .. } => match names.get(*index) {
            Some(name) => draw_report(canvas, fonts, report, name, app.theme, app.lang),
            None => draw_dashboard(canvas, fonts, app, names, states),
        },
        Screen::Confirm => draw_confirm(canvas, fonts, app),
        Screen::Services => app.services.draw(canvas, fonts, app.lang, app.theme),
        Screen::Picker => app.picker.draw(canvas, fonts, app.lang, app.theme),
    }
    if matches!(app.screen, Screen::Dashboard | Screen::Detail { .. }) {
        if let Some(alert) = &app.alert {
            let t = app.theme.theme();
            let color = match alert.kind {
                AlertKind::Confirm => t.warn,
                AlertKind::Ok => t.ok,
                AlertKind::Err => t.down,
            };
            draw_band(canvas, fonts, app, &alert.text, color);
        }
    }
}

/// Rows the detail screen keeps showing when a widget has actions: the actions first in the footer.
fn draw_detail_actions_footer(canvas: &mut Canvas, fonts: &Fonts, app: &App, index: usize) {
    let Some(actions) = app.actions.get(index).map(Vec::as_slice) else { return };
    if actions.is_empty() {
        return;
    }
    let mut p = Painter::new(canvas, fonts, app.theme.theme());
    let mut hints: Vec<(&str, Str)> = actions.iter().map(|info| (action_cap(info.key), action_label(info.id, info.label))).collect();
    hints.push(("↑↓", Str::HintScroll));
    hints.push(("K", Str::HintTest));
    hints.push(("Esc", Str::HintBack));
    p.footer(&hints, app.lang);
}

/// The confirmation question shown on the built-in screen on the first activation of the external panel: the same
/// family frame, title bar and footer as every other screen, with the question in a surface card between them.
pub fn draw_confirm(canvas: &mut Canvas, fonts: &Fonts, app: &App) {
    let lang = app.lang;
    let t = app.theme.theme();
    let (w, h) = (canvas.w.max(1), canvas.h.max(1));
    canvas.fill_rect(0, 0, w, h, t.background);
    let mut p = Painter::new(canvas, fonts, t);
    p.frame();
    p.bar(tr(lang, Str::ConfirmTitle), "", lang.code());
    p.footer(&[("Enter", Str::ConfirmYes), ("Esc", Str::ConfirmNo)], lang);

    let (card_x, card_y, card_w, card_h) = p.body();
    p.card(card_x, card_y, card_w, card_h, t.accent, t.surface);
    let pad = ((card_h as f32 * 0.10).round() as i32).max(3);
    let inner_x = card_x + 1 + pad;
    let inner_w = (card_w - 2 - 2 * pad).max(1);
    let inner_h = (card_h - 2 - 2 * pad).max(1);
    let q_px = ((card_h as f32 * 0.16).round() as u32).clamp(6, 16);
    let question = tr(lang, Str::ConfirmQuestion);
    let lines = fonts.wrap(question, q_px, true, inner_w);
    let lh = fonts.line_height(q_px, true).max(1);
    let total_h = lines.len() as i32 * lh;
    let mut y = card_y + 1 + pad + ((inner_h - total_h) / 2).max(0);
    for line in &lines {
        if y + lh > card_y + card_h - 1 - pad {
            break;
        }
        p.text_centered(line, q_px, true, t.text, inner_x, y, inner_w, lh);
        y += lh;
    }
}

/// A short message over the bottom of the dashboard (fallback notice).
fn draw_notice(canvas: &mut Canvas, fonts: &Fonts, app: &App, text: &str) {
    let color = app.theme.theme().down;
    draw_band(canvas, fonts, app, text, color);
}

/// A band drawn over the lower part of the screen in `color` (fallback notice, confirmation or result).
fn draw_band(canvas: &mut Canvas, fonts: &Fonts, app: &App, text: &str, color: zerostack_platform::Rgb) {
    let t = app.theme.theme();
    let (w, h) = (canvas.w.max(1), canvas.h.max(1));
    let lw = (((w.min(h)) as f32 * 0.008).round() as i32).max(1);
    let mx = ((w as f32 * 0.022).round() as i32).max(lw);
    let box_h = ((h as f32 * 0.13).round() as i32).max(12);
    let box_w = (w - 2 * mx).max(1);
    let y = h - mx - box_h;
    canvas.fill_rounded(mx, y, box_w, box_h, color);
    canvas.fill_rounded(mx + lw * 2, y + lw * 2, box_w - 4 * lw, box_h - 4 * lw, t.bar);
    let px = ((box_h as f32 * 0.48).round() as u32).max(6);
    let lh = fonts.line_height(px, false);
    let pad = ((box_w as f32 * 0.03).round() as i32).max(2);
    let shown = fonts.clip(text, px, false, (box_w - 2 * pad).max(1));
    fonts.draw(canvas, &shown, mx + pad, y + (box_h - lh) / 2, px, false, t.text);
}

fn draw_dashboard(canvas: &mut Canvas, fonts: &Fonts, app: &App, names: &[String], states: &[WidgetState]) {
    let entries: Vec<Entry> = names
        .iter()
        .zip(states.iter())
        .enumerate()
        .map(|(i, (name, state))| {
            let page = app.configs.get(i).and_then(|c| c.as_ref()).and_then(|c| c.page_name());
            Entry::new(name, state).with_page(page)
        })
        .collect();
    let view = View { lang: app.lang, theme: app.theme, mode: app.mode, selected: app.selected, entries: &entries, help: app.help };
    draw(canvas, fonts, &view);
    if let Some(notice) = &app.notice {
        draw_notice(canvas, fonts, app, notice);
    }
}

/// Number of lines the detail screen shows, including the fallback made of `main` and `detail`.
pub fn detail_line_count(state: &WidgetState) -> usize {
    if state.lines.is_empty() {
        usize::from(!state.main.is_empty()) + usize::from(!state.detail.is_empty())
    } else {
        state.lines.len()
    }
}

/// Number of detail rows visible for a canvas of height `h` (same layout formula as `draw_detail`).
pub fn detail_visible_lines(h: i32) -> usize {
    let h = h.max(1);
    let my = ((h as f32 * 0.028).round() as i32).max(1);
    let header_h = ((h as f32 * 0.135).round() as i32).max(4);
    let footer_h = ((h as f32 * 0.095).round() as i32).max(4);
    let gap = ((h as f32 * 0.02).round() as i32).max(1);
    let content_y = my + header_h + gap;
    let content_h = (h - my - footer_h - gap - content_y).max(1);
    let row_h = ((content_h as f32 * 0.185).round() as i32).max(6);
    let row_gap = ((row_h as f32 * 0.16).round() as i32).max(1);
    let step = row_h + row_gap;
    (((content_h + row_gap) / step).max(1)) as usize
}

/// Highest useful scroll index: no further than the row that makes the last page full.
pub fn detail_max_scroll(state: &WidgetState, h: i32) -> usize {
    detail_line_count(state).saturating_sub(detail_visible_lines(h))
}

/// A fictional connection report for a demo tile: healthy passes, warning fails the answer, down fails the connection.
pub fn demo_report(state: &WidgetState) -> TestReport {
    let pass = |label: &str| Step { label: label.to_string(), outcome: Outcome::Pass };
    match state.health {
        Health::Ok => TestReport { steps: vec![pass("config"), pass("dns+connect"), pass("réponse")], advice: None },
        Health::Warn => TestReport {
            steps: vec![
                pass("config"),
                pass("dns+connect"),
                Step { label: "réponse".to_string(), outcome: Outcome::Fail("HTTP 503".into()) },
            ],
            advice: Some(Advice::Other("HTTP 503".into())),
        },
        Health::Down => TestReport {
            steps: vec![
                pass("config"),
                Step { label: "dns+connect".to_string(), outcome: Outcome::Fail("connection refused".into()) },
                Step { label: "réponse".to_string(), outcome: Outcome::Skipped },
            ],
            advice: Some(Advice::Refused),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use zerolab_core::widget::Line;
    use zerolab_ui::style::DARK;

    fn state_with_lines(n: usize) -> WidgetState {
        WidgetState {
            health: Health::Ok,
            main: "12 ms".into(),
            detail: "HTTP 200".into(),
            lines: (0..n).map(|i| Line { text: format!("line {i}"), health: Health::Ok }).collect(),
        }
    }

    fn states() -> Vec<WidgetState> {
        vec![state_with_lines(8), state_with_lines(2), state_with_lines(0), state_with_lines(5)]
    }

    fn app(configs: Vec<Option<WidgetConfig>>) -> App {
        App::new(Lang::En, ThemeKind::Dark, Mode::Grid, 170, configs)
    }

    #[test]
    fn dashboard_enters_detail_and_escape_walks_back_then_quits() {
        let s = states();
        let mut a = app(vec![None; s.len()]);
        assert_eq!(apply(&mut a, Action::ToggleHelp, &s), (Flow::Continue, true));
        assert!(a.help);
        assert_eq!(apply(&mut a, Action::Escape, &s), (Flow::Continue, true));
        assert!(!a.help);
        assert_eq!(apply(&mut a, Action::Escape, &s), (Flow::Quit, false));
        assert_eq!(apply(&mut a, Action::ToggleTheme, &s), (Flow::Continue, true));
        assert_eq!(a.theme, ThemeKind::Light);
        assert_eq!(apply(&mut a, Action::ToggleMode, &s), (Flow::Continue, true));
        assert_eq!(a.mode, Mode::List);
        // 1-9 are pages, not tiles: one page here, so any page key changes nothing.
        assert_eq!(apply(&mut a, Action::Select(0), &s), (Flow::Continue, false));
        assert_eq!(apply(&mut a, Action::Select(1), &s), (Flow::Continue, false));
        assert_eq!(apply(&mut a, Action::Select(9), &s), (Flow::Continue, false));
        assert_eq!(a.selected, 0);
        assert_eq!(apply(&mut a, Action::Down, &s), (Flow::Continue, true));
        assert_eq!(a.selected, 1);
        assert_eq!(apply(&mut a, Action::Enter, &s), (Flow::Continue, true));
        assert_eq!(a.screen, Screen::Detail { scroll: 0 });
        assert_eq!(apply(&mut a, Action::Escape, &s), (Flow::Continue, true));
        assert_eq!(a.screen, Screen::Dashboard);
        assert_eq!(a.selected, 1);
    }

    #[test]
    fn tab_and_page_keys_paginate_and_wrap() {
        // 14 entries at 320x170: three grid pages of 6, 6 and 2.
        let s: Vec<WidgetState> = (0..14).map(|_| state_with_lines(1)).collect();
        let mut a = app(vec![None; s.len()]);
        assert_eq!(a.pages(s.len()).iter().map(Page::len).collect::<Vec<_>>(), [6, 6, 2]);
        assert_eq!(apply(&mut a, Action::NextPage, &s), (Flow::Continue, true));
        assert_eq!(a.selected, 6);
        assert_eq!(apply(&mut a, Action::NextPage, &s), (Flow::Continue, true));
        assert_eq!(a.selected, 12);
        assert_eq!(apply(&mut a, Action::NextPage, &s), (Flow::Continue, true));
        assert_eq!(a.selected, 0, "Tab wraps to the first page");
        assert_eq!(apply(&mut a, Action::PrevPage, &s), (Flow::Continue, true));
        assert_eq!(a.selected, 12, "the previous page wraps backwards");
        assert_eq!(apply(&mut a, Action::Select(1), &s), (Flow::Continue, true));
        assert_eq!(a.selected, 6);
        assert_eq!(apply(&mut a, Action::Select(2), &s), (Flow::Continue, true));
        assert_eq!(a.selected, 12);
        assert_eq!(apply(&mut a, Action::Select(8), &s), (Flow::Continue, false), "no ninth page");
        assert_eq!(a.selected, 12);
        // The current page key is a no-op, even when the selection is not its first tile.
        a.selected = 7;
        assert_eq!(apply(&mut a, Action::Select(1), &s), (Flow::Continue, false));
        assert_eq!(a.selected, 7);
        // One page: Tab, Shift+Tab and 1-9 do nothing.
        let one = states();
        let mut b = app(vec![None; one.len()]);
        assert_eq!(apply(&mut b, Action::NextPage, &one), (Flow::Continue, false));
        assert_eq!(apply(&mut b, Action::PrevPage, &one), (Flow::Continue, false));
        assert_eq!(apply(&mut b, Action::Select(0), &one), (Flow::Continue, false));
        assert_eq!(b.selected, 0);
        // No entries at all.
        let mut empty = app(Vec::new());
        assert_eq!(apply(&mut empty, Action::NextPage, &[]), (Flow::Continue, false));
    }

    #[test]
    fn named_pages_come_first_then_automatic_pages() {
        let config = zerolab_core::config::parse_config(
            r#"{"widgets":[
                {"type":"http","name":"a","url":"http://a.test","page":"Réseau"},
                {"type":"http","name":"b","url":"http://b.test"},
                {"type":"http","name":"c","url":"http://c.test","page":"Maison"},
                {"type":"http","name":"d","url":"http://d.test","page":"Réseau"},
                {"type":"http","name":"e","url":"http://e.test"},
                {"type":"http","name":"f","url":"http://f.test","page":"Maison"},
                {"type":"http","name":"g","url":"http://g.test"},
                {"type":"http","name":"h","url":"http://h.test"}
            ]}"#,
        )
        .unwrap();
        let configs: Vec<Option<WidgetConfig>> = config.widgets.into_iter().map(Some).collect();
        let s: Vec<WidgetState> = (0..8).map(|_| state_with_lines(1)).collect();
        let mut a = App::new(Lang::En, ThemeKind::Dark, Mode::Grid, 170, configs);
        let pages = a.pages(s.len());
        assert_eq!(pages.iter().map(|p| p.name.as_deref()).collect::<Vec<_>>(), [Some("Réseau"), Some("Maison"), None]);
        assert_eq!(pages.iter().map(|p| p.indices.clone()).collect::<Vec<_>>(), [vec![0, 3], vec![2, 5], vec![1, 4, 6, 7]]);
        // Page 2 starts on the global index of its first tile (2), not on the page-local slot 0.
        assert_eq!(apply(&mut a, Action::Select(1), &s), (Flow::Continue, true));
        assert_eq!(a.selected, 2);
        // Arrows cross the page edges in display order.
        assert_eq!(apply(&mut a, Action::Right, &s), (Flow::Continue, true));
        assert_eq!(a.selected, 5);
        assert_eq!(apply(&mut a, Action::Right, &s), (Flow::Continue, true));
        assert_eq!(a.selected, 1, "next page, first slot");
        assert_eq!(apply(&mut a, Action::Left, &s), (Flow::Continue, true));
        assert_eq!(a.selected, 5);
        let names: Vec<String> = ["a", "b", "c", "d", "e", "f", "g", "h"].iter().map(|n| n.to_string()).collect();
        let fonts = Fonts::fallback();
        for h in [170, 240] {
            a.h = h;
            let mut c = Canvas::new(320, h, 0);
            draw_screen(&mut c, &fonts, &a, &names, &s);
            assert_eq!(c.get(0, 0), Some(DARK.background));
        }
    }

    #[test]
    fn detail_report_help_and_actions_keep_the_global_selection() {
        let s: Vec<WidgetState> = (0..14).map(|_| state_with_lines(2)).collect();
        let mut a = app(vec![None; s.len()]);
        a.selected = 8; // third row of the second grid page
        assert_eq!(a.selected_index(s.len()), Some(8));
        a.actions = vec![Vec::new(); s.len()];
        a.actions[8] = vec![ActionInfo { id: "enable", key: 'E', label: "enable blocking", confirm: false }];
        // Enter opens the detail of the global tile, not of slot 2 of the page.
        assert_eq!(apply(&mut a, Action::Enter, &s), (Flow::Continue, true));
        assert_eq!(a.screen, Screen::Detail { scroll: 0 });
        assert_eq!(apply(&mut a, Action::WidgetKey('E'), &s).0, Flow::Perform { index: 8, id: "enable", label: Str::ActionEnableBlocking });
        assert_eq!(apply(&mut a, Action::Escape, &s), (Flow::Continue, true));
        assert_eq!(a.selected, 8);
        // The report is attached to the same global index.
        a.show_report(demo_report(&s[8]), ReportBack::Dashboard, 8);
        assert!(matches!(a.screen, Screen::Report { index: 8, .. }));
        assert_eq!(apply(&mut a, Action::Escape, &s), (Flow::Continue, true));
        assert_eq!(a.screen, Screen::Dashboard);
        // Help opens on the current page and leaves the global selection untouched.
        assert_eq!(apply(&mut a, Action::ToggleHelp, &s), (Flow::Continue, true));
        assert!(a.help);
        assert_eq!(apply(&mut a, Action::Escape, &s), (Flow::Continue, true));
        assert!(!a.help);
        assert_eq!(a.selected, 8);
    }

    #[test]
    fn detail_arrows_scroll_within_the_lines_and_escape_returns() {
        let s = states();
        let mut a = app(vec![None; s.len()]);
        assert_eq!(apply(&mut a, Action::Enter, &s), (Flow::Continue, true));
        assert_eq!(a.screen, Screen::Detail { scroll: 0 });
        assert_eq!(apply(&mut a, Action::Up, &s), (Flow::Continue, false));
        let max = detail_max_scroll(&s[0], 170);
        assert!(max > 0, "8 lines do not fit in 4 rows");
        for step in 1..=max {
            assert_eq!(apply(&mut a, Action::Down, &s), (Flow::Continue, true), "down {step}");
            assert_eq!(a.screen, Screen::Detail { scroll: step });
        }
        assert_eq!(apply(&mut a, Action::Down, &s), (Flow::Continue, false));
        assert_eq!(apply(&mut a, Action::Up, &s), (Flow::Continue, true));
        assert_eq!(a.screen, Screen::Detail { scroll: max - 1 });
        assert_eq!(apply(&mut a, Action::Escape, &s), (Flow::Continue, true));
        assert_eq!(a.screen, Screen::Dashboard);
        // a widget with no detail lines has nothing to scroll
        a.selected = 2;
        assert_eq!(apply(&mut a, Action::Enter, &s), (Flow::Continue, true));
        assert_eq!(apply(&mut a, Action::Down, &s), (Flow::Continue, false));
    }

    #[test]
    fn c_asks_for_a_test_on_the_dashboard_and_in_the_detail() {
        let s = states();
        let mut a = app(vec![None; s.len()]);
        assert_eq!(apply(&mut a, Action::Test, &s), (Flow::Test, false));
        assert_eq!(apply(&mut a, Action::Enter, &s), (Flow::Continue, true));
        assert_eq!(apply(&mut a, Action::Down, &s), (Flow::Continue, true));
        assert_eq!(a.screen, Screen::Detail { scroll: 1 });
        assert_eq!(apply(&mut a, Action::Test, &s), (Flow::Test, false));
        let report = demo_report(&s[0]);
        a.show_report(report, ReportBack::Detail { scroll: 1 }, 0);
        assert_eq!(apply(&mut a, Action::Test, &s), (Flow::Continue, false));
        assert_eq!(apply(&mut a, Action::Escape, &s), (Flow::Continue, true));
        assert_eq!(a.screen, Screen::Detail { scroll: 1 });
        // no widget: nothing to test or open
        let mut empty = app(Vec::new());
        assert_eq!(apply(&mut empty, Action::Test, &[]), (Flow::Continue, false));
        assert_eq!(apply(&mut empty, Action::Enter, &[]), (Flow::Continue, false));
    }

    #[test]
    fn p_opens_the_picker_only_on_a_home_assistant_widget_from_the_dashboard_and_the_detail() {
        let s = states();
        let ha = WidgetConfig { kind: "homeassistant".into(), name: "HA".into(), ..WidgetConfig::default() };
        let other = WidgetConfig { kind: "http".into(), name: "Site".into(), ..WidgetConfig::default() };
        let mut a = app(vec![Some(other), Some(ha.clone())]);
        assert_eq!(apply(&mut a, Action::Picker, &s), (Flow::Continue, false), "not a Home Assistant widget");
        a.selected = 1;
        assert_eq!(apply(&mut a, Action::Picker, &s), (Flow::Picker, false), "dashboard");
        assert_eq!(apply(&mut a, Action::Enter, &s), (Flow::Continue, true));
        assert_eq!(apply(&mut a, Action::Picker, &s), (Flow::Picker, false), "detail");
        // the picker screen itself ignores dashboard actions (raw keys are handled in main)
        a.picker = PickerFlow::demo();
        a.screen = Screen::Picker;
        assert_eq!(apply(&mut a, Action::Escape, &s), (Flow::Continue, false));
        assert_eq!(apply(&mut a, Action::Picker, &s), (Flow::Continue, false));
        let names = vec!["NAS".to_string(), "HA".to_string()];
        let fonts = Fonts::fallback();
        for (w, h) in [(320, 170), (320, 240)] {
            let mut c = Canvas::new(w, h, 0);
            draw_screen(&mut c, &fonts, &a, &names, &s);
            assert_eq!(c.get(0, 0), Some(DARK.background));
        }
        // demo tiles and missing configs never open the picker
        let mut demo = app(vec![None; s.len()]);
        demo.selected = 0;
        assert_eq!(apply(&mut demo, Action::Picker, &s), (Flow::Continue, false));
        let mut short = app(Vec::new());
        assert_eq!(apply(&mut short, Action::Picker, &[]), (Flow::Continue, false));
    }

    #[test]
    fn demo_reports_are_fictional_and_cover_pass_fail_and_skip() {
        let ok = WidgetState { health: Health::Ok, main: "12 ms".into(), detail: "HTTP 200".into(), lines: Vec::new() };
        let warn = WidgetState { health: Health::Warn, main: "88 %".into(), detail: "storage".into(), lines: Vec::new() };
        let down = WidgetState::down("unreachable");
        let r_ok = demo_report(&ok);
        assert_eq!(r_ok.steps.len(), 3);
        assert!(r_ok.steps.iter().all(|s| s.outcome == Outcome::Pass));
        assert!(r_ok.advice.is_none());
        let r_warn = demo_report(&warn);
        assert!(r_warn.steps.iter().any(|s| matches!(s.outcome, Outcome::Fail(_))));
        assert!(r_warn.advice.is_some());
        let r_down = demo_report(&down);
        assert_eq!(r_down.steps[1].outcome, Outcome::Fail("connection refused".into()));
        assert_eq!(r_down.steps[2].outcome, Outcome::Skipped);
        assert_eq!(r_down.advice, Some(Advice::Refused));
    }

    #[test]
    fn detail_visibility_matches_both_screens() {
        assert_eq!(detail_visible_lines(170), 4);
        assert_eq!(detail_visible_lines(240), 4);
        assert_eq!(detail_line_count(&WidgetState::down("")), 1);
        assert_eq!(detail_line_count(&WidgetState::down("why")), 2);
        assert_eq!(detail_max_scroll(&state_with_lines(8), 170), 4);
        assert_eq!(detail_max_scroll(&state_with_lines(2), 170), 0);
    }

    #[test]
    fn e_toggles_the_external_screen_and_the_confirmation_answers_enter_and_escape() {
        let s = states();
        let mut a = app(vec![None; s.len()]);
        // E works from the dashboard, the detail and the report
        assert_eq!(apply(&mut a, Action::ToggleExternal, &s), (Flow::ToggleExternal, false));
        assert_eq!(apply(&mut a, Action::Enter, &s), (Flow::Continue, true));
        assert_eq!(apply(&mut a, Action::ToggleExternal, &s), (Flow::ToggleExternal, false));
        a.show_report(demo_report(&s[0]), ReportBack::Dashboard, 0);
        assert_eq!(apply(&mut a, Action::ToggleExternal, &s), (Flow::ToggleExternal, false));
        // the confirmation screen only answers Enter and Esc/E; other keys are ignored
        a.screen = Screen::Confirm;
        assert_eq!(apply(&mut a, Action::Down, &s), (Flow::Continue, false));
        assert_eq!(apply(&mut a, Action::ToggleTheme, &s), (Flow::Continue, false));
        assert_eq!(apply(&mut a, Action::Enter, &s), (Flow::Confirm(true), false));
        assert_eq!(apply(&mut a, Action::Escape, &s), (Flow::Confirm(false), false));
        assert_eq!(apply(&mut a, Action::ToggleExternal, &s), (Flow::Confirm(false), false));
        // every language draws the confirmation without panicking
        let fonts = Fonts::fallback();
        for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
            a.lang = lang;
            let mut c = Canvas::new(320, 170, 0);
            draw_confirm(&mut c, &fonts, &a);
            let colors: HashSet<u32> = (0..170).flat_map(|y| (0..320).map(move |x| (x, y))).filter_map(|(x, y)| c.get(x, y)).collect();
            assert!(colors.len() > 2, "{lang:?}");
        }
    }

    #[test]
    fn widget_actions_confirm_on_a_double_press_and_show_results() {
        let s = states();
        let pihole = vec![
            ActionInfo { id: "pause5", key: 'P', label: "pause 5 min", confirm: true },
            ActionInfo { id: "pause60", key: 'O', label: "pause 1 h", confirm: true },
            ActionInfo { id: "enable", key: 'E', label: "enable blocking", confirm: false },
        ];
        let mut a = app(vec![None; s.len()]);
        a.actions = vec![pihole, Vec::new(), Vec::new(), Vec::new()];
        let now = Instant::now();
        // Dashboard P: first press only asks for confirmation in the band.
        let (flow, changed) = apply_at(&mut a, Action::Picker, &s, now);
        assert_eq!((flow, changed), (Flow::Continue, true));
        let alert = a.alert.as_ref().expect("confirmation band");
        assert_eq!(alert.kind, AlertKind::Confirm);
        assert_eq!(alert.text, "press P again for: pause 5 min");
        assert_eq!(a.pending.map(|p| (p.index, p.id)), Some((0, "pause5")));
        // Second press within 3 s runs the action.
        let (flow, changed) = apply_at(&mut a, Action::Picker, &s, now + Duration::from_secs(1));
        assert_eq!(flow, Flow::Perform { index: 0, id: "pause5", label: Str::ActionPause5 });
        assert!(changed);
        assert!(a.pending.is_none() && a.alert.is_none());
        // A press after more than 3 s starts the confirmation again.
        assert_eq!(apply_at(&mut a, Action::WidgetKey('O'), &s, now), (Flow::Continue, true));
        let late = now + Duration::from_millis(3_100);
        assert_eq!(apply_at(&mut a, Action::WidgetKey('O'), &s, late), (Flow::Continue, true));
        let soon = late + Duration::from_millis(100);
        assert_eq!(
            apply_at(&mut a, Action::WidgetKey('O'), &s, soon).0,
            Flow::Perform { index: 0, id: "pause60", label: Str::ActionPause60 }
        );
        // Keys not offered by the selected widget do nothing.
        assert_eq!(apply_at(&mut a, Action::WidgetKey('A'), &s, now), (Flow::Continue, false));
        // Enable (Shift+E) needs no confirmation, on the dashboard and in the detail; plain E stays external.
        assert_eq!(
            apply_at(&mut a, Action::WidgetKey('E'), &s, now).0,
            Flow::Perform { index: 0, id: "enable", label: Str::ActionEnableBlocking }
        );
        assert_eq!(apply(&mut a, Action::Enter, &s), (Flow::Continue, true));
        assert_eq!(
            apply_at(&mut a, Action::WidgetKey('E'), &s, now).0,
            Flow::Perform { index: 0, id: "enable", label: Str::ActionEnableBlocking }
        );
        assert_eq!(apply(&mut a, Action::ToggleExternal, &s), (Flow::ToggleExternal, false));
        // A widget without allowed actions ignores O, A and Shift+E.
        let mut plain = app(vec![None; s.len()]);
        assert_eq!(apply_at(&mut plain, Action::WidgetKey('O'), &s, now), (Flow::Continue, false));
        assert_eq!(apply_at(&mut plain, Action::WidgetKey('A'), &s, now), (Flow::Continue, false));
        assert_eq!(apply_at(&mut plain, Action::WidgetKey('E'), &s, now), (Flow::Continue, false));
        // Results show for 3 s in the band, translated with an Ok/Err tone.
        a.show_action_result(Lang::En, Ok("alt speed limits toggled".into()), now);
        let alert = a.alert.as_ref().expect("result band");
        assert_eq!(alert.kind, AlertKind::Ok);
        assert_eq!(alert.text, "OK: alt speed limits toggled");
        assert!(!a.tick(now + Duration::from_secs(2)));
        assert!(a.alert.is_some());
        assert!(a.tick(now + Duration::from_secs(3)));
        assert!(a.alert.is_none());
        a.show_action_result(Lang::Fr, Err("refused".into()), now);
        let alert = a.alert.as_ref().expect("error band");
        assert_eq!((alert.kind, alert.text.as_str()), (AlertKind::Err, "échec : refused"));
        assert!(a.tick(now + Duration::from_secs(4)), "expired bands clear on tick");
    }

    #[test]
    fn action_labels_and_footer_are_translated_and_drawn_on_both_screens() {
        let s = states();
        let names: Vec<String> = ["NAS", "Pi-hole", "Proxmox", "Routeur"].iter().map(|n| n.to_string()).collect();
        let fonts = Fonts::fallback();
        let mut a = app(vec![None; s.len()]);
        a.screen = Screen::Detail { scroll: 0 };
        let mut without = Canvas::new(320, 170, 0);
        draw_screen(&mut without, &fonts, &a, &names, &s);
        a.actions = vec![
            vec![
                ActionInfo { id: "pause5", key: 'P', label: "pause 5 min", confirm: true },
                ActionInfo { id: "pause60", key: 'O', label: "pause 1 h", confirm: true },
                ActionInfo { id: "enable", key: 'E', label: "enable blocking", confirm: false },
            ],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        ];
        for (w, h) in [(320, 170), (320, 240)] {
            a.h = h;
            for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                a.lang = lang;
                let mut c = Canvas::new(w, h, 0);
                draw_screen(&mut c, &fonts, &a, &names, &s);
                assert_eq!(c.get(0, 0), Some(DARK.background));
                a.show_action_result(lang, Ok("ok".into()), Instant::now());
                let mut with_band = Canvas::new(w, h, 0);
                draw_screen(&mut with_band, &fonts, &a, &names, &s);
                assert_ne!(c.to_rgb565(), with_band.to_rgb565(), "result band visible {w}x{h} {lang:?}");
                a.alert = None;
            }
        }
        let mut with_actions = Canvas::new(320, 170, 0);
        draw_screen(&mut with_actions, &fonts, &a, &names, &s);
        assert_ne!(without.to_rgb565(), with_actions.to_rgb565(), "detail footer shows the actions");
        for (id, label, want) in [
            ("pause5", "pause 5 min", Str::ActionPause5),
            ("pause60", "pause 1 h", Str::ActionPause60),
            ("enable", "enable blocking", Str::ActionEnableBlocking),
            ("enable", "enable protection", Str::ActionEnableProtection),
            ("toggle_alt_speed", "toggle alt speeds", Str::ActionToggleAltSpeed),
        ] {
            assert_eq!(action_label(id, label), want);
        }
    }

    #[test]
    fn report_and_detail_draw_on_both_screens() {
        let s = states();
        let names: Vec<String> = ["NAS", "Pi-hole", "Proxmox", "Routeur"].iter().map(|n| n.to_string()).collect();
        let fonts = Fonts::fallback();
        for (w, h) in [(320, 170), (320, 240)] {
            let mut a = app(vec![None; s.len()]);
            a.h = h;
            a.screen = Screen::Detail { scroll: 2 };
            let mut c = Canvas::new(w, h, 0);
            draw_screen(&mut c, &fonts, &a, &names, &s);
            assert_eq!(c.get(0, 0), Some(ThemeKind::Dark.theme().background));
            for health in [Health::Ok, Health::Warn, Health::Down] {
                let sample = WidgetState { health, main: "x".into(), detail: "y".into(), lines: Vec::new() };
                a.show_report(demo_report(&sample), ReportBack::Detail { scroll: 2 }, 0);
                let mut c = Canvas::new(w, h, 0);
                draw_screen(&mut c, &fonts, &a, &names, &s);
                assert_eq!(c.get(0, 0), Some(DARK.background));
            }
        }
    }
}
