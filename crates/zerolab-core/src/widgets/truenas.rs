//! `truenas` widget: TrueNAS SCALE 25.04 REST API v2.0 (`/api/v2.0/app`, `/pool`, `/alert`, `/system/info`).
//!
//! Requests sit behind the file-private [`Transport`] trait (`get(path) -> Result<String, String>`)
//! so a websocket (JSON-RPC) transport can replace the REST one later without touching the tile.
use crate::http::{Http, Request};
use crate::widget::{Health, Line, Widget, WidgetState};
use serde::de::DeserializeOwned;
use serde::Deserialize;

pub struct TrueNas {
    pub name: String,
    pub url: String,
    pub api_key: String,
    /// Accept a self-signed certificate (TrueNAS ships one): defaults to true.
    pub insecure: bool,
}

impl Default for TrueNas {
    fn default() -> Self {
        Self { name: String::new(), url: String::new(), api_key: String::new(), insecure: true }
    }
}

impl TrueNas {
    pub fn new(name: impl Into<String>, url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self { name: name.into(), url: url.into(), api_key: api_key.into(), ..Self::default() }
    }
}

/// One `GET` against the API; REST now, websocket later.
trait Transport {
    fn get(&self, path: &str) -> Result<String, String>;
}

struct RestTransport<'a> {
    http: &'a dyn Http,
    base: String,
    api_key: String,
    insecure: bool,
}

impl Transport for RestTransport<'_> {
    fn get(&self, path: &str) -> Result<String, String> {
        let req = Request {
            method: "GET",
            url: format!("{}{path}", self.base),
            headers: vec![("Authorization".to_string(), format!("Bearer {}", self.api_key))],
            insecure: self.insecure,
            ..Default::default()
        };
        let reply = self.http.send(&req)?;
        if matches!(reply.status, 401 | 403) {
            return Err("authentication failed".into());
        }
        if !(200..300).contains(&reply.status) {
            return Err(format!("{path}: HTTP {}", reply.status));
        }
        Ok(reply.body)
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct App {
    id: String,
    name: String,
    state: Option<String>,
    status: Option<String>,
}

impl App {
    fn display_name(&self) -> &str {
        if !self.name.trim().is_empty() {
            self.name.trim()
        } else if !self.id.trim().is_empty() {
            self.id.trim()
        } else {
            "?"
        }
    }

    fn state_text(&self) -> &str {
        self.state
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| self.status.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or("unknown")
    }

    fn is_running(&self) -> bool {
        let s = self.state_text().to_ascii_uppercase();
        s == "RUNNING" || s == "ACTIVE"
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Pool {
    name: String,
    status: Option<String>,
    healthy: Option<bool>,
    size: Option<f64>,
    allocated: Option<f64>,
}

impl Pool {
    fn severity(&self) -> (Health, String) {
        let raw = self.status.as_deref().unwrap_or("").trim().to_ascii_uppercase();
        let status = if raw.is_empty() { "UNKNOWN".to_string() } else { raw };
        let mut health = match status.as_str() {
            "ONLINE" => Health::Ok,
            "DEGRADED" => Health::Warn,
            "FAULTED" | "OFFLINE" | "UNAVAIL" | "REMOVED" => Health::Down,
            _ => Health::Warn,
        };
        if self.healthy == Some(false) && health == Health::Ok {
            health = Health::Warn;
        }
        (health, status)
    }

    fn usage(&self) -> Option<(f64, f64, f64)> {
        let size = self.size.filter(|v| v.is_finite() && *v > 0.0)?;
        let allocated = self.allocated.filter(|v| v.is_finite() && *v >= 0.0)?;
        Some((allocated / size * 100.0, allocated, size))
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Alert {
    level: Option<String>,
    formatted: Option<String>,
    text: Option<String>,
    dismissed: Option<bool>,
}

impl Alert {
    fn message(&self) -> String {
        let raw = self
            .formatted
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| self.text.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or("alert");
        raw.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SystemInfo {
    uptime: Option<String>,
    uptime_seconds: Option<f64>,
}

impl SystemInfo {
    fn uptime_text(&self) -> String {
        if let Some(secs) = self.uptime_seconds.filter(|s| s.is_finite() && *s >= 0.0) {
            return fmt_uptime(secs);
        }
        if let Some(text) = self.uptime.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return text.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        "unknown".into()
    }
}

fn worse(a: Health, b: Health) -> Health {
    match (a, b) {
        (Health::Down, _) | (_, Health::Down) => Health::Down,
        (Health::Warn, _) | (_, Health::Warn) => Health::Warn,
        _ => Health::Ok,
    }
}

fn fmt_pct(pct: f64) -> String {
    if (pct - pct.round()).abs() < 0.05 {
        format!("{pct:.0}")
    } else {
        format!("{pct:.1}")
    }
}

/// Both numbers in the unit of the total, e.g. `4.5/10.0 TiB` or `950/1000 B`.
fn fmt_pair(part: f64, total: f64) -> String {
    if !part.is_finite() || !total.is_finite() || part < 0.0 || total < 0.0 {
        return "-".into();
    }
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut scaled_total = total;
    let mut unit = 0usize;
    while scaled_total >= 1024.0 && unit < UNITS.len() - 1 {
        scaled_total /= 1024.0;
        unit += 1;
    }
    let scaled_part = part / 1024.0_f64.powi(unit as i32);
    if unit == 0 {
        format!("{scaled_part:.0}/{scaled_total:.0} B")
    } else {
        format!("{scaled_part:.1}/{scaled_total:.1} {}", UNITS[unit])
    }
}

fn fmt_uptime(secs: f64) -> String {
    let total = secs.floor() as u64;
    let days = total / 86_400;
    let hours = (total % 86_400) / 3_600;
    let minutes = (total % 3_600) / 60;
    let seconds = total % 60;
    if days > 0 {
        format!("{days}d {hours}h {minutes}m")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

fn level_health(level: &str) -> Health {
    match level {
        "INFO" | "NOTICE" => Health::Ok,
        "WARNING" => Health::Warn,
        "ERROR" | "CRITICAL" | "ALERT" | "EMERGENCY" => Health::Down,
        _ => Health::Warn,
    }
}

fn get_json<T: DeserializeOwned>(transport: &dyn Transport, path: &str, what: &str) -> Result<T, String> {
    let body = transport.get(path)?;
    serde_json::from_str(&body).map_err(|e| format!("{what}: bad JSON: {e}"))
}

fn tile(apps: &[App], pools: &[Pool], alerts: &[Alert], info: &SystemInfo) -> WidgetState {
    let mut lines = Vec::new();
    let mut health = Health::Ok;

    let mut running = 0usize;
    for app in apps {
        let state = app.state_text();
        let is_running = app.is_running();
        if is_running {
            running += 1;
        }
        let app_health = if is_running { Health::Ok } else { Health::Warn };
        health = worse(health, app_health);
        lines.push(Line { text: format!("App {}: {state}", app.display_name()), health: app_health });
    }

    for pool in pools {
        let (pool_health, status) = pool.severity();
        let mut line_health = pool_health;
        let name = if pool.name.trim().is_empty() { "?" } else { pool.name.trim() };
        let text = match pool.usage() {
            Some((pct, allocated, size)) => {
                if pct > 90.0 {
                    line_health = worse(line_health, Health::Warn);
                }
                format!("Pool {name}: {status} · {} % · {}", fmt_pct(pct), fmt_pair(allocated, size))
            }
            None => format!("Pool {name}: {status}"),
        };
        health = worse(health, line_health);
        lines.push(Line { text, health: line_health });
    }

    let mut active_alerts = 0usize;
    for alert in alerts.iter().filter(|a| a.dismissed != Some(true)) {
        active_alerts += 1;
        let level = alert.level.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("UNKNOWN").to_ascii_uppercase();
        let alert_health = level_health(&level);
        health = worse(health, alert_health);
        lines.push(Line { text: format!("Alert {level}: {}", alert.message()), health: alert_health });
    }

    lines.push(Line { text: format!("Uptime: {}", info.uptime_text()), health: Health::Ok });

    WidgetState {
        health,
        main: format!("{running}/{} apps running", apps.len()),
        detail: format!("{} pools · {active_alerts} alerts", pools.len()),
        lines,
    }
}

impl TrueNas {
    fn fetch_with(&self, transport: &dyn Transport) -> WidgetState {
        let apps: Vec<App> = match get_json(transport, "/api/v2.0/app", "app") {
            Ok(v) => v,
            Err(e) => return WidgetState::down(e),
        };
        let pools: Vec<Pool> = match get_json(transport, "/api/v2.0/pool", "pool") {
            Ok(v) => v,
            Err(e) => return WidgetState::down(e),
        };
        let alerts: Vec<Alert> = match get_json(transport, "/api/v2.0/alert", "alert") {
            Ok(v) => v,
            Err(e) => return WidgetState::down(e),
        };
        let info: SystemInfo = match get_json(transport, "/api/v2.0/system/info", "system/info") {
            Ok(v) => v,
            Err(e) => return WidgetState::down(e),
        };
        tile(&apps, &pools, &alerts, &info)
    }
}

impl Widget for TrueNas {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let transport = RestTransport {
            http,
            base: self.url.trim().trim_end_matches('/').to_string(),
            api_key: self.api_key.clone(),
            insecure: self.insecure,
        };
        self.fetch_with(&transport)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Response};
    use std::sync::Mutex;

    const APPS: &str = r#"[
        {"id":"nextcloud","name":"nextcloud","state":"RUNNING"},
        {"id":"plex","name":"plex","state":"RUNNING"}
    ]"#;
    const POOLS: &str = r#"[
        {"name":"tank","status":"ONLINE","healthy":true,"size":10995116277760,"allocated":4947802324992}
    ]"#;
    const ALERTS_WARN: &str = r#"[
        {"id":"1","level":"WARNING","formatted":"Pool tank is 45% full","text":"ignored","dismissed":false},
        {"id":"2","level":"INFO","formatted":"Dismissed notice","dismissed":true}
    ]"#;
    const ALERTS_NONE: &str = r#"[]"#;
    const INFO: &str = r#"{"hostname":"nas.test","version":"25.04.0","uptime":"12 days, 4:32:10","uptime_seconds":1053120}"#;

    const MIXED_APPS: &str = r#"[
        {"id":"nextcloud","name":"nextcloud","state":"RUNNING"},
        {"id":"plex","name":"plex","state":"STOPPED"},
        {"id":"notes","status":"CRASHED"}
    ]"#;
    const MIXED_POOLS: &str = r#"[
        {"name":"tank","status":"ONLINE","healthy":true,"size":10995116277760,"allocated":10445360463872},
        {"name":"backup","status":"DEGRADED","healthy":false,"size":2199023255552,"allocated":1099511627776}
    ]"#;
    const ALERTS_CRITICAL: &str = r#"[
        {"level":"CRITICAL","formatted":"Disk ada1 failed","dismissed":false},
        {"level":"INFO","text":"Old info","dismissed":true}
    ]"#;

    const URL: &str = "http://nas.test";

    fn widget() -> TrueNas {
        TrueNas::new("nas", URL, "test-api-key")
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

    struct FakeTransport {
        answers: Vec<(&'static str, Result<&'static str, &'static str>)>,
    }

    impl FakeTransport {
        fn new(apps: &'static str, pools: &'static str, alerts: &'static str, info: &'static str) -> Self {
            Self {
                answers: vec![
                    ("/api/v2.0/app", Ok(apps)),
                    ("/api/v2.0/pool", Ok(pools)),
                    ("/api/v2.0/alert", Ok(alerts)),
                    ("/api/v2.0/system/info", Ok(info)),
                ],
            }
        }

        fn failing(path: &'static str, error: &'static str) -> Self {
            Self { answers: vec![(path, Err(error))] }
        }
    }

    impl Transport for FakeTransport {
        fn get(&self, path: &str) -> Result<String, String> {
            match self.answers.iter().find(|(p, _)| *p == path) {
                Some((_, Ok(body))) => Ok((*body).to_string()),
                Some((_, Err(e))) => Err((*e).to_string()),
                None => Err("unreachable".to_string()),
            }
        }
    }

    #[test]
    fn ok_tile_lists_apps_pool_alert_and_uptime_and_sends_bearer_on_every_call() {
        let mut w = widget();
        w.url = format!("{URL}/");
        let spy = Spy::new(vec![
            ("/api/v2.0/app", 200, APPS),
            ("/api/v2.0/pool", 200, POOLS),
            ("/api/v2.0/alert", 200, ALERTS_WARN),
            ("/api/v2.0/system/info", 200, INFO),
        ]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Warn, "a WARNING alert warns");
        assert_eq!(st.main, "2/2 apps running");
        assert_eq!(st.detail, "1 pools · 1 alerts");
        assert_eq!(st.lines.len(), 5);
        assert_eq!(st.lines[0].text, "App nextcloud: RUNNING");
        assert_eq!(st.lines[0].health, Health::Ok);
        assert_eq!(st.lines[1].text, "App plex: RUNNING");
        assert_eq!(st.lines[2].text, "Pool tank: ONLINE · 45 % · 4.5/10.0 TiB");
        assert_eq!(st.lines[2].health, Health::Ok);
        assert_eq!(st.lines[3].text, "Alert WARNING: Pool tank is 45% full");
        assert_eq!(st.lines[3].health, Health::Warn);
        assert_eq!(st.lines[4].text, "Uptime: 12d 4h 32m");
        assert_eq!(st.lines[4].health, Health::Ok);
        assert_eq!(w.name(), "nas");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 4);
        assert_eq!(
            reqs.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(),
            vec![
                "http://nas.test/api/v2.0/app",
                "http://nas.test/api/v2.0/pool",
                "http://nas.test/api/v2.0/alert",
                "http://nas.test/api/v2.0/system/info",
            ]
        );
        for r in &reqs {
            assert_eq!(r.method, "GET");
            assert_eq!(header(r, "Authorization"), Some("Bearer test-api-key"));
            assert!(r.insecure, "insecure by default");
            assert!(r.body.is_none());
        }
        assert!(TrueNas::default().insecure);

        // insecure can be turned off, and no alert / retired alert leaves health Ok.
        w.insecure = false;
        let fake = Fake(vec![
            ("/api/v2.0/app", 200, APPS),
            ("/api/v2.0/pool", 200, POOLS),
            ("/api/v2.0/alert", 200, ALERTS_NONE),
            ("/api/v2.0/system/info", 200, INFO),
        ]);
        let st = w.fetch(&fake);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.detail, "1 pools · 0 alerts");
        assert_eq!(st.lines.len(), 4);
    }

    #[test]
    fn stopped_apps_degraded_pool_high_usage_and_critical_alert_are_reported() {
        let w = widget();
        let transport = FakeTransport::new(MIXED_APPS, MIXED_POOLS, ALERTS_CRITICAL, r#"{"uptime":"12 days, 4:32:10"}"#);
        let st = w.fetch_with(&transport);
        assert_eq!(st.health, Health::Down, "CRITICAL alert is down");
        assert_eq!(st.main, "1/3 apps running");
        assert_eq!(st.detail, "2 pools · 1 alerts");
        assert_eq!(st.lines.len(), 7);
        assert_eq!(st.lines[0].text, "App nextcloud: RUNNING");
        assert_eq!(st.lines[0].health, Health::Ok);
        assert_eq!(st.lines[1].text, "App plex: STOPPED");
        assert_eq!(st.lines[1].health, Health::Warn);
        assert_eq!(st.lines[2].text, "App notes: CRASHED");
        assert_eq!(st.lines[2].health, Health::Warn);
        assert_eq!(st.lines[3].text, "Pool tank: ONLINE · 95 % · 9.5/10.0 TiB");
        assert_eq!(st.lines[3].health, Health::Warn);
        assert_eq!(st.lines[4].text, "Pool backup: DEGRADED · 50 % · 1.0/2.0 TiB");
        assert_eq!(st.lines[4].health, Health::Warn);
        assert_eq!(st.lines[5].text, "Alert CRITICAL: Disk ada1 failed");
        assert_eq!(st.lines[5].health, Health::Down);
        assert_eq!(st.lines[6].text, "Uptime: 12 days, 4:32:10");
        assert_eq!(st.lines[6].health, Health::Ok);
    }

    #[test]
    fn faulted_pool_is_down_and_usage_edge_cases() {
        let w = widget();
        let pools = r#"[
            {"name":"tank","status":"FAULTED","size":1000,"allocated":900},
            {"name":"spare","status":"ONLINE","healthy":false},
            {"name":"full","status":"ONLINE","size":1000,"allocated":901}
        ]"#;
        let transport = FakeTransport::new(APPS, pools, ALERTS_NONE, r#"{"uptime_seconds":90}"#);
        let st = w.fetch_with(&transport);
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.lines.len(), 6); // 2 apps + 3 pools + uptime
        assert_eq!(st.lines[2].text, "Pool tank: FAULTED · 90 % · 900/1000 B");
        assert_eq!(st.lines[2].health, Health::Down);
        assert_eq!(st.lines[3].text, "Pool spare: ONLINE");
        assert_eq!(st.lines[3].health, Health::Warn);
        assert_eq!(st.lines[4].text, "Pool full: ONLINE · 90.1 % · 901/1000 B");
        assert_eq!(st.lines[4].health, Health::Warn);
        assert_eq!(st.lines[5].text, "Uptime: 1m 30s");
        assert_eq!(st.lines[5].health, Health::Ok);

        // Only a high usage or a stopped app warns, not down.
        let transport = FakeTransport::new(APPS, r#"[{"name":"tank","status":"ONLINE","size":1000,"allocated":901}]"#, ALERTS_NONE, "{}");
        let st = w.fetch_with(&transport);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.lines[3].text, "Uptime: unknown");

        let transport = FakeTransport::new(MIXED_APPS, r#"[{"name":"tank","status":"ONLINE"}]"#, ALERTS_NONE, r#"{"uptime_seconds":45}"#);
        let st = w.fetch_with(&transport);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.lines[0].health, Health::Ok);
        assert_eq!(st.lines[1].health, Health::Warn);
        assert_eq!(st.lines[4].text, "Uptime: 45s");
    }

    #[test]
    fn transport_and_json_errors_are_down() {
        let w = widget();
        let transport = FakeTransport::failing("/api/v2.0/app", "unreachable");
        let st = w.fetch_with(&transport);
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert_eq!(st.detail, "unreachable");
        assert!(st.lines.is_empty());

        // Each endpoint failing shows its own error, and bad JSON names the endpoint.
        let mut http = widget();
        let st = http.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "unreachable");

        let st = http.fetch(&Fake(vec![("/api/v2.0/app", 401, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        let st = http.fetch(&Fake(vec![("/api/v2.0/app", 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "/api/v2.0/app: HTTP 500");

        let st = http.fetch(&Fake(vec![("/api/v2.0/app", 200, "not json")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("app: bad JSON:"), "{}", st.detail);

        let st = http.fetch(&Fake(vec![("/api/v2.0/app", 200, "[]"), ("/api/v2.0/pool", 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "/api/v2.0/pool: HTTP 500");

        let st = http.fetch(&Fake(vec![("/api/v2.0/app", 200, "[]"), ("/api/v2.0/pool", 200, "[]"), ("/api/v2.0/alert", 200, "{}")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("alert: bad JSON:"), "{}", st.detail);

        let st = http.fetch(&Fake(vec![
            ("/api/v2.0/app", 200, "[]"),
            ("/api/v2.0/pool", 200, "[]"),
            ("/api/v2.0/alert", 200, "[]"),
            ("/api/v2.0/system/info", 200, "not json"),
        ]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("system/info: bad JSON:"), "{}", st.detail);
    }

    #[test]
    fn empty_answer_formats_defaults() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![
            ("/api/v2.0/app", 200, "[]"),
            ("/api/v2.0/pool", 200, "[]"),
            ("/api/v2.0/alert", 200, "[]"),
            ("/api/v2.0/system/info", 200, "{}"),
        ]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "0/0 apps running");
        assert_eq!(st.detail, "0 pools · 0 alerts");
        assert_eq!(st.lines.len(), 1);
        assert_eq!(st.lines[0].text, "Uptime: unknown");
    }
}
