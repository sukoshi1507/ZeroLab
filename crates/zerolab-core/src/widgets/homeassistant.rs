//! `homeassistant` widget: REST states only (`Authorization: Bearer TOKEN`).
//!
//! Without `entities`, `GET /api/states` is summarized (doors/windows, locks, lights, people,
//! thermostats). With `entities`, each listed entity is read through `GET /api/states/<id>` and
//! the tile shows the first one.
use crate::http::{Http, Request};
use crate::widget::{Health, Line, Widget, WidgetState};
use serde::Deserialize;

pub struct HomeAssistant {
    pub name: String,
    pub url: String,
    pub token: String,
    /// Empty means summary mode; otherwise one state per listed entity.
    pub entities: Vec<String>,
    pub insecure: bool,
}

/// Most entities [`list_entities`] returns.
pub const ENTITY_LIMIT: usize = 500;

/// One Home Assistant entity as the picker lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityInfo {
    pub id: String,
    pub name: String,
    pub domain: String,
    pub state: String,
    /// Unit of measurement (`attributes.unit_of_measurement`), when the entity has one.
    pub unit: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Attributes {
    friendly_name: Option<String>,
    device_class: Option<String>,
    current_temperature: Option<f64>,
    unit_of_measurement: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct State {
    entity_id: String,
    state: Option<String>,
    attributes: Attributes,
}

fn shown_state(s: &State) -> &str {
    s.state.as_deref().map(str::trim).filter(|v| !v.is_empty()).unwrap_or("unknown")
}

fn friendly(s: &State) -> &str {
    if let Some(name) = s.attributes.friendly_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        return name;
    }
    let id = s.entity_id.trim();
    if id.is_empty() {
        "?"
    } else {
        id
    }
}

fn is_unavailable(state: &str) -> bool {
    let s = state.to_ascii_lowercase();
    s == "unavailable" || s == "unknown"
}

fn bearer(token: &str) -> Vec<(String, String)> {
    vec![("Authorization".to_string(), format!("Bearer {token}"))]
}

/// Fetches every entity (`GET /api/states`) for the picker: id, friendly name (falling back to the id), domain,
/// state and unit, sorted by domain then name and capped at [`ENTITY_LIMIT`] entries.
pub fn list_entities(http: &dyn Http, url: &str, token: &str, insecure: bool) -> Result<Vec<EntityInfo>, String> {
    let base = url.trim().trim_end_matches('/');
    let req = Request { method: "GET", url: format!("{base}/api/states"), headers: bearer(token), insecure, ..Default::default() };
    let reply = http.send(&req)?;
    if matches!(reply.status, 401 | 403) {
        return Err("authentication failed".to_string());
    }
    if !(200..300).contains(&reply.status) {
        return Err(format!("states: HTTP {}", reply.status));
    }
    let states: Vec<State> = serde_json::from_str(&reply.body).map_err(|e| format!("states: bad JSON: {e}"))?;
    let mut entities = Vec::with_capacity(states.len().min(ENTITY_LIMIT));
    for s in &states {
        let id = s.entity_id.trim();
        if id.is_empty() {
            continue;
        }
        let domain = id.split_once('.').map(|(d, _)| d).unwrap_or("");
        let unit = s.attributes.unit_of_measurement.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(str::to_string);
        entities.push(EntityInfo {
            id: id.to_string(),
            name: friendly(s).to_string(),
            domain: domain.to_string(),
            state: shown_state(s).to_string(),
            unit,
        });
    }
    entities.sort_by(|a, b| {
        a.domain
            .to_ascii_lowercase()
            .cmp(&b.domain.to_ascii_lowercase())
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    entities.truncate(ENTITY_LIMIT);
    Ok(entities)
}

fn summary(states: &[State]) -> WidgetState {
    let mut door_lines = Vec::new();
    let mut lock_lines = Vec::new();
    let mut climate_lines = Vec::new();
    let mut open_doors = 0usize;
    let mut unlocked = 0usize;
    let mut lights = 0usize;
    let mut lights_on = 0usize;
    let mut persons = 0usize;
    let mut home = 0usize;

    for s in states {
        let id = s.entity_id.trim();
        let domain = id.split_once('.').map(|(d, _)| d).unwrap_or("");
        let state = shown_state(s);
        let lower = state.to_ascii_lowercase();
        let name = friendly(s);
        match domain {
            "binary_sensor" => {
                let class = s.attributes.device_class.as_deref().unwrap_or("").trim().to_ascii_lowercase();
                if matches!(class.as_str(), "door" | "window" | "opening") {
                    let label = match lower.as_str() {
                        "on" => {
                            open_doors += 1;
                            "open"
                        }
                        "off" => "closed",
                        _ => state,
                    };
                    let health = if lower == "off" { Health::Ok } else { Health::Warn };
                    door_lines.push(Line { text: format!("{name}: {label}"), health });
                }
            }
            "lock" => {
                if lower == "unlocked" {
                    unlocked += 1;
                }
                let health = if lower == "locked" { Health::Ok } else { Health::Warn };
                lock_lines.push(Line { text: format!("{name}: {state}"), health });
            }
            "light" => {
                lights += 1;
                if lower == "on" {
                    lights_on += 1;
                }
            }
            "person" => {
                persons += 1;
                let away = lower.is_empty() || lower == "not_home" || is_unavailable(&lower);
                if !away {
                    home += 1;
                }
            }
            "climate" => {
                let health = if is_unavailable(&lower) { Health::Warn } else { Health::Ok };
                let mut text = format!("{name}: {state}");
                if let Some(temp) = s.attributes.current_temperature.filter(|t| t.is_finite()) {
                    text.push_str(&format!(" · {temp:.1} °C"));
                }
                climate_lines.push(Line { text, health });
            }
            _ => {}
        }
    }

    let mut lines = Vec::with_capacity(door_lines.len() + lock_lines.len() + climate_lines.len() + 2);
    lines.extend(door_lines);
    lines.extend(lock_lines);
    if lights > 0 {
        lines.push(Line { text: format!("Lights: {lights_on}/{lights} on"), health: Health::Ok });
    }
    if persons > 0 {
        lines.push(Line { text: format!("People: {home}/{persons} home"), health: Health::Ok });
    }
    lines.extend(climate_lines);

    let health = if open_doors > 0 || unlocked > 0 || lines.iter().any(|l| l.health == Health::Warn) { Health::Warn } else { Health::Ok };
    WidgetState {
        health,
        main: format!("{open_doors} open"),
        detail: format!("{lights_on} lights · {unlocked} unlocked · {home}/{persons} home"),
        lines,
    }
}

fn entities_tile(states: &[State]) -> WidgetState {
    let Some(first) = states.first() else {
        return WidgetState::down("no entities");
    };
    let mut warn = false;
    let mut lines = Vec::with_capacity(states.len());
    for s in states {
        let state = shown_state(s);
        let health = if is_unavailable(state) {
            warn = true;
            Health::Warn
        } else {
            Health::Ok
        };
        lines.push(Line { text: format!("{}: {state}", friendly(s)), health });
    }
    WidgetState {
        health: if warn { Health::Warn } else { Health::Ok },
        main: shown_state(first).to_string(),
        detail: friendly(first).to_string(),
        lines,
    }
}

impl HomeAssistant {
    fn fetch_all(&self, http: &dyn Http, base: &str) -> WidgetState {
        let req = Request {
            method: "GET",
            url: format!("{base}/api/states"),
            headers: bearer(&self.token),
            insecure: self.insecure,
            ..Default::default()
        };
        let reply = match http.send(&req) {
            Ok(r) => r,
            Err(e) => return WidgetState::down(e),
        };
        if matches!(reply.status, 401 | 403) {
            return WidgetState::down("authentication failed");
        }
        if !(200..300).contains(&reply.status) {
            return WidgetState::down(format!("states: HTTP {}", reply.status));
        }
        let states: Vec<State> = match serde_json::from_str(&reply.body) {
            Ok(s) => s,
            Err(e) => return WidgetState::down(format!("states: bad JSON: {e}")),
        };
        summary(&states)
    }

    fn fetch_one(&self, http: &dyn Http, base: &str, entity: &str) -> Result<State, WidgetState> {
        let req = Request {
            method: "GET",
            url: format!("{base}/api/states/{entity}"),
            headers: bearer(&self.token),
            insecure: self.insecure,
            ..Default::default()
        };
        let reply = match http.send(&req) {
            Ok(r) => r,
            Err(e) => return Err(WidgetState::down(e)),
        };
        if matches!(reply.status, 401 | 403) {
            return Err(WidgetState::down("authentication failed"));
        }
        if !(200..300).contains(&reply.status) {
            return Err(WidgetState::down(format!("{entity}: HTTP {}", reply.status)));
        }
        serde_json::from_str(&reply.body).map_err(|e| WidgetState::down(format!("{entity}: bad JSON: {e}")))
    }

    fn fetch_entities(&self, http: &dyn Http, base: &str, ids: &[&str]) -> WidgetState {
        let mut states = Vec::with_capacity(ids.len());
        for id in ids {
            match self.fetch_one(http, base, id) {
                Ok(s) => states.push(s),
                Err(st) => return st,
            }
        }
        entities_tile(&states)
    }
}

impl Widget for HomeAssistant {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let base = self.url.trim().trim_end_matches('/');
        let ids: Vec<&str> = self.entities.iter().map(|e| e.trim()).filter(|e| !e.is_empty()).collect();
        if ids.is_empty() {
            self.fetch_all(http, base)
        } else {
            self.fetch_entities(http, base, &ids)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Response};
    use std::sync::Mutex;

    const STATES: &str = r#"[
        {"entity_id":"binary_sensor.front_door","state":"on","attributes":{"device_class":"door","friendly_name":"Front door"}},
        {"entity_id":"binary_sensor.kitchen_window","state":"off","attributes":{"device_class":"window","friendly_name":"Kitchen window"}},
        {"entity_id":"binary_sensor.garage_opening","state":"on","attributes":{"device_class":"opening","friendly_name":"Garage"}},
        {"entity_id":"binary_sensor.hall_motion","state":"on","attributes":{"device_class":"motion","friendly_name":"Hall motion"}},
        {"entity_id":"lock.front","state":"unlocked","attributes":{"friendly_name":"Front lock"}},
        {"entity_id":"lock.back","state":"locked","attributes":{"friendly_name":"Back lock"}},
        {"entity_id":"light.kitchen","state":"on","attributes":{"friendly_name":"Kitchen light"}},
        {"entity_id":"light.living","state":"off","attributes":{"friendly_name":"Living light"}},
        {"entity_id":"light.bedroom","state":"on"},
        {"entity_id":"person.alice","state":"home","attributes":{"friendly_name":"Alice"}},
        {"entity_id":"person.bob","state":"not_home","attributes":{"friendly_name":"Bob"}},
        {"entity_id":"person.carol","state":"work"},
        {"entity_id":"climate.living","state":"heat","attributes":{"friendly_name":"Living thermostat","current_temperature":21.5}},
        {"entity_id":"sensor.temp","state":"21.5","attributes":{"friendly_name":"Temp"}}
    ]"#;

    const CALM: &str = r#"[
        {"entity_id":"binary_sensor.front_door","state":"off","attributes":{"device_class":"door","friendly_name":"Front door"}},
        {"entity_id":"lock.front","state":"locked","attributes":{"friendly_name":"Front lock"}},
        {"entity_id":"light.kitchen","state":"off","attributes":{"friendly_name":"Kitchen light"}},
        {"entity_id":"person.alice","state":"home","attributes":{"friendly_name":"Alice"}},
        {"entity_id":"climate.living","state":"off","attributes":{"friendly_name":"Living thermostat"}}
    ]"#;

    const ALL_ON: &str = r#"[
        {"entity_id":"binary_sensor.window","state":"on","attributes":{"device_class":"window"}},
        {"entity_id":"lock.side","state":"jammed"},
        {"entity_id":"light.hall","state":"unavailable","attributes":{"friendly_name":"Hall light"}},
        {"entity_id":"person.dan","state":"unknown"},
        {"entity_id":"climate.office","state":"unavailable","attributes":{"friendly_name":"Office"}}
    ]"#;

    const LIGHT: &str = r#"{"entity_id":"light.kitchen","state":"on","attributes":{"friendly_name":"Kitchen light"}}"#;
    const LOCK: &str = r#"{"entity_id":"lock.front","state":"unlocked","attributes":{"friendly_name":"Front lock"}}"#;
    const SENSOR: &str = r#"{"entity_id":"sensor.hall","state":"unavailable","attributes":{}}"#;
    const TEMP: &str = r#"{"entity_id":"sensor.temp","state":"21.5","attributes":{"friendly_name":"Temperature"}}"#;

    const URL: &str = "http://ha.test:8123";

    fn widget() -> HomeAssistant {
        HomeAssistant { name: "ha".into(), url: URL.into(), token: "test-token".into(), entities: Vec::new(), insecure: true }
    }

    fn header<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
        req.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    struct Spy {
        fake: Fake,
        log: Mutex<Vec<Request>>,
    }

    impl Spy {
        fn new(answers: Vec<(&'static str, u16, &'static str)>) -> Self {
            Self { fake: Fake(answers), log: Mutex::new(Vec::new()) }
        }

        fn requests(&self) -> Vec<Request> {
            self.log.lock().expect("spy log").clone()
        }
    }

    impl Http for Spy {
        fn send(&self, req: &Request) -> Result<Response, String> {
            self.log.lock().expect("spy log").push(req.clone());
            self.fake.send(req)
        }
    }

    #[test]
    fn summary_counts_openings_locks_lights_people_and_thermostats() {
        let mut w = widget();
        let spy = Spy::new(vec![("/api/states", 200, STATES)]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "2 open");
        assert_eq!(st.detail, "2 lights · 1 unlocked · 2/3 home");
        assert_eq!(st.lines.len(), 8);
        assert_eq!(st.lines[0].text, "Front door: open");
        assert_eq!(st.lines[0].health, Health::Warn);
        assert_eq!(st.lines[1].text, "Kitchen window: closed");
        assert_eq!(st.lines[1].health, Health::Ok);
        assert_eq!(st.lines[2].text, "Garage: open");
        assert_eq!(st.lines[2].health, Health::Warn);
        assert_eq!(st.lines[3].text, "Front lock: unlocked");
        assert_eq!(st.lines[3].health, Health::Warn);
        assert_eq!(st.lines[4].text, "Back lock: locked");
        assert_eq!(st.lines[4].health, Health::Ok);
        assert_eq!(st.lines[5].text, "Lights: 2/3 on");
        assert_eq!(st.lines[5].health, Health::Ok);
        assert_eq!(st.lines[6].text, "People: 2/3 home");
        assert_eq!(st.lines[6].health, Health::Ok);
        assert_eq!(st.lines[7].text, "Living thermostat: heat · 21.5 °C");
        assert_eq!(st.lines[7].health, Health::Ok);
        assert!(!st.lines.iter().any(|l| l.text.contains("Hall motion")), "motion sensors are not openings");
        assert_eq!(w.name(), "ha");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].url, format!("{URL}/api/states"));
        assert_eq!(header(&reqs[0], "Authorization"), Some("Bearer test-token"));
        assert!(reqs[0].insecure);
        assert!(reqs[0].body.is_none());
    }

    #[test]
    fn closed_and_locked_is_ok() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![("/api/states", 200, CALM)]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "0 open");
        assert_eq!(st.detail, "0 lights · 0 unlocked · 1/1 home");
        assert_eq!(st.lines.len(), 5);
        assert_eq!(st.lines[0].text, "Front door: closed");
        assert_eq!(st.lines[1].text, "Front lock: locked");
        assert_eq!(st.lines[2].text, "Lights: 0/1 on");
        assert_eq!(st.lines[3].text, "People: 1/1 home");
        assert_eq!(st.lines[4].text, "Living thermostat: off");
        assert!(st.lines.iter().all(|l| l.health == Health::Ok));
    }

    #[test]
    fn missing_friendly_name_and_odd_states_still_show() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![("/api/states", 200, ALL_ON)]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "1 open");
        assert_eq!(st.detail, "0 lights · 0 unlocked · 0/1 home");
        assert_eq!(st.lines[0].text, "binary_sensor.window: open");
        assert_eq!(st.lines[0].health, Health::Warn);
        assert_eq!(st.lines[1].text, "lock.side: jammed");
        assert_eq!(st.lines[1].health, Health::Warn);
        assert_eq!(st.lines[2].text, "Lights: 0/1 on");
        assert_eq!(st.lines[3].text, "People: 0/1 home");
        assert_eq!(st.lines[4].text, "Office: unavailable");
        assert_eq!(st.lines[4].health, Health::Warn);
    }

    #[test]
    fn entities_mode_shows_each_state_and_first_on_tile() {
        let mut w = widget();
        w.url = format!("{URL}/");
        w.entities = vec!["light.kitchen".into(), "lock.front".into(), "sensor.hall".into()];
        let spy = Spy::new(vec![
            ("/api/states/light.kitchen", 200, LIGHT),
            ("/api/states/lock.front", 200, LOCK),
            ("/api/states/sensor.hall", 200, SENSOR),
        ]);
        let st = w.fetch(&spy);
        assert_eq!(st.main, "on", "tile is the first entity");
        assert_eq!(st.detail, "Kitchen light");
        assert_eq!(st.health, Health::Warn, "unavailable entity warns");
        assert_eq!(st.lines.len(), 3);
        assert_eq!(st.lines[0].text, "Kitchen light: on");
        assert_eq!(st.lines[0].health, Health::Ok);
        assert_eq!(st.lines[1].text, "Front lock: unlocked");
        assert_eq!(st.lines[1].health, Health::Ok);
        assert_eq!(st.lines[2].text, "sensor.hall: unavailable");
        assert_eq!(st.lines[2].health, Health::Warn);

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].url, format!("{URL}/api/states/light.kitchen"));
        assert_eq!(reqs[1].url, format!("{URL}/api/states/lock.front"));
        assert_eq!(reqs[2].url, format!("{URL}/api/states/sensor.hall"));
        for r in &reqs {
            assert_eq!(r.method, "GET");
            assert_eq!(header(r, "Authorization"), Some("Bearer test-token"));
            assert!(r.insecure);
        }

        // One numeric entity: the state is the tile main and everything is Ok.
        w.entities = vec!["sensor.temp".into()];
        let st = w.fetch(&Fake(vec![("/api/states/sensor.temp", 200, TEMP)]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "21.5");
        assert_eq!(st.detail, "Temperature");
        assert_eq!(st.lines[0].text, "Temperature: 21.5");

        // Blank entries are ignored; with no real entity left the summary mode is used.
        w.entities = vec!["  ".into(), "".into()];
        let st = w.fetch(&Fake(vec![("/api/states", 200, CALM)]));
        assert_eq!(st.main, "0 open");
    }

    #[test]
    fn http_and_json_errors_are_down() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert_eq!(st.detail, "unreachable");
        assert!(st.lines.is_empty());

        let st = w.fetch(&Fake(vec![("/api/states", 401, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        let st = w.fetch(&Fake(vec![("/api/states", 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "states: HTTP 500");

        let st = w.fetch(&Fake(vec![("/api/states", 200, "not json")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("states: bad JSON:"), "{}", st.detail);

        w.entities = vec!["light.kitchen".into()];
        let st = w.fetch(&Fake(vec![("/api/states/light.kitchen", 404, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "light.kitchen: HTTP 404");

        let st = w.fetch(&Fake(vec![("/api/states/light.kitchen", 200, "not json")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("light.kitchen: bad JSON:"), "{}", st.detail);

        let st = w.fetch(&Fake(vec![("/api/states/light.kitchen", 403, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        let st = w.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "unreachable");
    }

    /// Answers one fixed status and body, chosen at run time (the 500-entity cap needs a built string).
    struct Once {
        status: u16,
        body: String,
    }

    impl Http for Once {
        fn send(&self, _req: &Request) -> Result<Response, String> {
            Ok(Response { status: self.status, body: self.body.clone(), headers: Vec::new() })
        }
    }

    #[test]
    fn list_entities_sorts_by_domain_then_name_and_keeps_the_unit() {
        let body = r#"[
            {"entity_id":"sensor.living_temp","state":"21.5","attributes":{"friendly_name":"Living temperature","unit_of_measurement":"°C"}},
            {"entity_id":"light.kitchen","state":"on","attributes":{"friendly_name":"Kitchen light"}},
            {"entity_id":"binary_sensor.front_door","state":"off","attributes":{"device_class":"door","friendly_name":"Front door"}},
            {"entity_id":"light.alpha","state":"off","attributes":{"friendly_name":"Alpha lamp"}},
            {"entity_id":"sensor.hall","state":"unavailable","attributes":{}},
            {"entity_id":"  ","state":"on","attributes":{}}
        ]"#;
        let spy = Spy::new(vec![("/api/states", 200, body)]);
        let entities = list_entities(&spy, &format!("{URL}/"), "test-token", true).unwrap();
        let ids: Vec<&str> = entities.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            ["binary_sensor.front_door", "light.alpha", "light.kitchen", "sensor.living_temp", "sensor.hall"],
            "sorted by domain then name, blank ids dropped"
        );
        assert_eq!(entities[0].name, "Front door");
        assert_eq!(entities[0].domain, "binary_sensor");
        assert_eq!(entities[0].state, "off");
        assert_eq!(entities[0].unit, None);
        // no friendly name: the id is the name; a blank unit is not kept
        assert_eq!(entities[4].name, "sensor.hall");
        assert_eq!(entities[4].unit, None);
        assert_eq!(entities[3].unit.as_deref(), Some("°C"));
        assert_eq!(entities[3].name, "Living temperature");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].url, format!("{URL}/api/states"));
        assert_eq!(header(&reqs[0], "Authorization"), Some("Bearer test-token"));
        assert!(reqs[0].insecure);
    }

    #[test]
    fn list_entities_caps_the_answer_at_five_hundred() {
        let entries: Vec<String> =
            (0..600).map(|i| format!(r#"{{"entity_id":"sensor.e{i:03}","state":"{i}","attributes":{{}}}}"#)).collect();
        let once = Once { status: 200, body: format!("[{}]", entries.join(",")) };
        let entities = list_entities(&once, URL, "t", false).unwrap();
        assert_eq!(entities.len(), ENTITY_LIMIT);
        assert_eq!(entities[0].id, "sensor.e000");
        assert_eq!(entities[ENTITY_LIMIT - 1].id, "sensor.e499");
    }

    #[test]
    fn list_entities_reports_auth_http_and_json_errors() {
        let auth = list_entities(&Fake(vec![("/api/states", 403, "")]), URL, "t", true).unwrap_err();
        assert_eq!(auth, "authentication failed");
        let http = list_entities(&Fake(vec![("/api/states", 502, "")]), URL, "t", true).unwrap_err();
        assert_eq!(http, "states: HTTP 502");
        let json = list_entities(&Fake(vec![("/api/states", 200, "nope")]), URL, "t", true).unwrap_err();
        assert!(json.starts_with("states: bad JSON:"), "{json}");
        let unreachable = list_entities(&Fake(vec![]), URL, "t", true).unwrap_err();
        assert_eq!(unreachable, "unreachable");
    }
}
