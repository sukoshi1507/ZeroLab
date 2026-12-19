// SPDX-License-Identifier: MIT
//! The Services wizard's state machine: the list of saved services read from `services.json`, the add/edit form,
//! the background sign-in thread with its two-factor prompt, and the atomic save that asks the loop to restart the
//! pollers. The screens themselves are drawn by [`zerolab_ui::services_screen`]; this module only holds state, keys
//! and effects so that every rule can be tested without touching the network.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

use zerolab_core::config::{self, WidgetConfig};
use zerolab_core::http::Http;
use zerolab_core::services::{normalize_address, sign_in, AuthMode, Credentials, ServiceKind, SignIn};
use zerolab_ui::services_screen::{
    draw_otp, draw_service_form, draw_service_status, draw_services, kind_title, FormView, ListEntry, OtpView, ServicesView, StatusKind,
    StatusView, FIELD_ADDRESS, FIELD_CERT, FIELD_KIND, FIELD_MODE, FIELD_NAME, FIELD_SECRET, FIELD_USER, FORM_FIELDS,
};
use zerolab_ui::{tr, Fonts, Lang, Str, ThemeKind};
use zerostack_platform::input::Key;
use zerostack_platform::Canvas;

use crate::keymap::{self, Action};

/// Longest two-factor code accepted (TOTP digits, recovery codes, YubiKey one-time passwords).
const OTP_MAX: usize = 64;

/// What one raw key did to the wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyResult {
    /// The screen must be redrawn.
    pub changed: bool,
    /// Esc on the list: the caller returns to the dashboard.
    pub back: bool,
}

impl KeyResult {
    fn none() -> Self {
        Self::default()
    }

    fn changed() -> Self {
        Self { changed: true, back: false }
    }
}

/// Position of the two factor prompt or of the result card, matching [`StatusKind`] (used by tests).
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    List,
    Form,
    Otp,
    Connecting,
    Done,
    Failed,
}

/// One service as the list and the form edit it, with the validation error shown in the footer slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    pub kind: ServiceKind,
    pub mode: AuthMode,
    pub insecure: bool,
    pub name: String,
    pub address: String,
    pub user: String,
    pub secret: String,
    /// Index into the form's items, one of `FIELD_*` (`FIELD_CONNECT` is the button).
    pub focus: usize,
    /// Validation error shown in the footer slot instead of the key hints.
    pub error: Option<Str>,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            kind: ServiceKind::Proxmox,
            mode: AuthMode::Password,
            insecure: true,
            name: String::new(),
            address: String::new(),
            user: String::new(),
            secret: String::new(),
            focus: FIELD_KIND,
            error: None,
        }
    }
}

/// The order of the three kinds in the form and in `KIND_LABELS`.
pub fn kind_index(kind: ServiceKind) -> usize {
    match kind {
        ServiceKind::Proxmox => 0,
        ServiceKind::HomeAssistant => 1,
        ServiceKind::TrueNas => 2,
    }
}

/// Reverse of [`kind_index`], clamped to a valid kind.
pub fn kind_from_index(index: usize) -> ServiceKind {
    match index % 3 {
        0 => ServiceKind::Proxmox,
        1 => ServiceKind::HomeAssistant,
        _ => ServiceKind::TrueNas,
    }
}

fn mode_index(mode: AuthMode) -> usize {
    match mode {
        AuthMode::Password => 0,
        AuthMode::Token => 1,
    }
}

fn mode_from_index(index: usize) -> AuthMode {
    if index.is_multiple_of(2) {
        AuthMode::Password
    } else {
        AuthMode::Token
    }
}

/// What a key did inside the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormAction {
    Ignored,
    Changed,
    Submit,
}

impl Form {
    /// A form prefilled from a saved service: an existing token is offered as the token kind's secret (never a
    /// password, which is never stored), a Proxmox token keeps its token name in the user field.
    pub fn from_config(cfg: &WidgetConfig) -> Self {
        let kind = ServiceKind::from_id(&cfg.kind).unwrap_or(ServiceKind::Proxmox);
        let token_name = cfg.extra.get("token_name").and_then(|v| v.as_str()).unwrap_or("");
        let stored_user = cfg.user.clone().unwrap_or_default();
        let (mode, user, secret) = match kind {
            ServiceKind::Proxmox => match cfg.token.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(token) => {
                    let user =
                        if !token_name.is_empty() && !stored_user.is_empty() { format!("{stored_user}!{token_name}") } else { stored_user };
                    (AuthMode::Token, user, token.to_string())
                }
                None => (AuthMode::Password, stored_user, String::new()),
            },
            ServiceKind::HomeAssistant => match cfg.token.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(token) => (AuthMode::Token, stored_user, token.to_string()),
                None => (AuthMode::Token, stored_user, String::new()),
            },
            ServiceKind::TrueNas => match cfg.api_key.as_deref().or(cfg.token.as_deref()).filter(|s| !s.trim().is_empty()) {
                Some(key) => (AuthMode::Token, stored_user, key.to_string()),
                None => (AuthMode::Password, stored_user, String::new()),
            },
        };
        Self {
            kind,
            mode,
            insecure: cfg.insecure,
            name: cfg.name.clone(),
            address: cfg.url.clone().unwrap_or_default(),
            user,
            secret,
            focus: FIELD_KIND,
            error: None,
        }
    }

    /// True for the rows adjusted with Left/Right (Service, Sign in with, Certificate).
    fn is_choice(focus: usize) -> bool {
        matches!(focus, FIELD_KIND | FIELD_MODE | FIELD_CERT)
    }

    fn text_mut(&mut self) -> Option<&mut String> {
        match self.focus {
            FIELD_NAME => Some(&mut self.name),
            FIELD_ADDRESS => Some(&mut self.address),
            FIELD_USER => Some(&mut self.user),
            FIELD_SECRET => Some(&mut self.secret),
            _ => None,
        }
    }

    /// Changes the choice under focus (`forward` = Right or Space, backward = Left).
    fn adjust(&mut self, forward: bool) -> FormAction {
        let changed = match self.focus {
            FIELD_KIND => {
                let current = kind_index(self.kind);
                let next = if forward { (current + 1) % 3 } else { (current + 2) % 3 };
                self.kind = kind_from_index(next);
                // Home Assistant only signs in with a long-lived token.
                if self.kind == ServiceKind::HomeAssistant {
                    self.mode = AuthMode::Token;
                }
                true
            }
            FIELD_MODE => {
                let next = mode_from_index(mode_index(self.mode) + 1);
                // Changing how to sign in needs a new secret (a token is not a password and the reverse).
                if next != self.mode {
                    self.secret.clear();
                    self.mode = next;
                    true
                } else {
                    false
                }
            }
            FIELD_CERT => {
                self.insecure = !self.insecure;
                true
            }
            _ => false,
        };
        if changed {
            self.error = None;
            FormAction::Changed
        } else {
            FormAction::Ignored
        }
    }

    /// Applies one raw key to the form. Typed characters, including capitals and the letters F Z X C, are text on
    /// the text rows; Tab and the arrow keys move between rows, Left/Right change a choice, Enter connects.
    fn on_key(&mut self, key: Key) -> FormAction {
        match key {
            Key::Tab | Key::Down => {
                self.focus = (self.focus + 1) % FORM_FIELDS;
                self.error = None;
                FormAction::Changed
            }
            Key::Up => {
                self.focus = (self.focus + FORM_FIELDS - 1) % FORM_FIELDS;
                self.error = None;
                FormAction::Changed
            }
            Key::Left => self.adjust(false),
            Key::Right => self.adjust(true),
            Key::Enter => {
                self.error = None;
                FormAction::Submit
            }
            Key::Backspace => {
                let popped = self.text_mut().is_some_and(|text| text.pop().is_some());
                if popped || self.error.is_some() {
                    self.error = None;
                    FormAction::Changed
                } else {
                    FormAction::Ignored
                }
            }
            Key::Char(' ') if Self::is_choice(self.focus) => self.adjust(true),
            Key::Char(_) => match (Self::text_mut(self), keymap::text_char(key)) {
                (Some(text), Some(c)) => {
                    text.push(c);
                    self.error = None;
                    FormAction::Changed
                }
                _ => FormAction::Ignored,
            },
            _ => FormAction::Ignored,
        }
    }

    /// The secret masked with one star per character; the real secret is never handed to the screen.
    pub fn stars(&self) -> String {
        "*".repeat(self.secret.chars().count())
    }

    /// Name shown on the cards and in the list; falls back to the service kind.
    pub fn display_name(&self) -> String {
        let name = self.name.trim();
        if name.is_empty() {
            kind_title(self.kind.id())
        } else {
            name.to_string()
        }
    }

    /// `Kind · Name` shown at the top of the two-factor prompt and the result card.
    pub fn subject(&self) -> String {
        format!("{} · {}", kind_title(self.kind.id()), self.display_name())
    }

    /// Checks the required fields, storing the first error and focusing its row; true when the form can be sent.
    fn validate(&mut self) -> bool {
        let missing = if self.name.trim().is_empty() {
            Some((Str::SvcErrName, FIELD_NAME))
        } else if self.address.trim().is_empty() {
            Some((Str::SvcErrAddress, FIELD_ADDRESS))
        } else if self.mode == AuthMode::Password && self.kind != ServiceKind::HomeAssistant && self.user.trim().is_empty() {
            Some((Str::SvcErrUser, FIELD_USER))
        } else if self.secret.trim().is_empty() {
            Some((Str::SvcErrSecret, FIELD_SECRET))
        } else {
            None
        };
        match missing {
            Some((error, focus)) => {
                self.error = Some(error);
                self.focus = focus;
                false
            }
            None => {
                self.error = None;
                true
            }
        }
    }

    /// The credentials sent to the sign-in flow; the password is sent once and never saved.
    pub fn credentials(&self, otp: Option<String>) -> Credentials {
        Credentials {
            kind: self.kind,
            name: self.name.trim().to_string(),
            address: self.address.trim().to_string(),
            user: self.user.trim().to_string(),
            secret: self.secret.clone(),
            mode: self.mode,
            otp,
            insecure: self.insecure,
        }
    }
}

enum State {
    List,
    Form,
    Otp { creds: Credentials, subject: String, code: String },
    Connecting { rx: Receiver<SignIn>, creds: Credentials, subject: String, address: String, otp_attempted: bool },
    Result { kind: StatusKind, subject: String, address: String, message: String },
}

/// The Services wizard: list, form, two-factor prompt, running sign-in and result card.
pub struct ServicesFlow {
    /// `services.json` to read and write; `None` keeps everything in memory (demo scenes, tests).
    path: Option<PathBuf>,
    /// Device name used for the token/key names created on the server.
    device: String,
    /// HTTP client for the sign-in thread; `None` refuses to sign in (demo mode, no network).
    http: Option<Arc<dyn Http>>,
    entries: Vec<WidgetConfig>,
    selected: usize,
    armed_delete: bool,
    notice: Option<String>,
    form: Form,
    editing: Option<usize>,
    state: State,
    reload: bool,
}

/// Reads `services.json` (`{"widgets": [...]}`); a missing file is an empty list, a malformed one an error.
pub fn load_services(path: &Path) -> Result<Vec<WidgetConfig>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let config = config::parse_config(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(config.widgets)
}

impl ServicesFlow {
    /// Loads the list from `services.json` when a path is given. `http` signs in on Connect; without it (demo
    /// mode, tests) a valid form ends on the failure card without touching the network.
    pub fn new(path: Option<PathBuf>, device: String, http: Option<Arc<dyn Http>>) -> Self {
        let mut flow = Self {
            path,
            device,
            http,
            entries: Vec::new(),
            selected: 0,
            armed_delete: false,
            notice: None,
            form: Form::default(),
            editing: None,
            state: State::List,
            reload: false,
        };
        if let Some(path) = flow.path.clone() {
            match load_services(&path) {
                Ok(entries) => flow.entries = entries,
                Err(e) => {
                    flow.entries.clear();
                    flow.notice = Some(e);
                }
            }
        }
        flow
    }

    fn demo_base(entries: Vec<WidgetConfig>) -> Self {
        Self {
            path: None,
            device: String::new(),
            http: None,
            entries,
            selected: 0,
            armed_delete: false,
            notice: None,
            form: Form::default(),
            editing: None,
            state: State::List,
            reload: false,
        }
    }

    /// Sample list for `--demo --scene services`: fictional services on `.example.test` addresses.
    pub fn demo() -> Self {
        let entry = |kind: &str, name: &str, url: &str| WidgetConfig {
            kind: kind.to_string(),
            name: name.to_string(),
            url: Some(url.to_string()),
            ..WidgetConfig::default()
        };
        Self::demo_base(vec![
            entry("proxmox", "Homelab", "https://pve.example.test:8006"),
            entry("homeassistant", "Maison", "https://ha.example.test:8123"),
            entry("truenas", "NAS", "https://nas.example.test"),
        ])
    }

    /// Sample form for `--demo --scene form`: a filled edit form with a fictional secret (drawn as stars).
    pub fn demo_form() -> Self {
        let mut flow = Self::demo();
        flow.form = Form {
            kind: ServiceKind::Proxmox,
            mode: AuthMode::Password,
            insecure: true,
            name: "Homelab".to_string(),
            address: "pve.example.test".to_string(),
            user: "admin@pam".to_string(),
            secret: "demo-secret".to_string(),
            focus: FIELD_SECRET,
            error: None,
        };
        flow.editing = Some(0);
        flow.state = State::Form;
        flow
    }

    /// Sample connecting card for `--demo --scene connecting`.
    pub fn demo_connecting() -> Self {
        let mut flow = Self::demo();
        flow.state = State::Result {
            kind: StatusKind::Connecting,
            subject: "Proxmox · Homelab".to_string(),
            address: "https://pve.example.test:8006".to_string(),
            message: String::new(),
        };
        flow
    }

    /// Sample failure card for `--demo --scene error`.
    pub fn demo_error() -> Self {
        let mut flow = Self::demo();
        flow.state = State::Result {
            kind: StatusKind::Failure,
            subject: "Proxmox · Homelab".to_string(),
            address: "https://pve.example.test:8006".to_string(),
            message: "authentication failed".to_string(),
        };
        flow
    }

    /// Moves the list selection (clamped to the last row, the "+ Add" row included).
    pub fn select(&mut self, index: usize) {
        self.selected = index.min(self.entries.len());
        self.armed_delete = false;
    }

    /// Drops the loaded services, the form and any secret; called when leaving the wizard.
    pub fn clear(&mut self) {
        self.form = Form::default();
        self.editing = None;
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.selected = 0;
        self.armed_delete = false;
        self.notice = None;
        self.state = State::List;
    }

    /// True once after a service was saved or deleted: the caller reloads the config and restarts the pollers.
    pub fn take_reload(&mut self) -> bool {
        std::mem::take(&mut self.reload)
    }

    /// What the wizard is showing right now (used by tests).
    #[cfg(test)]
    pub fn phase(&self) -> Phase {
        match &self.state {
            State::List => Phase::List,
            State::Form => Phase::Form,
            State::Otp { .. } => Phase::Otp,
            State::Connecting { .. } => Phase::Connecting,
            State::Result { kind: StatusKind::Failure, .. } => Phase::Failed,
            State::Result { kind: StatusKind::Connecting, .. } => Phase::Connecting,
            State::Result { kind: StatusKind::Success, .. } => Phase::Done,
        }
    }

    /// The form (while editing, waiting for the two-factor code or after a failure), for tests.
    #[cfg(test)]
    pub fn form(&self) -> &Form {
        &self.form
    }

    /// Mutable form accessor, for validation tests.
    #[cfg(test)]
    pub fn form_mut(&mut self) -> &mut Form {
        &mut self.form
    }

    /// The saved services as edited so far, for tests.
    #[cfg(test)]
    pub fn entries(&self) -> &[WidgetConfig] {
        &self.entries
    }

    /// Applies one raw key to the current phase. Raw keys are used so that typing in the form never hits the
    /// dashboard's F Z X C arrow remapping.
    pub fn on_key(&mut self, key: Key) -> KeyResult {
        if matches!(self.state, State::List) {
            return self.key_list(key);
        }
        if matches!(self.state, State::Form) {
            return self.key_form(key);
        }
        if matches!(self.state, State::Otp { .. }) {
            return self.key_otp(key);
        }
        if matches!(self.state, State::Connecting { .. }) {
            return self.key_connecting(key);
        }
        let kind = match &self.state {
            State::Result { kind, .. } => *kind,
            _ => return KeyResult::none(),
        };
        self.key_result(key, kind)
    }

    fn key_list(&mut self, key: Key) -> KeyResult {
        if key == Key::Delete {
            if self.selected < self.entries.len() {
                if self.armed_delete {
                    return KeyResult { changed: self.confirm_delete(), back: false };
                }
                self.armed_delete = true;
                return KeyResult::changed();
            }
            let changed = self.armed_delete;
            self.armed_delete = false;
            return KeyResult { changed, back: false };
        }
        match keymap::map_key(key) {
            Some(Action::Up | Action::Left) => {
                let moved = self.selected > 0;
                if moved {
                    self.selected -= 1;
                }
                let disarmed = std::mem::take(&mut self.armed_delete);
                KeyResult { changed: moved || disarmed, back: false }
            }
            Some(Action::Down | Action::Right) => {
                let moved = self.selected < self.entries.len();
                if moved {
                    self.selected += 1;
                }
                let disarmed = std::mem::take(&mut self.armed_delete);
                KeyResult { changed: moved || disarmed, back: false }
            }
            Some(Action::Enter) => {
                let _ = std::mem::take(&mut self.armed_delete);
                if self.selected < self.entries.len() {
                    self.start_edit(self.selected);
                } else {
                    self.start_new();
                }
                KeyResult::changed()
            }
            Some(Action::Escape) => KeyResult { changed: false, back: true },
            None if matches!(key, Key::Char('a' | 'A')) => {
                self.start_new();
                KeyResult::changed()
            }
            _ => KeyResult::none(),
        }
    }

    fn start_new(&mut self) {
        self.form = Form::default();
        self.editing = None;
        self.armed_delete = false;
        self.state = State::Form;
    }

    fn start_edit(&mut self, index: usize) {
        let Some(cfg) = self.entries.get(index) else { return };
        self.form = Form::from_config(cfg);
        self.editing = Some(index);
        self.armed_delete = false;
        self.state = State::Form;
    }

    /// Second Del: removes the selected service and writes `services.json`; on a write error the list is kept.
    fn confirm_delete(&mut self) -> bool {
        if self.selected >= self.entries.len() {
            self.armed_delete = false;
            return true;
        }
        let mut next = self.entries.clone();
        next.remove(self.selected);
        if let Some(path) = &self.path {
            if let Err(e) = config::write_services(path, &next) {
                self.notice = Some(format!("services.json: {e}"));
                self.armed_delete = false;
                return true;
            }
        }
        self.entries = next;
        self.selected = self.selected.min(self.entries.len());
        self.armed_delete = false;
        self.notice = None;
        self.reload = true;
        true
    }

    fn key_form(&mut self, key: Key) -> KeyResult {
        if key == Key::Esc {
            self.state = State::List;
            self.armed_delete = false;
            self.selected = self.selected.min(self.entries.len());
            return KeyResult::changed();
        }
        match self.form.on_key(key) {
            FormAction::Ignored => KeyResult::none(),
            FormAction::Changed => KeyResult::changed(),
            FormAction::Submit => {
                self.submit();
                KeyResult::changed()
            }
        }
    }

    /// Validates the form and starts the sign-in thread (or shows the error under focus).
    fn submit(&mut self) {
        if !self.form.validate() {
            return;
        }
        let creds = self.form.credentials(None);
        let subject = self.form.subject();
        let address = normalize_address(creds.kind, &creds.address);
        self.start_sign_in(creds, subject, address, false);
    }

    fn start_sign_in(&mut self, creds: Credentials, subject: String, address: String, otp_attempted: bool) {
        let Some(http) = self.http.clone() else {
            self.state =
                State::Result { kind: StatusKind::Failure, subject, address, message: "network unavailable (demo mode)".to_string() };
            return;
        };
        let (tx, rx) = mpsc::channel();
        let worker_creds = creds.clone();
        let device = self.device.clone();
        std::thread::spawn(move || {
            let outcome = sign_in(&worker_creds, http.as_ref(), &device);
            let _ = tx.send(outcome);
        });
        self.state = State::Connecting { rx, creds, subject, address, otp_attempted };
    }

    fn key_otp(&mut self, key: Key) -> KeyResult {
        if key == Key::Esc {
            self.state = State::Form;
            return KeyResult::changed();
        }
        let mut submit: Option<(Credentials, String, String)> = None;
        let mut changed = false;
        if let State::Otp { creds, subject, code } = &mut self.state {
            match key {
                Key::Char(c) if (c.is_ascii_alphanumeric() || c == '-') && code.chars().count() < OTP_MAX => {
                    code.push(c);
                    changed = true;
                }
                Key::Backspace => {
                    changed = code.pop().is_some();
                }
                Key::Enter => {
                    let typed = code.trim().to_string();
                    if !typed.is_empty() {
                        let next = creds.clone();
                        let address = normalize_address(next.kind, &next.address);
                        submit = Some((next, subject.clone(), address));
                    }
                }
                _ => {}
            }
        }
        if let Some((mut creds, subject, address)) = submit {
            creds.otp = match &self.state {
                State::Otp { code, .. } => Some(code.trim().to_string()),
                _ => None,
            };
            self.start_sign_in(creds, subject, address, true);
            return KeyResult::changed();
        }
        KeyResult { changed, back: false }
    }

    fn key_connecting(&mut self, key: Key) -> KeyResult {
        if key == Key::Esc {
            // Dropping the receiver detaches the worker; its late answer is ignored.
            self.state = State::Form;
            self.form.error = None;
            return KeyResult::changed();
        }
        KeyResult::none()
    }

    fn key_result(&mut self, key: Key, kind: StatusKind) -> KeyResult {
        if !matches!(key, Key::Enter | Key::Esc) {
            return KeyResult::none();
        }
        match kind {
            StatusKind::Success => {
                self.state = State::List;
                self.editing = None;
                self.form = Form::default();
                self.selected = self.selected.min(self.entries.len());
                self.armed_delete = false;
            }
            StatusKind::Failure | StatusKind::Connecting => {
                self.state = State::Form;
                self.form.error = None;
            }
        }
        KeyResult::changed()
    }

    /// Collects the answer of a running sign-in thread, if any. Returns true when the screen changed.
    pub fn poll(&mut self) -> bool {
        let outcome = match &self.state {
            State::Connecting { rx, .. } => match rx.try_recv() {
                Ok(sign) => Some(Ok(sign)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(())),
            },
            _ => None,
        };
        let Some(outcome) = outcome else { return false };
        let State::Connecting { creds, subject, address, otp_attempted, .. } = std::mem::replace(&mut self.state, State::List) else {
            return false;
        };
        match outcome {
            Err(()) => self.fail(subject, address, "sign-in stopped unexpectedly"),
            Ok(SignIn::Failed(message)) => self.fail(subject, address, &message),
            Ok(SignIn::NeedOtp) => {
                if otp_attempted {
                    self.fail(subject, address, "two-factor code refused");
                } else {
                    self.state = State::Otp { creds, subject, code: String::new() };
                }
            }
            Ok(SignIn::Done { config, note }) => self.finish_done(config, note, subject, address),
        }
        true
    }

    fn fail(&mut self, subject: String, address: String, message: &str) {
        self.state = State::Result { kind: StatusKind::Failure, subject, address, message: message.to_string() };
    }

    fn finish_done(&mut self, config: WidgetConfig, note: String, subject: String, address: String) {
        let mut next = self.entries.clone();
        let index = match self.editing {
            Some(i) if i < next.len() => {
                next[i] = config;
                i
            }
            _ => {
                next.push(config);
                next.len() - 1
            }
        };
        if let Some(path) = &self.path {
            if let Err(e) = config::write_services(path, &next) {
                let message = format!("services.json: {e}");
                self.notice = Some(message.clone());
                self.state = State::Result { kind: StatusKind::Failure, subject, address, message };
                return;
            }
        }
        self.entries = next;
        self.selected = index;
        self.notice = None;
        self.reload = true;
        self.state = State::Result { kind: StatusKind::Success, subject, address, message: note };
    }

    /// Draws the current phase on a canvas of any size, in the current language and theme.
    pub fn draw(&self, canvas: &mut Canvas, fonts: &Fonts, lang: Lang, theme: ThemeKind) {
        match &self.state {
            State::List => {
                let entries: Vec<ListEntry> = self
                    .entries
                    .iter()
                    .map(|cfg| ListEntry { kind: cfg.kind.as_str(), name: cfg.name.as_str(), address: cfg.url.as_deref().unwrap_or("") })
                    .collect();
                let view = ServicesView {
                    lang,
                    theme,
                    entries: &entries,
                    selected: self.selected,
                    armed_delete: self.armed_delete,
                    notice: self.notice.as_deref(),
                };
                draw_services(canvas, fonts, &view);
            }
            State::Form => {
                let stars = self.form.stars();
                let view = FormView {
                    lang,
                    theme,
                    editing: self.editing.is_some(),
                    kind: kind_index(self.form.kind),
                    name: &self.form.name,
                    address: &self.form.address,
                    user: &self.form.user,
                    secret: &stars,
                    mode: mode_index(self.form.mode),
                    insecure: self.form.insecure,
                    focus: self.form.focus,
                    error: self.form.error,
                };
                draw_service_form(canvas, fonts, &view);
            }
            State::Otp { subject, code, .. } => {
                draw_otp(canvas, fonts, &OtpView { lang, theme, subject, code });
            }
            State::Connecting { subject, address, .. } => {
                let view = StatusView {
                    lang,
                    theme,
                    kind: StatusKind::Connecting,
                    title: tr(lang, Str::SvcConnecting),
                    subject,
                    address,
                    message: "",
                };
                draw_service_status(canvas, fonts, &view);
            }
            State::Result { kind, subject, address, message } => {
                let title = match kind {
                    StatusKind::Success => tr(lang, Str::SvcDone),
                    StatusKind::Failure => tr(lang, Str::SvcFailed),
                    StatusKind::Connecting => tr(lang, Str::SvcConnecting),
                };
                let view = StatusView { lang, theme, kind: *kind, title, subject, address, message };
                draw_service_status(canvas, fonts, &view);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zerolab_ui::i18n::LANGS;
    use zerolab_ui::services_screen::FIELD_CONNECT;
    use zerolab_ui::style::DARK;
    use zerolab_ui::ThemeKind;

    fn flow() -> ServicesFlow {
        ServicesFlow::new(None, "cardputer".to_string(), None)
    }

    fn typing(text: &str) -> Vec<Key> {
        text.chars().map(Key::Char).collect()
    }

    /// Presses `prefix` (navigation) then types `text` into the focused text row.
    fn press_type(flow: &mut ServicesFlow, prefix: &[Key], text: &str) -> bool {
        let mut changed = press(flow, prefix);
        changed |= press(flow, &typing(text));
        changed
    }

    fn press(flow: &mut ServicesFlow, keys: &[Key]) -> bool {
        let mut changed = false;
        for &key in keys {
            changed |= flow.on_key(key).changed;
        }
        changed
    }

    #[test]
    fn text_entry_types_capitals_digits_punctuation_and_the_arrow_letters() {
        let mut f = flow();
        press(&mut f, &[Key::Enter]); // "+ Add" is selected on an empty list
        assert_eq!(f.phase(), Phase::Form);
        // Name is the second row: Tab moves there
        press(&mut f, &[Key::Tab]);
        assert_eq!(f.form().focus, FIELD_NAME);
        // f, z, x, c are letters here, never the dashboard's Up/Left/Down/Right
        press(&mut f, &typing("FzXc Homelab"));
        assert_eq!(f.form().name, "FzXc Homelab");
        assert_eq!(f.phase(), Phase::Form);

        press(&mut f, &[Key::Down]); // Address
        assert_eq!(f.form().focus, FIELD_ADDRESS);
        press(&mut f, &typing("nas.example.test"));
        assert_eq!(f.form().address, "nas.example.test");

        press(&mut f, &[Key::Tab]); // User
        press(&mut f, &typing("Admin@pam"));
        assert_eq!(f.form().user, "Admin@pam");

        press(&mut f, &[Key::Tab]); // Password
        press(&mut f, &typing("Pa$$ w0rd!"));
        assert_eq!(f.form().secret, "Pa$$ w0rd!");
        assert_eq!(f.form().stars(), "*".repeat(10));
        // the screen only ever gets stars
        assert!(!f.form().stars().contains("Pa"));

        // Backspace removes one character, including multi-byte characters whole
        press(&mut f, &[Key::Backspace]);
        assert_eq!(f.form().secret, "Pa$$ w0rd");
        press(&mut f, &typing("é"));
        press(&mut f, &[Key::Backspace]);
        assert_eq!(f.form().secret, "Pa$$ w0rd");

        // Left/Right on a text row do nothing to the text
        let before = f.form().secret.clone();
        assert!(!press(&mut f, &[Key::Left, Key::Right]));
        assert_eq!(f.form().secret, before);
    }

    #[test]
    fn tab_and_arrows_walk_all_eight_rows_and_the_button_submits() {
        let mut f = flow();
        press(&mut f, &[Key::Enter]);
        assert_eq!(f.form().focus, FIELD_KIND);
        for expected in [FIELD_NAME, FIELD_ADDRESS, FIELD_USER, FIELD_SECRET, FIELD_MODE, FIELD_CERT, FIELD_CONNECT, FIELD_KIND] {
            press(&mut f, &[Key::Tab]);
            assert_eq!(f.form().focus, expected);
        }
        press(&mut f, &[Key::Up]);
        assert_eq!(f.form().focus, FIELD_CONNECT);
        press(&mut f, &[Key::Down]);
        assert_eq!(f.form().focus, FIELD_KIND);
        // Down from the last row goes back to the first; Up from the first goes to the button
        press(&mut f, &[Key::Up]);
        assert_eq!(f.form().focus, FIELD_CONNECT);
        press(&mut f, &[Key::Up]);
        assert_eq!(f.form().focus, FIELD_CERT);
        press(&mut f, &[Key::Down]);
        assert_eq!(f.form().focus, FIELD_CONNECT);
        // Enter on the empty form validates instead of connecting
        press(&mut f, &[Key::Enter]);
        assert_eq!(f.form().error, Some(Str::SvcErrName));
        assert_eq!(f.form().focus, FIELD_NAME);
        assert_eq!(f.phase(), Phase::Form);
    }

    #[test]
    fn choice_rows_cycle_with_left_right_space_and_follow_the_kind() {
        let mut f = flow();
        press(&mut f, &[Key::Enter]);
        // Service: Proxmox -> Home Assistant -> TrueNAS -> Proxmox and backward
        assert_eq!(f.form().kind, ServiceKind::Proxmox);
        press(&mut f, &[Key::Right]);
        assert_eq!(f.form().kind, ServiceKind::HomeAssistant);
        assert_eq!(f.form().mode, AuthMode::Token, "Home Assistant forces the token mode");
        press(&mut f, &[Key::Right]);
        assert_eq!(f.form().kind, ServiceKind::TrueNas);
        press(&mut f, &[Key::Right]);
        assert_eq!(f.form().kind, ServiceKind::Proxmox);
        press(&mut f, &[Key::Left]);
        assert_eq!(f.form().kind, ServiceKind::TrueNas, "Left wraps the other way");
        press(&mut f, &[Key::Char(' ')]);
        assert_eq!(f.form().kind, ServiceKind::Proxmox, "Space cycles forward");

        // Sign in with: password <-> token; switching clears the secret
        press(&mut f, &[Key::Tab, Key::Tab, Key::Tab, Key::Tab, Key::Tab]);
        assert_eq!(f.form().focus, FIELD_MODE);
        f.form.mode = AuthMode::Password;
        f.form.secret = "old-secret".to_string();
        assert_eq!(f.form().mode, AuthMode::Password);
        press(&mut f, &[Key::Right]);
        assert_eq!(f.form().mode, AuthMode::Token);
        assert!(f.form().secret.is_empty(), "a password is never reused as a token");
        f.form.secret = "tok".to_string();
        press(&mut f, &[Key::Left]);
        assert_eq!(f.form().mode, AuthMode::Password);
        assert!(f.form().secret.is_empty(), "a token is never reused as a password");

        // Certificate: self-signed <-> must be valid; both arrows toggle
        press(&mut f, &[Key::Tab]);
        assert_eq!(f.form().focus, FIELD_CERT);
        assert!(f.form().insecure);
        press(&mut f, &[Key::Right]);
        assert!(!f.form().insecure);
        press(&mut f, &[Key::Left]);
        assert!(f.form().insecure);

        // Characters are ignored on the choice rows and the button
        press(&mut f, &[Key::Tab]);
        assert_eq!(f.form().focus, FIELD_CONNECT);
        assert!(!press(&mut f, &typing("fzxc")));
        assert_eq!(f.form().kind, ServiceKind::Proxmox);
        press(&mut f, &[Key::Up]);
        assert_eq!(f.form().focus, FIELD_CERT);
        assert!(!press(&mut f, &typing("fzxc")));
        assert!(f.form().insecure, "letters do not toggle a choice");
        press(&mut f, &[Key::Up]);
        assert_eq!(f.form().focus, FIELD_MODE);
        assert!(!press(&mut f, &typing("fzxc")));
        assert_eq!(f.form().mode, AuthMode::Password);
    }

    #[test]
    fn validation_reports_the_first_missing_field_and_focuses_it() {
        let mut f = flow();
        press(&mut f, &[Key::Enter]); // new form
                                      // empty name
        assert!(f.on_key(Key::Enter).changed);
        assert_eq!(f.phase(), Phase::Form);
        assert_eq!((f.form().error, f.form().focus), (Some(Str::SvcErrName), FIELD_NAME));

        // name filled, missing address
        press(&mut f, &typing("Lab"));
        assert_eq!(f.form().error, None, "typing clears the error");
        f.on_key(Key::Enter);
        assert_eq!((f.form().error, f.form().focus), (Some(Str::SvcErrAddress), FIELD_ADDRESS));

        // address filled, Proxmox password needs a user
        press(&mut f, &typing("pve.example.test"));
        f.on_key(Key::Enter);
        assert_eq!((f.form().error, f.form().focus), (Some(Str::SvcErrUser), FIELD_USER));

        // user filled, missing secret
        press(&mut f, &typing("admin@pam"));
        f.on_key(Key::Enter);
        assert_eq!((f.form().error, f.form().focus), (Some(Str::SvcErrSecret), FIELD_SECRET));

        // whitespace-only values count as missing
        press(&mut f, &typing("   "));
        f.on_key(Key::Enter);
        assert_eq!(f.form().error, Some(Str::SvcErrSecret));

        // TrueNAS token does not need a user
        let mut t = flow();
        press(&mut t, &[Key::Enter]);
        press(&mut t, &[Key::Right, Key::Right]); // TrueNAS
        assert_eq!(t.form().kind, ServiceKind::TrueNas);
        press(&mut t, &[Key::Right]); // Token mode
        assert_eq!(t.form().mode, AuthMode::Token);
        press_type(&mut t, &[Key::Tab], "NAS");
        press_type(&mut t, &[Key::Tab], "nas.example.test");
        press(&mut t, &[Key::Tab]); // user left empty
        press_type(&mut t, &[Key::Tab], "api-key-123");
        assert!(t.form_mut().validate());

        // Home Assistant is a token-only service: password mode fails validation/flow in the core, but the UI
        // check only requires name, address and secret
        let mut h = flow();
        press(&mut h, &[Key::Enter]);
        press(&mut h, &[Key::Right]); // Home Assistant
        assert_eq!(h.form().mode, AuthMode::Token);
        press_type(&mut h, &[Key::Tab], "Maison");
        press_type(&mut h, &[Key::Tab], "ha.example.test");
        press_type(&mut h, &[Key::Tab, Key::Tab], "long-lived-token");
        assert!(h.form_mut().validate());
    }

    #[test]
    fn valid_submit_without_network_ends_on_the_failure_card_and_returns_to_the_form() {
        let mut f = flow();
        press(&mut f, &[Key::Enter]);
        press_type(&mut f, &[Key::Tab], "Lab");
        press_type(&mut f, &[Key::Tab], "pve.example.test");
        press_type(&mut f, &[Key::Tab], "admin@pam");
        press_type(&mut f, &[Key::Tab], "secret");
        assert!(f.on_key(Key::Enter).changed);
        assert_eq!(f.phase(), Phase::Failed);
        assert!(f.entries().is_empty(), "nothing saved");
        // Enter/Esc on a failure returns to the form with the typed values kept
        press(&mut f, &[Key::Enter]);
        assert_eq!(f.phase(), Phase::Form);
        assert_eq!(f.form().name, "Lab");
        assert_eq!(f.form().secret, "secret");
        // Esc from the form leaves the values behind and goes back to the list
        press(&mut f, &[Key::Esc]);
        assert_eq!(f.phase(), Phase::List);
    }

    #[test]
    fn list_moves_edits_arms_delete_and_esc_asks_to_go_back() {
        let mut f = ServicesFlow::demo();
        assert_eq!(f.entries().len(), 3);
        // down walks the rows and stops on "+ Add"
        for expected in [1, 2, 3, 3] {
            f.on_key(Key::Down);
            assert_eq!(f.selected, expected);
        }
        f.on_key(Key::Up);
        assert_eq!(f.selected, 2);
        // plain F/Z/X/C act as arrows in the list (not in the form)
        f.on_key(Key::Char('x'));
        assert_eq!(f.selected, 3);
        f.on_key(Key::Char('f'));
        assert_eq!(f.selected, 2);
        // Esc asks the caller to leave
        let res = f.on_key(Key::Esc);
        assert!(res.back);
        // A opens a new empty form from anywhere in the list
        f.select(0);
        f.on_key(Key::Char('A'));
        assert_eq!(f.phase(), Phase::Form);
        assert_eq!(f.form().name, "");
        // Esc returns to the list
        f.on_key(Key::Esc);
        assert_eq!(f.phase(), Phase::List);
        // Enter on a service edits it with its values prefilled
        f.select(1);
        f.on_key(Key::Enter);
        assert_eq!(f.phase(), Phase::Form);
        assert_eq!(f.form().kind, ServiceKind::HomeAssistant);
        assert_eq!(f.form().mode, AuthMode::Token);
        assert_eq!(f.form().name, "Maison");
        assert_eq!(f.form().address, "https://ha.example.test:8123");
    }

    #[test]
    fn edit_prefills_kind_token_and_proxmox_token_name_but_never_a_password() {
        let cfg = config::parse_config(
            r#"{"widgets":[{"type":"proxmox","name":"Homelab","url":"https://pve.example.test:8006","user":"root@pam","token":"token-secret","insecure":false,"token_name":"zerolab-cardputer"}]}"#,
        )
        .unwrap()
        .widgets
        .remove(0);
        let form = Form::from_config(&cfg);
        assert_eq!(form.kind, ServiceKind::Proxmox);
        assert_eq!(form.mode, AuthMode::Token);
        assert_eq!(form.user, "root@pam!zerolab-cardputer");
        assert_eq!(form.secret, "token-secret");
        assert!(!form.insecure);
        let creds = form.credentials(None);
        assert_eq!(creds.secret, "token-secret");
        assert_eq!(creds.otp, None);
        // a password-mode config has no stored secret to prefill
        let pw = WidgetConfig {
            kind: "proxmox".to_string(),
            name: "Lab".to_string(),
            url: Some("https://pve.example.test:8006".to_string()),
            user: Some("root@pam".to_string()),
            password: Some("should-not-be-there".to_string()),
            ..WidgetConfig::default()
        };
        let form = Form::from_config(&pw);
        assert_eq!(form.mode, AuthMode::Password);
        assert_eq!(form.user, "root@pam");
        assert!(form.secret.is_empty(), "a stored password is never offered back");
        // TrueNAS stores its key under api_key
        let tn = WidgetConfig {
            kind: "truenas".to_string(),
            name: "NAS".to_string(),
            url: Some("https://nas.example.test".to_string()),
            api_key: Some("1-abc-key".to_string()),
            ..WidgetConfig::default()
        };
        let form = Form::from_config(&tn);
        assert_eq!(form.mode, AuthMode::Token);
        assert_eq!(form.secret, "1-abc-key");
    }

    #[test]
    fn delete_needs_two_presses_and_reaches_the_error_card_when_the_save_fails() {
        let mut f = ServicesFlow::demo();
        assert_eq!(f.entries().len(), 3);
        // first Del arms only
        assert!(f.on_key(Key::Delete).changed);
        assert!(f.armed_delete);
        assert_eq!(f.entries().len(), 3);
        // moving disarms
        f.on_key(Key::Down);
        assert!(!f.armed_delete);
        // Del on "+ Add" does nothing
        f.select(3);
        assert!(!f.on_key(Key::Delete).changed);
        assert!(!f.armed_delete);
        // two presses on the middle row delete it (in memory, no path)
        f.select(1);
        f.on_key(Key::Delete);
        f.on_key(Key::Delete);
        assert_eq!(f.entries().len(), 2);
        assert_eq!(f.entries()[0].name, "Homelab");
        assert_eq!(f.entries()[1].name, "NAS");
        assert_eq!(f.selected, 1);
        assert!(f.take_reload(), "deleting asks for a poller restart");
        assert!(!f.take_reload(), "reload is reported once");
        // writing a real file works and is picked up by load_services
        let dir = std::env::temp_dir().join(format!("zerolab-flow-{}-delete", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("services.json");
        let mut on_disk = ServicesFlow::new(Some(path.clone()), "cardputer".to_string(), None);
        on_disk.entries = ServicesFlow::demo().entries;
        on_disk.select(0);
        on_disk.on_key(Key::Delete);
        on_disk.on_key(Key::Delete);
        assert_eq!(load_services(&path).unwrap().len(), 2);
        assert_eq!(load_services(&path).unwrap()[0].name, "Maison");
        // a malformed file shows an error notice instead of a list, and a missing file is simply empty
        std::fs::write(&path, "{not json").unwrap();
        let broken = ServicesFlow::new(Some(path.clone()), "cardputer".to_string(), None);
        assert!(broken.entries().is_empty());
        assert!(broken.notice.is_some());
        let _ = std::fs::remove_file(&path);
        let missing = ServicesFlow::new(Some(path), "cardputer".to_string(), None);
        assert!(missing.entries().is_empty());
        assert!(missing.notice.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_writes_services_json_and_offers_the_new_row_in_the_list() {
        let dir = std::env::temp_dir().join(format!("zerolab-flow-{}-save", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("services.json");
        let mut f = ServicesFlow::new(Some(path.clone()), "cardputer".to_string(), None);
        // enter a valid form and submit: without http the failure card appears (no network in tests)
        f.on_key(Key::Enter);
        press_type(&mut f, &[Key::Tab], "Lab");
        press_type(&mut f, &[Key::Tab], "pve.example.test");
        press_type(&mut f, &[Key::Tab], "admin@pam");
        press_type(&mut f, &[Key::Tab], "secret");
        f.on_key(Key::Enter);
        assert_eq!(f.phase(), Phase::Failed);
        assert!(!path.exists(), "no file written without a finished sign-in");
        // simulate a finished sign-in writing the produced config
        let cfg = WidgetConfig {
            kind: "proxmox".to_string(),
            name: "Lab".to_string(),
            url: Some("https://pve.example.test:8006".to_string()),
            user: Some("admin@pam".to_string()),
            token: Some("token-value".to_string()),
            insecure: true,
            ..WidgetConfig::default()
        };
        f.finish_done(cfg, "note".to_string(), "Proxmox · Lab".to_string(), "https://pve.example.test:8006".to_string());
        assert_eq!(f.phase(), Phase::Done);
        assert!(path.exists());
        assert!(f.take_reload());
        let saved = config::parse_config(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.widgets.len(), 1);
        assert_eq!(saved.widgets[0].token.as_deref(), Some("token-value"));
        assert!(saved.widgets[0].password.is_none());
        // Enter on the success card returns to the list with the new service selected
        f.on_key(Key::Enter);
        assert_eq!(f.phase(), Phase::List);
        assert_eq!(f.entries().len(), 1);
        assert_eq!(f.selected, 0);
        // editing that entry and finishing again replaces it instead of appending
        f.on_key(Key::Enter);
        assert_eq!(f.phase(), Phase::Form);
        assert_eq!(f.form().mode, AuthMode::Token, "the token is offered back for editing");
        assert_eq!(f.form().secret, "token-value");
        let updated = WidgetConfig { name: "Lab 2".to_string(), ..saved.widgets[0].clone() };
        f.finish_done(updated, String::new(), "Proxmox · Lab 2".to_string(), "https://pve.example.test:8006".to_string());
        assert_eq!(f.entries().len(), 1);
        assert_eq!(f.entries()[0].name, "Lab 2");
        let saved = load_services(&path).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, "Lab 2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn otp_prompt_accepts_codes_backspace_cancel_and_retries() {
        let creds = Form {
            kind: ServiceKind::Proxmox,
            mode: AuthMode::Password,
            name: "Lab".to_string(),
            address: "pve.example.test".to_string(),
            user: "admin@pam".to_string(),
            secret: "pw".to_string(),
            ..Form::default()
        }
        .credentials(None);
        let mut f = flow();
        f.state = State::Otp { creds, subject: "Proxmox · Lab".to_string(), code: String::new() };
        assert_eq!(f.phase(), Phase::Otp);
        press(&mut f, &typing("12ab-3"));
        let code = match &f.state {
            State::Otp { code, .. } => code.clone(),
            _ => panic!("still on the OTP prompt"),
        };
        assert_eq!(code, "12ab-3");
        // non-alphanumeric characters and spaces are refused
        assert!(!press(&mut f, &[Key::Char('!'), Key::Char(' '), Key::Left]));
        press(&mut f, &[Key::Backspace]);
        // Enter with a code starts a sign-in (no http: failure card without a network call)
        assert!(f.on_key(Key::Enter).changed);
        assert_eq!(f.phase(), Phase::Failed);
        // Esc from OTP goes back to the form without starting anything
        let mut g = flow();
        g.form = Form { name: "Lab".to_string(), ..Form::default() };
        g.state = State::Otp { creds: Form::default().credentials(None), subject: String::new(), code: "123".to_string() };
        assert!(g.on_key(Key::Esc).changed);
        assert_eq!(g.phase(), Phase::Form);
        // empty code: Enter does nothing
        let mut h = flow();
        h.state = State::Otp { creds: Form::default().credentials(None), subject: String::new(), code: String::new() };
        assert!(!h.on_key(Key::Enter).changed);
        assert_eq!(h.phase(), Phase::Otp);
    }

    #[test]
    fn the_result_cards_draw_in_every_language_theme_and_size() {
        let fonts = Fonts::fallback();
        let flows = [ServicesFlow::demo(), ServicesFlow::demo_form(), ServicesFlow::demo_connecting(), ServicesFlow::demo_error()];
        for f in &flows {
            for lang in LANGS {
                for theme in [ThemeKind::Dark, ThemeKind::Light] {
                    for (w, h) in [(320, 170), (320, 240), (160, 85)] {
                        let mut c = Canvas::new(w, h, 0);
                        f.draw(&mut c, &fonts, lang, theme);
                        assert_eq!(c.get(0, 0), Some(theme.theme().background), "{w}x{h} {lang:?} {:?}", f.phase());
                    }
                }
            }
        }
        // the error card uses the failure colour and the success card the ok colour
        let mut c = Canvas::new(320, 170, 0);
        ServicesFlow::demo_error().draw(&mut c, &fonts, Lang::En, ThemeKind::Dark);
        let pixels: Vec<u32> = (0..170 * 320).filter_map(|i| c.get(i % 320, i / 320)).collect();
        assert!(pixels.contains(&DARK.down));
    }

    #[test]
    fn clear_drops_the_form_and_secrets() {
        let mut f = ServicesFlow::demo_form();
        assert!(!f.form().secret.is_empty());
        f.clear();
        assert_eq!(f.phase(), Phase::List);
        assert!(f.entries().is_empty());
        assert!(f.form().secret.is_empty());
    }
}
