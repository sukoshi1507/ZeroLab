//! `qbittorrent` widget: WebUI API v2 login, transfer info and active torrents.
//!
//! `POST /api/v2/auth/login` takes `username` and `password` as a form and answers `Ok.` with a
//! `Set-Cookie: SID=...` header; the session is then carried by `Request.cookie` (`curl -b`).
//! `GET /api/v2/transfer/info` gives the global speeds in bytes per second and `connection_status`
//! (`connected`, `firewalled`, `disconnected`), `GET /api/v2/torrents/info?filter=active` the active
//! torrents (`name`, `progress` 0..1, `dlspeed`, `upspeed` in bytes per second).
use crate::http::{Http, Request};
use crate::widget::{ActionInfo, Health, Line, Widget, WidgetState, ACTIONS_DISABLED};
use serde::de::DeserializeOwned;
use serde::Deserialize;

/// qBittorrent tile. `url` is the WebUI root (`http://qbittorrent.home:8080`), a trailing slash is ignored.
pub struct Qbittorrent {
    pub name: String,
    pub url: String,
    /// WebUI user name; empty falls back to `admin`.
    pub username: String,
    pub password: String,
    /// Accept a self-signed certificate.
    pub insecure: bool,
    /// Allow `perform` to toggle alternative speed limits.
    pub allow_actions: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Transfer {
    dl_info_speed: f64,
    dl_info_data: f64,
    connection_status: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Torrent {
    name: String,
    /// 0.0 .. 1.0
    progress: f64,
    dlspeed: f64,
    upspeed: f64,
}

/// `application/x-www-form-urlencoded` for one value: unreserved characters pass, the rest is `%XX`.
fn form_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The `SID=<value>` pair from the `Set-Cookie` headers of the login answer.
fn sid_cookie(headers: &[(String, String)]) -> Option<String> {
    headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
        .flat_map(|(_, value)| value.split(';'))
        .filter_map(|pair| pair.split_once('='))
        .find(|(name, value)| name.trim() == "SID" && !value.trim().is_empty())
        .map(|(name, value)| format!("{}={}", name.trim(), value.trim()))
}

/// Size or speed in decimal units: `512 B`, `1.2 MB`.
fn human_bytes(value: f64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut value = if value.is_finite() { value.max(0.0) } else { 0.0 };
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn get_json<T: DeserializeOwned>(http: &dyn Http, url: &str, cookie: &str, insecure: bool, what: &str) -> Result<T, WidgetState> {
    let req = Request {
        method: "GET",
        url: url.to_string(),
        headers: vec![("Accept".to_string(), "application/json".to_string())],
        insecure,
        cookie: Some(cookie.to_string()),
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
        return Err(WidgetState::down(format!("{what}: HTTP {}", reply.status)));
    }
    serde_json::from_str(&reply.body).map_err(|e| WidgetState::down(format!("{what}: bad JSON: {e}")))
}

impl Qbittorrent {
    fn login(&self, http: &dyn Http, base: &str) -> Result<String, WidgetState> {
        let user = if self.username.trim().is_empty() { "admin" } else { self.username.trim() };
        let body = format!("username={}&password={}", form_encode(user), form_encode(&self.password));
        let req = Request {
            method: "POST",
            url: format!("{base}/api/v2/auth/login"),
            headers: vec![
                ("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string()),
                ("Referer".to_string(), format!("{base}/")),
            ],
            body: Some(body),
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
            return Err(WidgetState::down(format!("login: HTTP {}", reply.status)));
        }
        if reply.body.trim().eq_ignore_ascii_case("fails.") {
            return Err(WidgetState::down("authentication failed"));
        }
        sid_cookie(&reply.headers).ok_or_else(|| WidgetState::down("login: no SID cookie"))
    }
}

impl Widget for Qbittorrent {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let base = self.url.trim().trim_end_matches('/');
        let cookie = match self.login(http, base) {
            Ok(c) => c,
            Err(state) => return state,
        };
        let transfer: Transfer = match get_json(http, &format!("{base}/api/v2/transfer/info"), &cookie, self.insecure, "transfer") {
            Ok(t) => t,
            Err(state) => return state,
        };
        let torrents: Vec<Torrent> =
            match get_json(http, &format!("{base}/api/v2/torrents/info?filter=active"), &cookie, self.insecure, "torrents") {
                Ok(t) => t,
                Err(state) => return state,
            };

        let mut lines = Vec::with_capacity(torrents.len() + 1);
        let mut health = Health::Ok;
        let connection = transfer.connection_status.trim();
        if !connection.is_empty() && !connection.eq_ignore_ascii_case("connected") {
            health = Health::Warn;
            lines.push(Line { text: format!("Connection: {connection}"), health: Health::Warn });
        }
        for t in &torrents {
            let pct = (t.progress * 100.0).clamp(0.0, 100.0);
            let speed = if t.dlspeed > 0.0 {
                format!("{}/s", human_bytes(t.dlspeed))
            } else if t.upspeed > 0.0 {
                format!("up {}/s", human_bytes(t.upspeed))
            } else {
                "idle".to_string()
            };
            let name = if t.name.trim().is_empty() { "?" } else { t.name.trim() };
            lines.push(Line { text: format!("{name} · {pct:.0} % · {speed}"), health: Health::Ok });
        }

        WidgetState {
            health,
            main: format!("{}/s", human_bytes(transfer.dl_info_speed)),
            detail: format!("{} · {} active", human_bytes(transfer.dl_info_data), torrents.len()),
            lines,
        }
    }

    fn actions(&self) -> Vec<ActionInfo> {
        if !self.allow_actions {
            return vec![];
        }
        vec![ActionInfo { id: "toggle_alt_speed", key: 'A', label: "toggle alt speeds", confirm: true }]
    }

    fn perform(&mut self, id: &str, http: &dyn Http) -> Result<String, String> {
        if !self.allow_actions {
            return Err(ACTIONS_DISABLED.to_string());
        }
        if id != "toggle_alt_speed" {
            return Err(format!("unknown action: {id}"));
        }
        let base = self.url.trim().trim_end_matches('/');
        let cookie = self.login(http, base).map_err(|state| state.detail)?;
        let reply = http.send(&Request {
            method: "POST",
            url: format!("{base}/api/v2/transfer/toggleSpeedLimitsMode"),
            headers: vec![("Referer".to_string(), format!("{base}/"))],
            cookie: Some(cookie),
            insecure: self.insecure,
            ..Default::default()
        })?;
        if matches!(reply.status, 401 | 403) {
            return Err("authentication failed".to_string());
        }
        if !(200..300).contains(&reply.status) {
            return Err(format!("toggle alt speed: HTTP {}", reply.status));
        }
        Ok("alt speed limits toggled".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Response};
    use std::sync::Mutex;

    const URL: &str = "http://qbit.test:8080";
    const SET_COOKIE: &str = "SID=sample-sid; HttpOnly; path=/";
    const TRANSFER: &str = r#"{"dl_info_speed":1260000,"dl_info_data":12300000000,"up_info_speed":300000,"up_info_data":4500000000,"connection_status":"connected"}"#;
    const TORRENTS: &str = r#"[
        {"name":"Movie.2024.2160p","progress":0.452,"dlspeed":900000,"upspeed":10000,"state":"downloading"},
        {"name":"Linux.iso","progress":1.0,"dlspeed":0,"upspeed":350000,"state":"uploading"}
    ]"#;

    fn widget() -> Qbittorrent {
        Qbittorrent {
            name: "qBittorrent".into(),
            url: URL.into(),
            username: "admin".into(),
            password: "test-pass".into(),
            insecure: false,
            allow_actions: false,
        }
    }

    fn actions_enabled() -> Qbittorrent {
        Qbittorrent { allow_actions: true, ..widget() }
    }

    /// `Fake` that adds the login `Set-Cookie` and records every request.
    struct Spy {
        fake: Fake,
        log: Mutex<Vec<Request>>,
        cookie: Option<&'static str>,
    }

    impl Spy {
        fn new(answers: Vec<(&'static str, u16, &'static str)>) -> Self {
            Self { fake: Fake(answers), log: Mutex::new(Vec::new()), cookie: Some(SET_COOKIE) }
        }

        fn requests(&self) -> Vec<Request> {
            self.log.lock().expect("spy log").clone()
        }
    }

    impl Http for Spy {
        fn send(&self, req: &Request) -> Result<Response, String> {
            self.log.lock().expect("spy log").push(req.clone());
            let mut reply = self.fake.send(req)?;
            if req.url.ends_with("/api/v2/auth/login") {
                if let Some(c) = self.cookie {
                    reply.headers.push(("Set-Cookie".to_string(), c.to_string()));
                }
            }
            Ok(reply)
        }
    }

    #[test]
    fn login_transfer_and_active_torrents() {
        let mut w = widget();
        let spy = Spy::new(vec![
            ("/api/v2/auth/login", 200, "Ok."),
            ("/api/v2/transfer/info", 200, TRANSFER),
            ("/api/v2/torrents/info?filter=active", 200, TORRENTS),
        ]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "1.3 MB/s");
        assert_eq!(st.detail, "12.3 GB · 2 active");
        assert_eq!(st.lines.len(), 2);
        assert_eq!(st.lines[0].text, "Movie.2024.2160p · 45 % · 900.0 kB/s");
        assert_eq!(st.lines[1].text, "Linux.iso · 100 % · up 350.0 kB/s");
        assert!(st.lines.iter().all(|l| l.health == Health::Ok));
        assert_eq!(w.name(), "qBittorrent");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].url, "http://qbit.test:8080/api/v2/auth/login");
        assert_eq!(reqs[0].body.as_deref(), Some("username=admin&password=test-pass"));
        assert!(reqs[0].headers.iter().any(|(k, v)| k == "Content-Type" && v == "application/x-www-form-urlencoded"));
        assert_eq!(reqs[0].cookie, None);

        assert_eq!(reqs[1].method, "GET");
        assert_eq!(reqs[1].url, "http://qbit.test:8080/api/v2/transfer/info");
        assert_eq!(reqs[1].cookie.as_deref(), Some("SID=sample-sid"));
        assert_eq!(reqs[2].url, "http://qbit.test:8080/api/v2/torrents/info?filter=active");
        assert_eq!(reqs[2].cookie.as_deref(), Some("SID=sample-sid"));
        assert!(!reqs[0].insecure);
    }

    #[test]
    fn wrong_credentials_and_missing_cookie_are_down() {
        for status_body in [(200, "Fails."), (403, ""), (401, "")] {
            let spy = Spy::new(vec![("/api/v2/auth/login", status_body.0, status_body.1)]);
            let st = widget().fetch(&spy);
            assert_eq!(st.health, Health::Down, "{status_body:?}");
            assert_eq!(st.detail, "authentication failed");
            assert!(st.lines.is_empty());
        }

        let spy = Spy { fake: Fake(vec![("/api/v2/auth/login", 200, "Ok.")]), log: Mutex::new(Vec::new()), cookie: None };
        let st = widget().fetch(&spy);
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "login: no SID cookie");

        let st = widget().fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "unreachable");
        let st = widget().fetch(&Spy::new(vec![("/api/v2/auth/login", 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "login: HTTP 500");
    }

    #[test]
    fn transfer_or_torrents_failure_is_down() {
        let spy = Spy::new(vec![("/api/v2/auth/login", 200, "Ok."), ("/api/v2/transfer/info", 500, "")]);
        let st = widget().fetch(&spy);
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "transfer: HTTP 500");

        let spy = Spy::new(vec![
            ("/api/v2/auth/login", 200, "Ok."),
            ("/api/v2/transfer/info", 200, TRANSFER),
            ("/api/v2/torrents/info?filter=active", 200, "not json"),
        ]);
        let st = widget().fetch(&spy);
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("torrents: bad JSON:"), "{}", st.detail);
    }

    /// Answers like the real WebUI: login sets the cookie, transfer echoes the given JSON, no active torrent.
    struct Stub {
        transfer: &'static str,
    }

    impl Http for Stub {
        fn send(&self, req: &Request) -> Result<Response, String> {
            if req.url.ends_with("/api/v2/auth/login") {
                return Ok(Response { status: 200, body: "Ok.".into(), headers: vec![("Set-Cookie".into(), SET_COOKIE.into())] });
            }
            if req.url.ends_with("/api/v2/transfer/info") {
                return Ok(Response { status: 200, body: self.transfer.to_string(), ..Default::default() });
            }
            if req.url.ends_with("/api/v2/torrents/info?filter=active") {
                return Ok(Response { status: 200, body: "[]".into(), ..Default::default() });
            }
            Ok(Response { status: 404, body: String::new(), ..Default::default() })
        }
    }

    #[test]
    fn firewalled_connection_warns_and_empty_active_list_is_ok() {
        const FIREWALLED: &str = r#"{"dl_info_speed":1260000,"dl_info_data":12300000000,"connection_status":"firewalled"}"#;
        let st = widget().fetch(&Stub { transfer: FIREWALLED });
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "1.3 MB/s");
        assert_eq!(st.detail, "12.3 GB · 0 active");
        assert_eq!(st.lines.len(), 1);
        assert_eq!(st.lines[0].text, "Connection: firewalled");
        assert_eq!(st.lines[0].health, Health::Warn);

        let st = widget().fetch(&Stub { transfer: TRANSFER });
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "1.3 MB/s");
        assert_eq!(st.detail, "12.3 GB · 0 active");
        assert!(st.lines.is_empty());
    }

    #[test]
    fn helpers_encode_form_cookie_and_units() {
        assert_eq!(form_encode("p@ss word&x=1"), "p%40ss+word%26x%3D1");
        assert_eq!(form_encode("simple-Pass_1.0~"), "simple-Pass_1.0~");
        assert_eq!(sid_cookie(&[("Set-Cookie".into(), "SID=abc; path=/".into())]).as_deref(), Some("SID=abc"));
        assert_eq!(sid_cookie(&[("set-cookie".into(), "other=1; SID=xyz".into())]).as_deref(), Some("SID=xyz"));
        assert_eq!(sid_cookie(&[("Content-Type".into(), "text/plain".into())]), None);
        assert_eq!(human_bytes(0.0), "0 B");
        assert_eq!(human_bytes(512.0), "512 B");
        assert_eq!(human_bytes(1_260_000.0), "1.3 MB");
        assert_eq!(human_bytes(12_300_000_000.0), "12.3 GB");
        assert_eq!(human_bytes(f64::NAN), "0 B");
    }

    #[test]
    fn actions_are_disabled_by_default() {
        let mut w = widget();
        assert!(w.actions().is_empty());
        let spy = Spy::new(vec![]);
        let err = w.perform("toggle_alt_speed", &spy).expect_err("actions disabled");
        assert_eq!(err, ACTIONS_DISABLED);
        assert!(spy.requests().is_empty());
    }

    #[test]
    fn actions_list_when_enabled() {
        assert_eq!(
            actions_enabled().actions(),
            vec![ActionInfo { id: "toggle_alt_speed", key: 'A', label: "toggle alt speeds", confirm: true }]
        );
    }

    #[test]
    fn toggle_alt_speed_logs_in_then_posts_with_cookie() {
        let mut w = actions_enabled();
        w.url = "http://qbit.test:8080/".into();
        w.insecure = true;
        let spy = Spy::new(vec![("/api/v2/auth/login", 200, "Ok."), ("/api/v2/transfer/toggleSpeedLimitsMode", 200, "")]);
        assert_eq!(w.perform("toggle_alt_speed", &spy).expect("toggle"), "alt speed limits toggled");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!((reqs[0].method, reqs[0].url.as_str()), ("POST", "http://qbit.test:8080/api/v2/auth/login"));
        assert_eq!(reqs[0].body.as_deref(), Some("username=admin&password=test-pass"));
        assert_eq!((reqs[1].method, reqs[1].url.as_str()), ("POST", "http://qbit.test:8080/api/v2/transfer/toggleSpeedLimitsMode"));
        assert_eq!(reqs[1].cookie.as_deref(), Some("SID=sample-sid"));
        assert!(reqs[1].body.is_none());
        assert_eq!(reqs[1].headers.iter().find(|(k, _)| k == "Referer").map(|(_, v)| v.as_str()), Some("http://qbit.test:8080/"));
        assert!(reqs.iter().all(|r| r.insecure));
    }

    #[test]
    fn toggle_action_errors_are_reported() {
        let mut w = actions_enabled();
        let spy = Spy::new(vec![("/api/v2/auth/login", 401, "")]);
        assert_eq!(w.perform("toggle_alt_speed", &spy).expect_err("auth failed"), "authentication failed");
        assert_eq!(spy.requests().len(), 1, "no toggle request without a session");

        let spy = Spy::new(vec![("/api/v2/auth/login", 200, "Ok."), ("/api/v2/transfer/toggleSpeedLimitsMode", 500, "")]);
        assert_eq!(w.perform("toggle_alt_speed", &spy).expect_err("http"), "toggle alt speed: HTTP 500");

        let spy = Spy::new(vec![("/api/v2/auth/login", 200, "Ok."), ("/api/v2/transfer/toggleSpeedLimitsMode", 403, "")]);
        assert_eq!(w.perform("toggle_alt_speed", &spy).expect_err("forbidden"), "authentication failed");

        let spy = Spy::new(vec![]);
        assert_eq!(w.perform("nope", &spy).expect_err("unknown"), "unknown action: nope");
        assert!(spy.requests().is_empty());
    }
}
