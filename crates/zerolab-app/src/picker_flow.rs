// SPDX-License-Identifier: MIT
//! The Home Assistant entity picker's state machine: opens on the selected Home Assistant widget, loads the
//! entities in a worker thread, keeps the filter text, the cursor and the checked rows, and on F2 writes the
//! chosen ids into the widget's `entities` field of `services.json` (atomic, 0600, through `zerolab_core::config`)
//! and asks the loop to restart the pollers. Esc never writes. A widget described in `config.json` is not editable
//! here: the picker shows "modifie entities dans config.json" instead. The screen is drawn by
//! [`zerolab_ui::entity_picker`].

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

use zerolab_core::config::{self, WidgetConfig};
use zerolab_core::http::Http;
use zerolab_core::widgets::homeassistant::{list_entities, EntityInfo};
use zerolab_ui::entity_picker::{draw_entity_picker, draw_picker_message, move_cursor, visible_indices, Focus, PickerView};
use zerolab_ui::{tr, Fonts, Lang, Str, ThemeKind};
use zerostack_platform::input::Key;
use zerostack_platform::Canvas;

use crate::keymap::{self, Action};

/// What one raw key did to the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyResult {
    /// The screen must be redrawn.
    pub changed: bool,
    /// The picker closes (Esc cancelled, or F2 validated and wrote): the caller returns to the dashboard.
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

enum State {
    /// The entity list is being fetched in a worker thread.
    Loading(Receiver<Result<Vec<EntityInfo>, String>>),
    List,
    Failed(String),
    /// The widget comes from `config.json`: entities must be edited there, not in the picker.
    ConfigOnly,
}

/// The entity picker: entities, filter, cursor, checked rows and the pending save.
pub struct PickerFlow {
    /// `services.json` to rewrite; `None` keeps the save in memory (tests, demo scenes).
    path: Option<PathBuf>,
    /// Every widget of `services.json` as read when the picker opened; only the chosen one is changed.
    services: Vec<WidgetConfig>,
    /// Index of the widget in `services.json`; `None` when the widget comes from `config.json`.
    services_index: Option<usize>,
    state: State,
    /// Entities in the core's order (domain, then name).
    entities: Vec<EntityInfo>,
    /// One flag per entity of `entities`.
    checked: Vec<bool>,
    filter: String,
    focus: Focus,
    /// Position in the visible (filtered) list.
    cursor: usize,
    /// Entity ids the widget had when the picker opened; selected once the entities arrive.
    initial: Vec<String>,
    reload: bool,
    notice: Option<String>,
}

impl PickerFlow {
    /// An idle, empty picker (used until the P key opens a real one).
    pub fn empty() -> Self {
        Self {
            path: None,
            services: Vec::new(),
            services_index: None,
            state: State::List,
            entities: Vec::new(),
            checked: Vec::new(),
            filter: String::new(),
            focus: Focus::List,
            cursor: 0,
            initial: Vec::new(),
            reload: false,
            notice: None,
        }
    }

    /// Opens the picker on one widget: `services` is the whole `services.json` list, `services_index` the widget's
    /// row in it (`None` when it comes from `config.json`), `current` its configured entity ids. The entity list is
    /// fetched by `http` in a worker thread; `http` is `None` in demo mode (no network).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        path: Option<PathBuf>,
        services: Vec<WidgetConfig>,
        services_index: Option<usize>,
        current: &[String],
        url: &str,
        token: &str,
        insecure: bool,
        http: Option<Arc<dyn Http>>,
    ) -> Self {
        let mut flow = Self::empty();
        flow.path = path;
        flow.services = services;
        flow.services_index = services_index;
        flow.initial = current.to_vec();
        if services_index.is_none() {
            flow.state = State::ConfigOnly;
            return flow;
        }
        match http {
            Some(http) => {
                let (tx, rx) = mpsc::channel();
                let url = url.to_string();
                let token = token.to_string();
                std::thread::spawn(move || {
                    let result = list_entities(http.as_ref(), &url, &token, insecure);
                    let _ = tx.send(result);
                });
                flow.state = State::Loading(rx);
            }
            None => flow.state = State::Failed("network unavailable (demo mode)".to_string()),
        }
        flow
    }

    /// A flow already holding its entities (tests and demo scenes): no network, no thread.
    pub fn with_entities(
        path: Option<PathBuf>,
        services: Vec<WidgetConfig>,
        services_index: Option<usize>,
        entities: Vec<EntityInfo>,
        current: &[String],
    ) -> Self {
        let mut flow = Self::empty();
        flow.path = path;
        flow.services = services;
        flow.services_index = services_index;
        flow.install(entities, current);
        flow.state = State::List;
        flow
    }

    /// Sample entities on fictional names for `--demo --scene picker` (no address, no network).
    pub fn demo() -> Self {
        let entity = |id: &str, name: &str, state: &str, unit: Option<&str>| EntityInfo {
            id: id.to_string(),
            name: name.to_string(),
            domain: id.split_once('.').map(|(d, _)| d).unwrap_or("").to_string(),
            state: state.to_string(),
            unit: unit.map(str::to_string),
        };
        let entities = vec![
            entity("binary_sensor.front_door", "Front door", "off", None),
            entity("climate.living_room", "Living room thermostat", "heat", None),
            entity("light.kitchen", "Kitchen light", "on", None),
            entity("light.living_room", "Living room light", "off", None),
            entity("lock.front_door", "Front door lock", "locked", None),
            entity("person.alice", "Alice", "home", None),
            entity("sensor.living_temp", "Living temperature", "21.5", Some("°C")),
            entity("sensor.office_humidity", "Office humidity", "46", Some("%")),
        ];
        let current: Vec<String> = ["light.kitchen", "lock.front_door", "sensor.living_temp"].iter().map(|s| (*s).to_string()).collect();
        let mut flow = Self::with_entities(None, Vec::new(), Some(0), entities, &current);
        flow.cursor = 1;
        flow
    }

    fn install(&mut self, entities: Vec<EntityInfo>, current: &[String]) {
        self.checked = entities.iter().map(|e| current.iter().any(|id| id.trim() == e.id)).collect();
        self.entities = entities;
        self.cursor = 0;
        self.clamp_cursor();
    }

    fn visible(&self) -> Vec<usize> {
        visible_indices(&self.entities, &self.filter)
    }

    fn clamp_cursor(&mut self) {
        let count = self.visible().len();
        self.cursor = if count == 0 { 0 } else { self.cursor.min(count - 1) };
    }

    /// Moves the cursor in the visible list (clamped); used by the PNG scene.
    pub fn select(&mut self, index: usize) {
        self.cursor = index;
        self.clamp_cursor();
    }

    /// Types a filter and focuses the filter field; used by the PNG scene and tests.
    pub fn set_filter(&mut self, text: &str) {
        self.filter = text.to_string();
        self.focus = Focus::Filter;
        self.cursor = 0;
        self.clamp_cursor();
    }

    /// Number of checked entities (tests and the PNG scene).
    #[cfg(test)]
    pub fn selected_count(&self) -> usize {
        self.checked.iter().filter(|c| **c).count()
    }

    /// Ids of the checked entities, in the list's sorted order.
    pub fn selected_ids(&self) -> Vec<String> {
        self.entities.iter().zip(&self.checked).filter(|(_, c)| **c).map(|(e, _)| e.id.clone()).collect()
    }

    /// What the picker is showing right now (used by tests).
    #[cfg(test)]
    pub fn config_only(&self) -> bool {
        matches!(self.state, State::ConfigOnly)
    }

    /// True once after a successful save: the caller reloads the config and restarts the pollers.
    pub fn take_reload(&mut self) -> bool {
        std::mem::take(&mut self.reload)
    }

    /// Drops the entities, the filter and any error; called when leaving the picker.
    pub fn clear(&mut self) {
        *self = Self::empty();
    }

    /// Applies one raw key. Raw keys are used so that typing in the filter never hits the dashboard's F Z X C
    /// arrow remapping: in the filter field those four letters are text; only the real arrow keys (Fn + arrows)
    /// move the cursor there. In the list they also act as arrows.
    pub fn on_key(&mut self, key: Key) -> KeyResult {
        if !matches!(self.state, State::List) {
            return KeyResult { changed: false, back: key == Key::Esc };
        }
        if key == Key::Esc {
            // Cancel: nothing is written.
            return KeyResult { changed: false, back: true };
        }
        if key == Key::Tab {
            self.focus = self.focus.next();
            return KeyResult::changed();
        }
        if key == Key::F2 {
            let saved = self.validate();
            return KeyResult { changed: true, back: saved };
        }
        let action = keymap::map_key(key);
        let arrows = self.focus == Focus::List;
        let up = matches!(key, Key::Up | Key::PageUp) || (arrows && matches!(action, Some(Action::Up | Action::Left)));
        let down = matches!(key, Key::Down | Key::PageDown) || (arrows && matches!(action, Some(Action::Down | Action::Right)));
        if up || down {
            let count = self.visible().len();
            let next = move_cursor(self.cursor, count, if up { -1 } else { 1 });
            let changed = next != self.cursor;
            self.cursor = next;
            return KeyResult { changed, back: false };
        }
        if key == Key::Enter || key == Key::Char(' ') {
            let visible = self.visible();
            let Some(&index) = visible.get(self.cursor) else { return KeyResult::none() };
            let Some(flag) = self.checked.get_mut(index) else { return KeyResult::none() };
            *flag = !*flag;
            self.notice = None;
            return KeyResult::changed();
        }
        if self.focus == Focus::Filter {
            match key {
                Key::Char(c) if !c.is_control() => {
                    self.filter.push(c);
                    self.cursor = 0;
                    self.notice = None;
                    return KeyResult::changed();
                }
                Key::Backspace => {
                    if self.filter.pop().is_none() {
                        return KeyResult::none();
                    }
                    self.cursor = 0;
                    self.notice = None;
                    return KeyResult::changed();
                }
                _ => {}
            }
        }
        KeyResult::none()
    }

    /// Writes the checked ids into the widget's `entities` in `services.json` (never `config.json`). On a write
    /// error the file and the in-memory list are left as they were and the error is shown in the footer; true means
    /// the picker can close.
    fn validate(&mut self) -> bool {
        let Some(index) = self.services_index else {
            self.state = State::ConfigOnly;
            return true;
        };
        let ids = self.selected_ids();
        let Some(cfg) = self.services.get_mut(index) else {
            self.notice = Some("services.json: widget not found".to_string());
            return false;
        };
        let previous = std::mem::replace(&mut cfg.entities, ids);
        if let Some(path) = &self.path {
            if let Err(e) = config::write_services(path, &self.services) {
                if let Some(cfg) = self.services.get_mut(index) {
                    cfg.entities = previous;
                }
                self.notice = Some(format!("services.json: {e}"));
                return false;
            }
        }
        self.reload = true;
        true
    }

    /// Collects the answer of the entity-loading thread, if any. Returns true when the screen changed.
    pub fn poll(&mut self) -> bool {
        let received = match &self.state {
            State::Loading(rx) => match rx.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("connection stopped unexpectedly".to_string())),
            },
            _ => None,
        };
        let Some(result) = received else { return false };
        match result {
            Ok(entities) => {
                let initial = std::mem::take(&mut self.initial);
                self.install(entities, &initial);
                self.state = State::List;
            }
            Err(message) => self.state = State::Failed(message),
        }
        true
    }

    /// Draws the picker (list, loading, failure or "edit config.json") on a canvas of any size.
    pub fn draw(&self, canvas: &mut Canvas, fonts: &Fonts, lang: Lang, theme: ThemeKind) {
        let t = theme.theme();
        match &self.state {
            State::Loading(_) => draw_picker_message(canvas, fonts, lang, theme, tr(lang, Str::PickerLoading), t.accent),
            State::Failed(message) => {
                let text = format!("{}: {message}", tr(lang, Str::PickerFailed));
                draw_picker_message(canvas, fonts, lang, theme, &text, t.down);
            }
            State::ConfigOnly => {
                draw_picker_message(canvas, fonts, lang, theme, tr(lang, Str::PickerConfigOnly), t.warn);
            }
            State::List => {
                let visible = visible_indices(&self.entities, &self.filter);
                let view = PickerView {
                    lang,
                    theme,
                    entries: &self.entities,
                    checked: &self.checked,
                    visible: &visible,
                    cursor: self.cursor,
                    filter: &self.filter,
                    focus: self.focus,
                    notice: self.notice.as_deref(),
                };
                draw_entity_picker(canvas, fonts, &view);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("zerolab-picker-{}-{id}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn entity(id: &str, name: &str, state: &str, unit: Option<&str>) -> EntityInfo {
        EntityInfo {
            id: id.to_string(),
            name: name.to_string(),
            domain: id.split_once('.').map(|(d, _)| d).unwrap_or("").to_string(),
            state: state.to_string(),
            unit: unit.map(str::to_string),
        }
    }

    fn entities() -> Vec<EntityInfo> {
        vec![
            entity("binary_sensor.front_door", "Front door", "off", None),
            entity("light.kitchen", "Kitchen light", "on", None),
            entity("lock.front_door", "Front door lock", "locked", None),
            entity("sensor.living_temp", "Living temperature", "21.5", Some("°C")),
        ]
    }

    fn flow() -> PickerFlow {
        PickerFlow::with_entities(None, Vec::new(), Some(0), entities(), &["light.kitchen".to_string()])
    }

    fn press(flow: &mut PickerFlow, key: Key) -> KeyResult {
        flow.on_key(key)
    }

    fn type_text(flow: &mut PickerFlow, text: &str) {
        for c in text.chars() {
            flow.on_key(Key::Char(c));
        }
    }

    #[test]
    fn initial_selection_comes_from_the_widget_entities() {
        let f = PickerFlow::with_entities(None, Vec::new(), Some(0), entities(), &[" light.kitchen ".into(), "sensor.missing".into()]);
        assert_eq!(f.selected_count(), 1);
        assert_eq!(f.selected_ids(), vec!["light.kitchen".to_string()]);
        let empty = PickerFlow::with_entities(None, Vec::new(), Some(0), entities(), &[]);
        assert_eq!(empty.selected_count(), 0);
    }

    #[test]
    fn filter_letters_f_z_x_c_are_text_while_the_filter_is_focused() {
        let mut f = flow();
        assert_eq!(f.focus, Focus::List);
        // Tab goes to the filter field
        assert!(press(&mut f, Key::Tab).changed);
        assert_eq!(f.focus, Focus::Filter);
        // f z x c are typed as letters, not remapped to arrows
        for c in ['f', 'z', 'x', 'c'] {
            let r = press(&mut f, Key::Char(c));
            assert!(r.changed, "{c:?}");
            assert!(!r.back);
        }
        assert_eq!(f.filter, "fzxc");
        // the list is filtered (nothing matches): the cursor does not move and Enter checks nothing
        assert_eq!(f.visible(), Vec::<usize>::new());
        assert!(!press(&mut f, Key::Enter).changed);
        // backspace deletes the last letter
        assert!(press(&mut f, Key::Backspace).changed);
        assert_eq!(f.filter, "fzx");
        // clear and type a real filter
        for _ in 0..3 {
            press(&mut f, Key::Backspace);
        }
        type_text(&mut f, "li");
        assert_eq!(f.visible(), vec![1, 3], "Kitchen light and Living temperature");
        // the real arrow keys (Fn + arrows on the device) move the cursor even in the filter field
        assert!(press(&mut f, Key::Down).changed);
        assert_eq!(f.cursor, 1);
        assert!(press(&mut f, Key::Up).changed);
        assert_eq!(f.cursor, 0);
        // Enter on the checked light.kitchen unchecks it; Space on the sensor then checks it
        assert!(press(&mut f, Key::Enter).changed);
        assert_eq!(f.selected_count(), 0);
        assert!(press(&mut f, Key::Down).changed);
        assert_eq!(f.cursor, 1);
        assert!(press(&mut f, Key::Char(' ')).changed);
        assert_eq!(f.selected_ids(), vec!["sensor.living_temp".to_string()]);
        // Tab back to the list
        assert!(press(&mut f, Key::Tab).changed);
        assert_eq!(f.focus, Focus::List);
    }

    #[test]
    fn in_the_list_the_arrow_letters_and_arrows_move_and_space_enter_check() {
        let mut f = flow();
        assert_eq!(f.selected_ids(), vec!["light.kitchen".to_string()]);
        // plain x (down) and f (up) work in the list
        assert!(press(&mut f, Key::Char('x')).changed);
        assert_eq!(f.cursor, 1);
        assert!(press(&mut f, Key::Down).changed);
        assert_eq!(f.cursor, 2);
        // clamped at the bottom
        assert!(press(&mut f, Key::Down).changed);
        assert_eq!(f.cursor, 3);
        assert!(!press(&mut f, Key::Down).changed);
        assert!(!press(&mut f, Key::Char('x')).changed);
        // Enter checks the sensor, Space checks the lock
        assert!(press(&mut f, Key::Enter).changed);
        assert!(press(&mut f, Key::Char('f')).changed);
        assert_eq!(f.cursor, 2);
        assert!(press(&mut f, Key::Char(' ')).changed);
        let ids = f.selected_ids();
        assert_eq!(ids, vec!["light.kitchen".to_string(), "lock.front_door".to_string(), "sensor.living_temp".to_string()]);
        // unchecking works too
        assert!(press(&mut f, Key::Enter).changed);
        assert_eq!(f.selected_count(), 2);
        // a filter shorter than the cursor clamps it
        f.set_filter("front");
        assert_eq!(f.visible().len(), 2);
        assert_eq!(f.cursor, 0);
        assert!(press(&mut f, Key::Down).changed);
        assert_eq!(f.cursor, 1);
        assert!(!press(&mut f, Key::Down).changed, "clamped to the last visible row");
    }

    #[test]
    fn escape_cancels_without_writing_and_validate_writes_services_json_only() {
        let dir = TempDir::new("write");
        let config_path = dir.path().join("config.json");
        let services_path = dir.path().join("services.json");
        let config_text = "{ \"widgets\": [ { \"type\": \"homeassistant\", \"name\": \"Maison\", \"url\": \"https://ha.example.test\", \"entities\": [\"light.kitchen\"] } ] }\n";
        fs::write(&config_path, config_text).unwrap();
        let services = vec![
            WidgetConfig { kind: "proxmox".into(), name: "Homelab".into(), ..WidgetConfig::default() },
            WidgetConfig { kind: "homeassistant".into(), name: "HA".into(), ..WidgetConfig::default() },
        ];
        let mut f = PickerFlow::with_entities(Some(services_path.clone()), services, Some(1), entities(), &["light.kitchen".to_string()]);
        // check the sensor as well
        press(&mut f, Key::Down);
        press(&mut f, Key::Down);
        press(&mut f, Key::Down);
        press(&mut f, Key::Enter);
        assert_eq!(f.selected_count(), 2);
        // Esc cancels: no file written, no reload
        let r = press(&mut f, Key::Esc);
        assert!(r.back && !r.changed);
        assert!(!services_path.exists(), "Esc must not write services.json");
        assert!(!f.take_reload());

        // F2 validates: writes services.json with the new list, keeps the other widget, never touches config.json
        let r = press(&mut f, Key::F2);
        assert!(r.back && r.changed);
        assert!(f.take_reload());
        assert!(!f.take_reload(), "the reload flag is taken once");
        assert_eq!(fs::read_to_string(&config_path).unwrap(), config_text, "config.json is never rewritten");
        let mode = fs::metadata(&services_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let text = fs::read_to_string(&services_path).unwrap();
        let reloaded = config::parse_config(&text).unwrap();
        assert_eq!(reloaded.widgets.len(), 2);
        assert_eq!(reloaded.widgets[0].kind, "proxmox");
        assert!(reloaded.widgets[0].entities.is_empty(), "the other widget is untouched");
        assert_eq!(reloaded.widgets[1].kind, "homeassistant");
        assert_eq!(reloaded.widgets[1].entities, vec!["light.kitchen".to_string(), "sensor.living_temp".to_string()]);
        // no temporary file is left beside services.json
        let names: Vec<String> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(names.iter().all(|n| !n.contains(".tmp.")), "{names:?}");
    }

    #[test]
    fn validating_with_nothing_checked_writes_an_empty_list() {
        let dir = TempDir::new("empty");
        let services_path = dir.path().join("services.json");
        let services = vec![WidgetConfig { kind: "homeassistant".into(), name: "HA".into(), ..WidgetConfig::default() }];
        let mut f = PickerFlow::with_entities(Some(services_path.clone()), services, Some(0), entities(), &[]);
        assert_eq!(f.selected_count(), 0);
        assert!(press(&mut f, Key::F2).back);
        let reloaded = config::parse_config(&fs::read_to_string(&services_path).unwrap()).unwrap();
        assert!(reloaded.widgets[0].entities.is_empty());
    }

    #[test]
    fn a_widget_from_config_json_shows_the_message_instead_of_the_picker() {
        let mut f = PickerFlow::new(None, Vec::new(), None, &[], "https://ha.example.test", "t", true, None);
        assert!(f.config_only());
        // nothing is written or toggled; Esc leaves
        assert!(!press(&mut f, Key::Enter).changed);
        assert!(!press(&mut f, Key::F2).changed);
        assert!(!f.take_reload());
        assert!(press(&mut f, Key::Esc).back);
        // draws the message in every language on both screens
        let fonts = Fonts::fallback();
        for (w, h) in [(320, 170), (320, 240)] {
            for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                let mut c = Canvas::new(w, h, 0);
                f.draw(&mut c, &fonts, lang, ThemeKind::Dark);
                assert_eq!(c.get(0, 0), Some(ThemeKind::Dark.theme().background));
            }
        }
    }

    #[test]
    fn a_write_error_is_shown_and_keeps_the_picker_open() {
        let dir = TempDir::new("err");
        // services.json is a directory: the atomic rename fails
        let services_path = dir.path().join("services.json");
        fs::create_dir(&services_path).unwrap();
        let services = vec![WidgetConfig { kind: "homeassistant".into(), name: "HA".into(), ..WidgetConfig::default() }];
        let mut f = PickerFlow::with_entities(Some(services_path), services, Some(0), entities(), &[]);
        press(&mut f, Key::Enter);
        let r = press(&mut f, Key::F2);
        assert!(r.changed && !r.back, "the picker stays open on a write error");
        assert!(!f.take_reload());
        let fonts = Fonts::fallback();
        let mut c = Canvas::new(320, 170, 0);
        f.draw(&mut c, &fonts, Lang::Fr, ThemeKind::Dark);
    }

    #[test]
    fn loading_finishes_in_poll_and_fills_the_selection_and_drawing_never_panics() {
        // no http: the flow reports the failure at once and Esc leaves
        let mut failed = PickerFlow::new(None, Vec::new(), Some(0), &[], "https://ha.example.test", "t", true, None);
        let fonts = Fonts::fallback();
        for (w, h) in [(320, 170), (320, 240), (80, 48)] {
            for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                let mut c = Canvas::new(w, h, 0);
                failed.draw(&mut c, &fonts, lang, ThemeKind::Light);
            }
        }
        // the optimistic loading card also draws in every language
        let mut loading = PickerFlow::empty();
        loading.state = State::Loading(mpsc::channel().1);
        for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
            let mut c = Canvas::new(320, 170, 0);
            loading.draw(&mut c, &fonts, lang, ThemeKind::Dark);
            assert_eq!(c.get(0, 0), Some(ThemeKind::Dark.theme().background));
        }
        // a key other than Esc does nothing while loading; Esc leaves
        assert!(!press(&mut loading, Key::Enter).changed);
        assert!(press(&mut loading, Key::Esc).back);
        assert!(press(&mut failed, Key::Esc).back);
        assert!(!press(&mut failed, Key::Enter).changed);
    }

    struct SampleHttp;

    impl Http for SampleHttp {
        fn send(&self, req: &zerolab_core::http::Request) -> Result<zerolab_core::http::Response, String> {
            assert_eq!(req.method, "GET");
            assert_eq!(req.url, "https://ha.example.test/api/states");
            assert!(req.insecure);
            assert_eq!(req.headers, vec![("Authorization".to_string(), "Bearer test-token".to_string())]);
            let body = r#"[
                {"entity_id":"sensor.b_temp","state":"19","attributes":{"friendly_name":"Bedroom temperature","unit_of_measurement":"°C"}},
                {"entity_id":"light.kitchen","state":"on","attributes":{"friendly_name":"Kitchen light"}},
                {"entity_id":"light.alpha","state":"off","attributes":{"friendly_name":"Alpha lamp"}},
                {"entity_id":"sensor.a_air","state":"45","attributes":{"friendly_name":"Living air","unit_of_measurement":"%"}}
            ]"#;
            Ok(zerolab_core::http::Response { status: 200, body: body.to_string(), headers: Vec::new() })
        }
    }

    #[test]
    fn entities_load_on_the_worker_thread_and_the_poll_installs_the_initial_selection() {
        let http: Arc<dyn Http> = Arc::new(SampleHttp);
        let mut f = PickerFlow::new(
            None,
            Vec::new(),
            Some(0),
            &[" light.kitchen ".to_string(), "sensor.a_air".to_string()],
            "https://ha.example.test/",
            "test-token",
            true,
            Some(http),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while matches!(f.state, State::Loading(_)) {
            f.poll();
            if matches!(f.state, State::Loading(_)) {
                assert!(std::time::Instant::now() < deadline, "the worker thread never answered");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        assert!(matches!(f.state, State::List), "the entities arrived on the thread and the poll installed them");
        // sorted by domain then name: light.alpha, light.kitchen, sensor.b_temp, sensor.a_air
        let ids: Vec<&str> = f.entities.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["light.alpha", "light.kitchen", "sensor.b_temp", "sensor.a_air"]);
        assert_eq!(f.selected_ids(), vec!["light.kitchen".to_string(), "sensor.a_air".to_string()]);
        assert_eq!(f.entities[2].unit.as_deref(), Some("°C"));
        // a second poll with nothing new reports no change
        assert!(!f.poll());
    }

    #[test]
    fn the_demo_scene_is_sorted_and_draws_on_both_screens() {
        let mut f = PickerFlow::demo();
        assert_eq!(f.selected_count(), 3);
        assert_eq!(f.selected_ids(), vec!["light.kitchen".to_string(), "lock.front_door".to_string(), "sensor.living_temp".to_string()]);
        let fonts = Fonts::fallback();
        for (w, h) in [(320, 170), (320, 240)] {
            for lang in [Lang::Fr, Lang::En, Lang::Ja, Lang::Zh] {
                let mut c = Canvas::new(w, h, 0);
                f.draw(&mut c, &fonts, lang, ThemeKind::Dark);
                let mut g = Canvas::new(w, h, 0);
                f.draw(&mut g, &fonts, lang, ThemeKind::Light);
                assert_ne!(c.to_rgb565(), g.to_rgb565());
            }
        }
        // filter view for the PNG scene
        f.set_filter("temp");
        assert_eq!(f.focus, Focus::Filter);
        let mut c = Canvas::new(320, 170, 0);
        f.draw(&mut c, &fonts, Lang::Ja, ThemeKind::Dark);
    }
}
