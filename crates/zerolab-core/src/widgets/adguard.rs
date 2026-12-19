//! `adguard` widget: AdGuard Home `/control/stats` and `/control/status` with Basic auth.
//!
//! Both calls send the same `Authorization: Basic` header (user name and password, base64 written by hand
//! below). `/control/stats` gives the query counts and the average processing time (seconds), `/control/status`
//! gives the version, whether protection is on and whether the DNS server is running.
use crate::http::{Http, Request};
use crate::widget::{ActionInfo, Health, Line, Widget, WidgetState, ACTIONS_DISABLED};
use serde::de::DeserializeOwned;
use serde::Deserialize;

/// AdGuard Home tile. `url` is the server root (`http://adguard.home`); a trailing slash is ignored.
pub struct AdGuard {
    pub name: String,
    pub url: String,
    /// Web login user name; empty falls back to AdGuard's default `admin`.
    pub username: String,
    pub password: String,
    /// Accept a self-signed certificate.
    pub insecure: bool,
    /// Allow `perform` to pause or re-enable protection.
    pub allow_actions: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AgStats {
    num_dns_queries: u64,
    num_blocked_filtering: u64,
    /// Average processing time in seconds.
    avg_processing_time: f64,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct AgStatus {
    #[serde(default = "yes")]
    protection_enabled: bool,
    #[serde(default = "yes")]
    running: bool,
    #[serde(default)]
    version: String,
}

/// Standard base64 (RFC 4648) with padding. One header does not justify a crate.
fn base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = (u32::from(chunk[0]) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// Percentage for the tile: no decimal when whole ("50 % blocked"), one decimal otherwise ("13.9 % blocked").
fn fmt_pct(pct: f64) -> String {
    if (pct - pct.round()).abs() < 0.05 {
        format!("{pct:.0}")
    } else {
        format!("{pct:.1}")
    }
}

/// Short count for the tile: 9734 -> "9.7k", 23711 -> "24k", 1243871 -> "1.2M".
fn compact(n: u64) -> String {
    if n < 1_000 {
        format!("{n}")
    } else if n < 10_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else if n < 1_000_000 {
        format!("{}k", (n + 500) / 1_000)
    } else {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    }
}

/// One authenticated GET; errors are already worded for the tile ("authentication failed", "stats: HTTP 500",
/// "stats: bad JSON: ...", or the transport error).
fn get_json<T: DeserializeOwned>(http: &dyn Http, req: &Request, what: &str) -> Result<T, String> {
    let reply = http.send(req)?;
    if matches!(reply.status, 401 | 403) {
        return Err("authentication failed".to_string());
    }
    if !(200..300).contains(&reply.status) {
        return Err(format!("{what}: HTTP {}", reply.status));
    }
    serde_json::from_str::<T>(&reply.body).map_err(|e| format!("{what}: bad JSON: {e}"))
}

impl Widget for AdGuard {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let base = self.url.trim().trim_end_matches('/');
        let user = if self.username.trim().is_empty() { "admin" } else { self.username.trim() };
        let auth = base64(format!("{user}:{}", self.password).as_bytes());
        let headers = vec![("Authorization".to_string(), format!("Basic {auth}"))];
        let get = |path: &str| Request {
            method: "GET",
            url: format!("{base}{path}"),
            headers: headers.clone(),
            insecure: self.insecure,
            ..Default::default()
        };

        let stats: AgStats = match get_json(http, &get("/control/stats"), "stats") {
            Ok(s) => s,
            Err(why) => return WidgetState::down(why),
        };
        let status: AgStatus = match get_json(http, &get("/control/status"), "status") {
            Ok(s) => s,
            Err(why) => return WidgetState::down(why),
        };

        let pct = if stats.num_dns_queries > 0 { stats.num_blocked_filtering as f64 * 100.0 / stats.num_dns_queries as f64 } else { 0.0 };
        let ms = stats.avg_processing_time * 1000.0;
        let version = if status.version.trim().is_empty() { "unknown".to_string() } else { status.version.trim().to_string() };
        let health = if !status.running {
            Health::Down
        } else if !status.protection_enabled {
            Health::Warn
        } else {
            Health::Ok
        };
        let lines = vec![
            Line { text: format!("Queries: {} ({} blocked)", stats.num_dns_queries, stats.num_blocked_filtering), health: Health::Ok },
            Line { text: format!("Avg response: {ms:.1} ms"), health: Health::Ok },
            Line { text: format!("Version: {version}"), health: Health::Ok },
            Line {
                text: format!("Protection: {}", if status.protection_enabled { "enabled" } else { "disabled" }),
                health: if status.protection_enabled { Health::Ok } else { Health::Warn },
            },
            Line {
                text: format!("DNS: {}", if status.running { "running" } else { "not running" }),
                health: if status.running { Health::Ok } else { Health::Down },
            },
        ];
        WidgetState {
            health,
            main: format!("{} % blocked", fmt_pct(pct)),
            detail: format!("{} queries · {ms:.1} ms · {version}", compact(stats.num_dns_queries)),
            lines,
        }
    }

    fn actions(&self) -> Vec<ActionInfo> {
        if !self.allow_actions {
            return vec![];
        }
        vec![
            ActionInfo { id: "pause5", key: 'P', label: "pause 5 min", confirm: true },
            ActionInfo { id: "pause60", key: 'O', label: "pause 1 h", confirm: true },
            ActionInfo { id: "enable", key: 'E', label: "enable protection", confirm: false },
        ]
    }

    fn perform(&mut self, id: &str, http: &dyn Http) -> Result<String, String> {
        if !self.allow_actions {
            return Err(ACTIONS_DISABLED.to_string());
        }
        let (enabled, duration, message) = match id {
            "pause5" => (false, 300_000_u64, "protection paused 5 min"),
            "pause60" => (false, 3_600_000_u64, "protection paused 1 h"),
            "enable" => (true, 0, "protection enabled"),
            other => return Err(format!("unknown action: {other}")),
        };
        let base = self.url.trim().trim_end_matches('/');
        let user = if self.username.trim().is_empty() { "admin" } else { self.username.trim() };
        let auth = base64(format!("{user}:{}", self.password).as_bytes());
        let body = serde_json::json!({ "enabled": enabled, "duration": duration }).to_string();
        let reply = http.send(&Request {
            method: "POST",
            url: format!("{base}/control/protection"),
            headers: vec![
                ("Authorization".to_string(), format!("Basic {auth}")),
                ("Content-Type".to_string(), "application/json".to_string()),
            ],
            body: Some(body),
            insecure: self.insecure,
            ..Default::default()
        })?;
        if matches!(reply.status, 401 | 403) {
            return Err("authentication failed".to_string());
        }
        if !(200..300).contains(&reply.status) {
            return Err(format!("protection: HTTP {}", reply.status));
        }
        Ok(message.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Response};
    use std::sync::Mutex;

    const STATS: &str = r#"{"num_dns_queries":23711,"num_blocked_filtering":3301,"num_replaced_safebrowsing":2,"num_replaced_parental":0,"avg_processing_time":0.0081}"#;
    const STATUS: &str = r#"{"protection_enabled":true,"running":true,"version":"v0.107.69"}"#;
    const URL: &str = "http://adguard.test";
    /// Base64 of `admin:test-pw`.
    const AUTH: &str = "Basic YWRtaW46dGVzdC1wdw==";

    fn widget() -> AdGuard {
        AdGuard {
            name: "AdGuard".into(),
            url: URL.into(),
            username: "admin".into(),
            password: "test-pw".into(),
            insecure: false,
            allow_actions: false,
        }
    }

    fn actions_enabled() -> AdGuard {
        AdGuard { allow_actions: true, ..widget() }
    }

    fn fake(stats: &'static str, status: &'static str) -> Fake {
        Fake(vec![("/control/stats", 200, stats), ("/control/status", 200, status)])
    }

    fn line<'a>(state: &'a WidgetState, prefix: &str) -> &'a Line {
        state.lines.iter().find(|l| l.text.starts_with(prefix)).unwrap_or_else(|| {
            panic!("no line starting with {prefix:?}: {:?}", state.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>())
        })
    }

    fn header<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
        req.headers.iter().find(|(k, _)| k.as_str() == name).map(|(_, v)| v.as_str())
    }

    /// Wraps `Fake` and records every request.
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
    fn base64_rfc4648_vectors() {
        for (raw, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
            ("admin:test-pw", "YWRtaW46dGVzdC1wdw=="),
        ] {
            assert_eq!(base64(raw.as_bytes()), encoded, "encoding {raw:?}");
        }
        assert_eq!(base64(&[0xff, 0x00, 0xab]), "/wCr");
    }

    #[test]
    fn ok_tile_and_lines() {
        let mut w = widget();
        let st = w.fetch(&fake(STATS, STATUS));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "13.9 % blocked");
        assert_eq!(st.detail, "24k queries · 8.1 ms · v0.107.69");
        assert_eq!(line(&st, "Queries:").text, "Queries: 23711 (3301 blocked)");
        assert_eq!(line(&st, "Avg response:").text, "Avg response: 8.1 ms");
        assert_eq!(line(&st, "Version:").text, "Version: v0.107.69");
        assert_eq!(line(&st, "Protection:").text, "Protection: enabled");
        assert_eq!(line(&st, "DNS:").text, "DNS: running");
        assert_eq!(st.lines.len(), 5);
        assert!(st.lines.iter().all(|l| l.health == Health::Ok));
        assert_eq!(w.name(), "AdGuard");
    }

    #[test]
    fn protection_disabled_is_warn() {
        let mut w = widget();
        let st = w.fetch(&fake(STATS, r#"{"protection_enabled":false,"running":true,"version":"v0.107.69"}"#));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "13.9 % blocked");
        assert_eq!(st.detail, "24k queries · 8.1 ms · v0.107.69");
        assert_eq!(line(&st, "Protection:").text, "Protection: disabled");
        assert_eq!(line(&st, "Protection:").health, Health::Warn);
        assert_eq!(line(&st, "DNS:").health, Health::Ok);
        assert_eq!(line(&st, "Queries:").health, Health::Ok);
    }

    #[test]
    fn dns_not_running_is_down_but_stats_stay_visible() {
        let mut w = widget();
        let st = w.fetch(&fake(STATS, r#"{"protection_enabled":true,"running":false,"version":"v0.107.69"}"#));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "13.9 % blocked");
        assert_eq!(line(&st, "DNS:").text, "DNS: not running");
        assert_eq!(line(&st, "DNS:").health, Health::Down);
        assert_eq!(line(&st, "Protection:").health, Health::Ok);

        // Not running and protection off: Down wins over Warn.
        let st = w.fetch(&fake(STATS, r#"{"protection_enabled":false,"running":false,"version":"v0.107.69"}"#));
        assert_eq!(st.health, Health::Down);
        assert_eq!(line(&st, "Protection:").health, Health::Warn);
    }

    #[test]
    fn unreachable_http_and_json_errors_are_down() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert_eq!(st.detail, "unreachable");
        assert!(st.lines.is_empty());

        let st = w.fetch(&Fake(vec![("/control/stats", 401, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        let st = w.fetch(&Fake(vec![("/control/stats", 200, STATS), ("/control/status", 403, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        let st = w.fetch(&Fake(vec![("/control/stats", 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "stats: HTTP 500");

        let st = w.fetch(&Fake(vec![("/control/stats", 200, STATS), ("/control/status", 502, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "status: HTTP 502");

        let st = w.fetch(&Fake(vec![("/control/stats", 200, "oops")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("stats: bad JSON:"), "{}", st.detail);

        let st = w.fetch(&Fake(vec![("/control/stats", 200, STATS), ("/control/status", 200, "oops")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("status: bad JSON:"), "{}", st.detail);
    }

    #[test]
    fn zero_queries_and_missing_fields_do_not_divide_by_zero() {
        let mut w = widget();
        let st = w.fetch(&fake(r#"{"num_dns_queries":0,"num_blocked_filtering":0,"avg_processing_time":0}"#, r#"{"version":""}"#));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "0 % blocked");
        assert_eq!(st.detail, "0 queries · 0.0 ms · unknown");
        assert_eq!(line(&st, "Queries:").text, "Queries: 0 (0 blocked)");
        assert_eq!(line(&st, "Version:").text, "Version: unknown");
        assert_eq!(line(&st, "Protection:").text, "Protection: enabled");
        assert_eq!(line(&st, "DNS:").text, "DNS: running");

        let st = w.fetch(&fake(r#"{"num_dns_queries":200,"num_blocked_filtering":100,"avg_processing_time":0.0125}"#, STATUS));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "50 % blocked");
        assert_eq!(st.detail, "200 queries · 12.5 ms · v0.107.69");
        assert_eq!(line(&st, "Queries:").text, "Queries: 200 (100 blocked)");
        assert_eq!(line(&st, "Avg response:").text, "Avg response: 12.5 ms");
    }

    #[test]
    fn both_requests_carry_basic_auth_and_trim_url() {
        let spy = Spy::new(vec![("/control/stats", 200, STATS), ("/control/status", 200, STATUS)]);
        let mut w = widget();
        w.url = "http://adguard.test/".into();
        w.insecure = true;
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Ok);

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!((reqs[0].method, reqs[0].url.as_str()), ("GET", "http://adguard.test/control/stats"));
        assert_eq!((reqs[1].method, reqs[1].url.as_str()), ("GET", "http://adguard.test/control/status"));
        for req in &reqs {
            assert_eq!(header(req, "Authorization"), Some(AUTH));
            assert!(req.body.is_none());
            assert!(req.insecure);
        }
    }

    #[test]
    fn empty_username_falls_back_to_admin() {
        let spy = Spy::new(vec![("/control/stats", 200, STATS), ("/control/status", 200, STATUS)]);
        let mut w = widget();
        w.username = "  ".into();
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Ok);
        for req in spy.requests() {
            assert_eq!(header(&req, "Authorization"), Some(AUTH));
            assert!(!req.insecure);
        }
    }

    #[test]
    fn compact_counts_and_percent_formatting() {
        assert_eq!(compact(0), "0");
        assert_eq!(compact(999), "999");
        assert_eq!(compact(1_000), "1.0k");
        assert_eq!(compact(9_734), "9.7k");
        assert_eq!(compact(23_711), "24k");
        assert_eq!(compact(48_213), "48k");
        assert_eq!(compact(1_243_871), "1.2M");
        assert_eq!(fmt_pct(50.0), "50");
        assert_eq!(fmt_pct(0.0), "0");
        assert_eq!(fmt_pct(13.92), "13.9");
        assert_eq!(fmt_pct(9.96), "10");
    }

    #[test]
    fn actions_are_disabled_by_default() {
        let mut w = widget();
        assert!(w.actions().is_empty());
        let spy = Spy::new(vec![]);
        let err = w.perform("pause5", &spy).expect_err("actions disabled");
        assert_eq!(err, ACTIONS_DISABLED);
        assert!(spy.requests().is_empty());
    }

    #[test]
    fn actions_list_when_enabled() {
        assert_eq!(
            actions_enabled().actions(),
            vec![
                ActionInfo { id: "pause5", key: 'P', label: "pause 5 min", confirm: true },
                ActionInfo { id: "pause60", key: 'O', label: "pause 1 h", confirm: true },
                ActionInfo { id: "enable", key: 'E', label: "enable protection", confirm: false },
            ]
        );
    }

    #[test]
    fn pause5_posts_protection_body_with_auth() {
        let mut w = actions_enabled();
        w.url = "http://adguard.test/".into();
        w.insecure = true;
        let spy = Spy::new(vec![("/control/protection", 200, "")]);
        assert_eq!(w.perform("pause5", &spy).expect("pause5"), "protection paused 5 min");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!((reqs[0].method, reqs[0].url.as_str()), ("POST", "http://adguard.test/control/protection"));
        assert_eq!(header(&reqs[0], "Authorization"), Some(AUTH));
        assert_eq!(header(&reqs[0], "Content-Type"), Some("application/json"));
        assert!(reqs[0].insecure);
        let body: serde_json::Value = serde_json::from_str(reqs[0].body.as_deref().expect("body")).expect("body is JSON");
        assert_eq!(body["enabled"], false);
        assert_eq!(body["duration"], 300000);
    }

    #[test]
    fn pause60_and_enable_posts() {
        let mut w = actions_enabled();
        let spy = Spy::new(vec![("/control/protection", 200, "")]);
        assert_eq!(w.perform("pause60", &spy).expect("pause60"), "protection paused 1 h");
        let body: serde_json::Value = serde_json::from_str(spy.requests()[0].body.as_deref().expect("body")).expect("body is JSON");
        assert_eq!(body["enabled"], false);
        assert_eq!(body["duration"], 3600000);

        let spy = Spy::new(vec![("/control/protection", 200, "")]);
        assert_eq!(w.perform("enable", &spy).expect("enable"), "protection enabled");
        let body: serde_json::Value = serde_json::from_str(spy.requests()[0].body.as_deref().expect("body")).expect("body is JSON");
        assert_eq!(body["enabled"], true);
        assert_eq!(body["duration"], 0);
    }

    #[test]
    fn action_errors_are_reported() {
        let mut w = actions_enabled();
        assert_eq!(w.perform("pause5", &Fake(vec![])).expect_err("unreachable"), "unreachable");

        let spy = Spy::new(vec![("/control/protection", 401, "")]);
        assert_eq!(w.perform("pause5", &spy).expect_err("auth failed"), "authentication failed");

        let spy = Spy::new(vec![("/control/protection", 500, "")]);
        assert_eq!(w.perform("pause5", &spy).expect_err("http"), "protection: HTTP 500");

        let spy = Spy::new(vec![]);
        assert_eq!(w.perform("nope", &spy).expect_err("unknown"), "unknown action: nope");
        assert!(spy.requests().is_empty());
    }
}
