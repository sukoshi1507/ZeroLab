//! `pihole` widget: Pi-hole v6 session API or v5 `api.php?summaryRaw`, blocked percentage and health.
//!
//! v6: `POST /api/auth` with the password gives a `sid`; `GET /api/stats/summary` and `GET /api/dns/blocking`
//! are read with the `sid` header, and `DELETE /api/auth` always releases the session (Pi-hole has a limited
//! number of seats). v5: one `GET /admin/api.php?summaryRaw&auth=<token>`, the token held in `password`.
use crate::http::{Http, Request};
use crate::widget::{ActionInfo, Health, Line, Widget, WidgetState, ACTIONS_DISABLED};
use serde::Deserialize;

/// Pi-hole tile. `url` is the server root (`http://pi.hole`, without `/admin`); a trailing slash is ignored.
pub struct PiHole {
    pub name: String,
    pub url: String,
    /// v6: the web password or an app password. v5: the API token (sent as `?auth=`).
    pub password: String,
    /// `5` selects the legacy `api.php` API; any other value (0, 6, ...) uses the v6 session API.
    pub api_version: u8,
    /// Accept a self-signed certificate.
    pub insecure: bool,
    /// Allow `perform` to pause or re-enable blocking.
    pub allow_actions: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct V6Auth {
    session: V6Session,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct V6Session {
    valid: bool,
    totp: bool,
    sid: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct V6Summary {
    queries: V6Queries,
    clients: V6Clients,
    gravity: V6Gravity,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct V6Queries {
    total: u64,
    blocked: u64,
    percent_blocked: Option<f64>,
    unique_domains: u64,
    forwarded: u64,
    cached: u64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct V6Clients {
    active: u64,
    total: u64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct V6Gravity {
    domains_being_blocked: u64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct V6Blocking {
    blocking: Option<String>,
    timer: Option<f64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct V5Summary {
    domains_being_blocked: u64,
    dns_queries_today: u64,
    ads_blocked_today: u64,
    ads_percentage_today: Option<f64>,
    unique_domains: u64,
    queries_forwarded: u64,
    queries_cached: u64,
    unique_clients: u64,
    clients_ever_seen: u64,
    status: String,
    error: Option<V5Error>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct V5Error {
    message: String,
}

/// Only the error field of a v5 action answer; any other JSON is accepted.
#[derive(Deserialize, Default)]
#[serde(default)]
struct V5ActionReply {
    error: Option<V5Error>,
}

/// What both API versions boil down to.
struct Stats {
    queries: u64,
    blocked: u64,
    percent: f64,
    unique_domains: u64,
    forwarded: u64,
    cached: u64,
    /// Domains on the gravity blocklist.
    blocklist: u64,
    clients_active: u64,
    clients_total: u64,
    /// v6 `/api/dns/blocking` answer, or v5 `status`; `None` when unknown.
    blocking: Option<String>,
    /// Remaining seconds of a temporary pause.
    timer: Option<f64>,
    /// Why the v6 session could not be released, if so.
    release_failed: Option<String>,
}

fn percent_of(blocked: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        blocked as f64 * 100.0 / total as f64
    }
}

/// Percentage for the tile: no decimal when whole ("42 % blocked"), one decimal otherwise ("20.2 % blocked").
fn fmt_pct(pct: f64) -> String {
    if (pct - pct.round()).abs() < 0.05 {
        format!("{pct:.0}")
    } else {
        format!("{pct:.1}")
    }
}

/// Short count for the tile: 9734 -> "9.7k", 48213 -> "48k", 1243871 -> "1.2M".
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

fn tile(s: &Stats) -> WidgetState {
    let blocking = s.blocking.as_deref().unwrap_or("unknown");
    let blocked_warn = matches!(blocking, "disabled" | "failed");
    let blocking_text = match (blocking, s.timer) {
        ("disabled", Some(secs)) => format!("Blocking: paused ({} s left)", secs.max(0.0).round() as u64),
        ("disabled", None) => "Blocking: paused".to_string(),
        (other, _) => format!("Blocking: {other}"),
    };
    let release_failed = s.release_failed.is_some();
    let health = if blocked_warn || release_failed { Health::Warn } else { Health::Ok };
    let mut lines = vec![
        Line { text: blocking_text, health: if blocked_warn { Health::Warn } else { Health::Ok } },
        Line { text: format!("Queries: {} ({} blocked, {} %)", s.queries, s.blocked, fmt_pct(s.percent)), health: Health::Ok },
        Line { text: format!("Unique domains: {}", s.unique_domains), health: Health::Ok },
        Line { text: format!("Forwarded: {} · cached: {}", s.forwarded, s.cached), health: Health::Ok },
        Line { text: format!("Blocklist: {} domains", s.blocklist), health: Health::Ok },
        Line { text: format!("Clients: {} active / {} total", s.clients_active, s.clients_total), health: Health::Ok },
    ];
    if let Some(why) = &s.release_failed {
        lines.push(Line { text: format!("Session: release failed ({why})"), health: Health::Warn });
    }
    WidgetState {
        health,
        main: format!("{} % blocked", fmt_pct(s.percent)),
        detail: format!("{} queries · {} domains · {} clients", compact(s.queries), compact(s.blocklist), compact(s.clients_active)),
        lines,
    }
}

impl PiHole {
    /// v6 only: exchange the password for a session id.
    fn sign_in(&self, http: &dyn Http, base: &str) -> Result<String, WidgetState> {
        let body = serde_json::json!({ "password": self.password }).to_string();
        let req = Request {
            method: "POST",
            url: format!("{base}/api/auth"),
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: Some(body),
            insecure: self.insecure,
            ..Default::default()
        };
        let reply = match http.send(&req) {
            Ok(r) => r,
            Err(e) => return Err(WidgetState::down(e)),
        };
        if matches!(reply.status, 401 | 403) {
            // A wrong password answers `valid: false`; a missing 2FA code answers `totp: true`.
            let totp = serde_json::from_str::<V6Auth>(&reply.body).map(|a| a.session.totp).unwrap_or(false);
            return Err(WidgetState::down(if totp { "2FA required (use an app password)" } else { "authentication failed" }));
        }
        if !(200..300).contains(&reply.status) {
            return Err(WidgetState::down(format!("auth: HTTP {}", reply.status)));
        }
        let auth: V6Auth = match serde_json::from_str(&reply.body) {
            Ok(a) => a,
            Err(e) => return Err(WidgetState::down(format!("auth: bad JSON: {e}"))),
        };
        if auth.session.valid && !auth.session.sid.is_empty() {
            Ok(auth.session.sid)
        } else if auth.session.totp {
            Err(WidgetState::down("2FA required (use an app password)"))
        } else {
            Err(WidgetState::down("authentication failed"))
        }
    }

    fn fetch_v6(&self, http: &dyn Http) -> WidgetState {
        let base = self.url.trim().trim_end_matches('/');
        let sid = match self.sign_in(http, base) {
            Ok(sid) => sid,
            Err(state) => return state,
        };
        let sid_header = vec![("sid".to_string(), sid)];
        let summary = http.send(&Request {
            method: "GET",
            url: format!("{base}/api/stats/summary"),
            headers: sid_header.clone(),
            insecure: self.insecure,
            ..Default::default()
        });
        // Only ask for the blocking state when the summary worked: a dead server answers once.
        let blocking = if matches!(&summary, Ok(r) if (200..300).contains(&r.status)) {
            Some(http.send(&Request {
                method: "GET",
                url: format!("{base}/api/dns/blocking"),
                headers: sid_header.clone(),
                insecure: self.insecure,
                ..Default::default()
            }))
        } else {
            None
        };
        // Obligatory: release the seat whatever happened to the stats above.
        let release = http.send(&Request {
            method: "DELETE",
            url: format!("{base}/api/auth"),
            headers: sid_header,
            insecure: self.insecure,
            ..Default::default()
        });
        let release_failed = match release {
            Ok(r) if (200..300).contains(&r.status) => None,
            Ok(r) => Some(format!("HTTP {}", r.status)),
            Err(e) => Some(e),
        };
        let summary = match summary {
            Ok(r) if (200..300).contains(&r.status) => r,
            Ok(r) => return WidgetState::down(format!("stats: HTTP {}", r.status)),
            Err(e) => return WidgetState::down(e),
        };
        let s: V6Summary = match serde_json::from_str(&summary.body) {
            Ok(s) => s,
            Err(e) => return WidgetState::down(format!("stats: bad JSON: {e}")),
        };
        // A failed blocking call leaves the state unknown; the stats are still worth showing.
        let blocking = blocking
            .and_then(|r| r.ok())
            .filter(|r| (200..300).contains(&r.status))
            .and_then(|r| serde_json::from_str::<V6Blocking>(&r.body).ok());
        let (blocking_state, timer) = match blocking {
            Some(b) => (b.blocking, b.timer),
            None => (None, None),
        };
        tile(&Stats {
            queries: s.queries.total,
            blocked: s.queries.blocked,
            percent: s.queries.percent_blocked.unwrap_or_else(|| percent_of(s.queries.blocked, s.queries.total)),
            unique_domains: s.queries.unique_domains,
            forwarded: s.queries.forwarded,
            cached: s.queries.cached,
            blocklist: s.gravity.domains_being_blocked,
            clients_active: s.clients.active,
            clients_total: s.clients.total,
            blocking: blocking_state,
            timer,
            release_failed,
        })
    }

    fn fetch_v5(&self, http: &dyn Http) -> WidgetState {
        let base = self.url.trim().trim_end_matches('/');
        let req = Request {
            method: "GET",
            url: format!("{base}/admin/api.php?summaryRaw&auth={}", self.password),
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
            return WidgetState::down(format!("v5 API: HTTP {}", reply.status));
        }
        let s: V5Summary = match serde_json::from_str(&reply.body) {
            Ok(s) => s,
            Err(e) => return WidgetState::down(format!("v5 API: bad JSON: {e}")),
        };
        if let Some(err) = s.error {
            let msg = err.message.trim();
            return WidgetState::down(format!("v5 API: {}", if msg.is_empty() { "error" } else { msg }));
        }
        if s.status.is_empty() {
            return WidgetState::down("v5 API: unexpected answer");
        }
        tile(&Stats {
            queries: s.dns_queries_today,
            blocked: s.ads_blocked_today,
            percent: s.ads_percentage_today.unwrap_or_else(|| percent_of(s.ads_blocked_today, s.dns_queries_today)),
            unique_domains: s.unique_domains,
            forwarded: s.queries_forwarded,
            cached: s.queries_cached,
            blocklist: s.domains_being_blocked,
            clients_active: s.unique_clients,
            clients_total: s.clients_ever_seen,
            blocking: Some(s.status),
            timer: None,
            release_failed: None,
        })
    }

    /// v6 action: sign in, `POST /api/dns/blocking`, then release the session whatever happened.
    fn perform_v6(&self, http: &dyn Http, id: &str) -> Result<String, String> {
        let (blocking, timer, message) = match id {
            "pause5" => (false, Some(300_u64), "blocking paused 5 min"),
            "pause60" => (false, Some(3600_u64), "blocking paused 1 h"),
            "enable" => (true, None, "blocking enabled"),
            other => return Err(format!("unknown action: {other}")),
        };
        let base = self.url.trim().trim_end_matches('/');
        let sid = self.sign_in(http, base).map_err(|state| state.detail)?;
        let sid_header = vec![("sid".to_string(), sid.clone())];
        let body = match timer {
            Some(seconds) => serde_json::json!({ "blocking": blocking, "timer": seconds }),
            None => serde_json::json!({ "blocking": blocking }),
        };
        let reply = http.send(&Request {
            method: "POST",
            url: format!("{base}/api/dns/blocking"),
            headers: vec![("Content-Type".to_string(), "application/json".to_string()), ("sid".to_string(), sid)],
            body: Some(body.to_string()),
            insecure: self.insecure,
            ..Default::default()
        });
        // Obligatory: release the seat even when the action itself failed.
        let release = http.send(&Request {
            method: "DELETE",
            url: format!("{base}/api/auth"),
            headers: sid_header,
            insecure: self.insecure,
            ..Default::default()
        });
        let release_failed = match release {
            Ok(r) if (200..300).contains(&r.status) => None,
            Ok(r) => Some(format!("HTTP {}", r.status)),
            Err(e) => Some(e),
        };
        let reply = reply?;
        if matches!(reply.status, 401 | 403) {
            return Err("authentication failed".to_string());
        }
        if !(200..300).contains(&reply.status) {
            return Err(format!("blocking: HTTP {}", reply.status));
        }
        match release_failed {
            Some(why) => Ok(format!("{message} (session release failed: {why})")),
            None => Ok(message.to_string()),
        }
    }

    /// v5 action: one `GET /admin/api.php` with `disable=<seconds>` or `enable`.
    fn perform_v5(&self, http: &dyn Http, id: &str) -> Result<String, String> {
        let (query, message) = match id {
            "pause5" => ("disable=300".to_string(), "blocking paused 5 min"),
            "pause60" => ("disable=3600".to_string(), "blocking paused 1 h"),
            "enable" => ("enable".to_string(), "blocking enabled"),
            other => return Err(format!("unknown action: {other}")),
        };
        let base = self.url.trim().trim_end_matches('/');
        let reply = http.send(&Request {
            method: "GET",
            url: format!("{base}/admin/api.php?{query}&auth={}", self.password),
            insecure: self.insecure,
            ..Default::default()
        })?;
        if matches!(reply.status, 401 | 403) {
            return Err("authentication failed".to_string());
        }
        if !(200..300).contains(&reply.status) {
            return Err(format!("v5 API: HTTP {}", reply.status));
        }
        if let Ok(answer) = serde_json::from_str::<V5ActionReply>(&reply.body) {
            if let Some(err) = answer.error {
                let msg = err.message.trim();
                return Err(format!("v5 API: {}", if msg.is_empty() { "error" } else { msg }));
            }
        }
        Ok(message.to_string())
    }
}

impl Widget for PiHole {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        if self.api_version == 5 {
            self.fetch_v5(http)
        } else {
            self.fetch_v6(http)
        }
    }

    fn actions(&self) -> Vec<ActionInfo> {
        if !self.allow_actions {
            return vec![];
        }
        vec![
            ActionInfo { id: "pause5", key: 'P', label: "pause 5 min", confirm: true },
            ActionInfo { id: "pause60", key: 'O', label: "pause 1 h", confirm: true },
            ActionInfo { id: "enable", key: 'E', label: "enable blocking", confirm: false },
        ]
    }

    fn perform(&mut self, id: &str, http: &dyn Http) -> Result<String, String> {
        if !self.allow_actions {
            return Err(ACTIONS_DISABLED.to_string());
        }
        if self.api_version == 5 {
            self.perform_v5(http, id)
        } else {
            self.perform_v6(http, id)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Response};
    use serde_json::Value;
    use std::sync::Mutex;

    const AUTH_OK: &str =
        r#"{"session":{"valid":true,"totp":false,"sid":"demo-sid","csrf":"x","validity":1800,"message":"password correct"},"took":0.01}"#;
    const SUMMARY: &str = r#"{"queries":{"total":48213,"blocked":9734,"percent_blocked":20.19,"unique_domains":6120,"forwarded":25120,"cached":13359},"clients":{"active":23,"total":31},"gravity":{"domains_being_blocked":1243871,"last_update":1765200000},"took":0.002}"#;
    const BLOCKING_ON: &str = r#"{"blocking":"enabled","timer":null,"took":0.001}"#;
    const BLOCKING_PAUSED: &str = r#"{"blocking":"disabled","timer":299.4,"took":0.001}"#;
    const SUMMARY_V5: &str = r#"{"domains_being_blocked":1243871,"dns_queries_today":48213,"ads_blocked_today":9734,"ads_percentage_today":20.19,"unique_domains":6120,"queries_forwarded":25120,"queries_cached":13359,"clients_ever_seen":31,"unique_clients":23,"status":"enabled"}"#;
    const URL: &str = "http://pihole.test";
    /// End of the v5 request path (`password` is the API token there).
    const V5_QUERY: &str = "admin/api.php?summaryRaw&auth=test-pass";

    fn widget(api_version: u8) -> PiHole {
        PiHole { name: "Pi-hole".into(), url: URL.into(), password: "test-pass".into(), api_version, insecure: false, allow_actions: false }
    }

    fn actions_enabled(api_version: u8) -> PiHole {
        PiHole { allow_actions: true, ..widget(api_version) }
    }

    fn fake_v6(blocking: &'static str) -> Fake {
        Fake(vec![("/api/auth", 200, AUTH_OK), ("/api/stats/summary", 200, SUMMARY), ("/api/dns/blocking", 200, blocking)])
    }

    fn line<'a>(state: &'a WidgetState, prefix: &str) -> &'a Line {
        state.lines.iter().find(|l| l.text.starts_with(prefix)).unwrap_or_else(|| {
            panic!("no line starting with {prefix:?}: {:?}", state.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>())
        })
    }

    fn header<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
        req.headers.iter().find(|(k, _)| k.as_str() == name).map(|(_, v)| v.as_str())
    }

    /// Wraps `Fake`, records every request, and can make `DELETE /api/auth` fail.
    struct Spy {
        fake: Fake,
        log: Mutex<Vec<Request>>,
        delete_status: Option<u16>,
    }

    impl Spy {
        fn new(answers: Vec<(&'static str, u16, &'static str)>) -> Self {
            Self { fake: Fake(answers), log: Mutex::new(Vec::new()), delete_status: None }
        }

        fn with_failing_delete(answers: Vec<(&'static str, u16, &'static str)>, status: u16) -> Self {
            Self { fake: Fake(answers), log: Mutex::new(Vec::new()), delete_status: Some(status) }
        }

        fn requests(&self) -> Vec<Request> {
            self.log.lock().expect("spy log").clone()
        }
    }

    impl Http for Spy {
        fn send(&self, req: &Request) -> Result<Response, String> {
            self.log.lock().expect("spy log").push(req.clone());
            if req.method == "DELETE" {
                if let Some(status) = self.delete_status {
                    return Ok(Response { status, body: String::new(), headers: Vec::new() });
                }
            }
            self.fake.send(req)
        }
    }

    #[test]
    fn v6_ok_tile_and_lines() {
        let mut w = widget(6);
        let st = w.fetch(&fake_v6(BLOCKING_ON));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "20.2 % blocked");
        assert_eq!(st.detail, "48k queries · 1.2M domains · 23 clients");
        assert_eq!(line(&st, "Blocking:").text, "Blocking: enabled");
        assert_eq!(line(&st, "Blocking:").health, Health::Ok);
        assert_eq!(line(&st, "Queries:").text, "Queries: 48213 (9734 blocked, 20.2 %)");
        assert_eq!(line(&st, "Unique domains:").text, "Unique domains: 6120");
        assert_eq!(line(&st, "Forwarded:").text, "Forwarded: 25120 · cached: 13359");
        assert_eq!(line(&st, "Blocklist:").text, "Blocklist: 1243871 domains");
        assert_eq!(line(&st, "Clients:").text, "Clients: 23 active / 31 total");
        assert_eq!(st.lines.len(), 6);
        assert!(st.lines.iter().all(|l| l.health == Health::Ok));
        assert_eq!(w.name(), "Pi-hole");
    }

    #[test]
    fn v6_paused_is_warn() {
        let mut w = widget(6);
        let st = w.fetch(&fake_v6(BLOCKING_PAUSED));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "20.2 % blocked");
        assert_eq!(st.detail, "48k queries · 1.2M domains · 23 clients");
        assert_eq!(line(&st, "Blocking:").text, "Blocking: paused (299 s left)");
        assert_eq!(line(&st, "Blocking:").health, Health::Warn);
        assert_eq!(line(&st, "Queries:").health, Health::Ok);

        let st = w.fetch(&fake_v6(r#"{"blocking":"disabled","timer":null}"#));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(line(&st, "Blocking:").text, "Blocking: paused");
        assert_eq!(line(&st, "Blocking:").health, Health::Warn);
    }

    #[test]
    fn v6_blocking_failed_or_missing_is_handled() {
        let mut w = widget(6);
        let st = w.fetch(&fake_v6(r#"{"blocking":"failed","timer":null}"#));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(line(&st, "Blocking:").text, "Blocking: failed");
        assert_eq!(line(&st, "Blocking:").health, Health::Warn);

        // No blocking answer (route absent): the stats still show, the state is unknown and not an alarm.
        let fake = Fake(vec![("/api/auth", 200, AUTH_OK), ("/api/stats/summary", 200, SUMMARY)]);
        let st = w.fetch(&fake);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "20.2 % blocked");
        assert_eq!(line(&st, "Blocking:").text, "Blocking: unknown");
        assert_eq!(line(&st, "Blocking:").health, Health::Ok);
    }

    #[test]
    fn v6_unreachable_and_errors_are_down() {
        let mut w = widget(6);
        let st = w.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert_eq!(st.detail, "unreachable");
        assert!(st.lines.is_empty());

        let st = w.fetch(&Fake(vec![("/api/auth", 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "auth: HTTP 500");

        let st = w.fetch(&Fake(vec![
            ("/api/auth", 200, r#"{"session":{"valid":true,"totp":false,"sid":"demo-sid"}}"#),
            ("/api/stats/summary", 500, ""),
        ]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "stats: HTTP 500");

        let st = w.fetch(&Fake(vec![("/api/auth", 200, AUTH_OK), ("/api/stats/summary", 200, "not json")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("stats: bad JSON:"), "{}", st.detail);

        let st = w.fetch(&Fake(vec![("/api/auth", 200, "not json")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("auth: bad JSON:"), "{}", st.detail);
    }

    #[test]
    fn v6_auth_failures_are_down_without_release() {
        let mut w = widget(6);
        let wrong = r#"{"session":{"valid":false,"totp":false,"sid":"","csrf":"","validity":-1,"message":"password incorrect"}}"#;
        let no_sid = r#"{"session":{"valid":true,"totp":false,"sid":""}}"#;
        for fake in [Fake(vec![("/api/auth", 401, wrong)]), Fake(vec![("/api/auth", 200, wrong)]), Fake(vec![("/api/auth", 200, no_sid)])] {
            let st = w.fetch(&fake);
            assert_eq!(st.health, Health::Down);
            assert_eq!(st.main, "down");
            assert_eq!(st.detail, "authentication failed");
        }

        // 2FA enabled: the session object says totp, the password alone is not enough.
        let totp = r#"{"session":{"valid":false,"totp":true,"sid":"","csrf":"","validity":-1,"message":"2FA required"}}"#;
        for fake in [Fake(vec![("/api/auth", 401, totp)]), Fake(vec![("/api/auth", 200, totp)])] {
            let st = w.fetch(&fake);
            assert_eq!(st.health, Health::Down);
            assert!(st.detail.starts_with("2FA required"), "{}", st.detail);
        }

        // No session was obtained: there is nothing to release.
        let spy = Spy::new(vec![("/api/auth", 401, wrong)]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Down);
        let reqs = spy.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "POST");
    }

    #[test]
    fn v6_auth_summary_blocking_then_release_with_sid_header() {
        let spy =
            Spy::new(vec![("/api/auth", 200, AUTH_OK), ("/api/stats/summary", 200, SUMMARY), ("/api/dns/blocking", 200, BLOCKING_ON)]);
        let mut w = widget(6);
        w.url = "http://pihole.test/".into();
        w.insecure = true;
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Ok);

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 4);
        assert_eq!((reqs[0].method, reqs[0].url.as_str()), ("POST", "http://pihole.test/api/auth"));
        assert_eq!(header(&reqs[0], "Content-Type"), Some("application/json"));
        assert_eq!(header(&reqs[0], "sid"), None);
        let body: Value = serde_json::from_str(reqs[0].body.as_deref().expect("auth body")).expect("auth body is JSON");
        assert_eq!(body["password"], "test-pass");

        assert_eq!((reqs[1].method, reqs[1].url.as_str()), ("GET", "http://pihole.test/api/stats/summary"));
        assert_eq!(header(&reqs[1], "sid"), Some("demo-sid"));
        assert!(reqs[1].body.is_none());
        assert_eq!((reqs[2].method, reqs[2].url.as_str()), ("GET", "http://pihole.test/api/dns/blocking"));
        assert_eq!(header(&reqs[2], "sid"), Some("demo-sid"));
        assert!(reqs[2].body.is_none());

        assert_eq!((reqs[3].method, reqs[3].url.as_str()), ("DELETE", "http://pihole.test/api/auth"));
        assert_eq!(header(&reqs[3], "sid"), Some("demo-sid"));
        assert!(reqs[3].body.is_none());
        assert!(reqs.iter().all(|r| r.insecure));
    }

    #[test]
    fn v6_releases_session_even_when_stats_fail() {
        let mut w = widget(6);
        let spy = Spy::new(vec![("/api/auth", 200, AUTH_OK), ("/api/stats/summary", 500, "")]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "stats: HTTP 500");
        let reqs = spy.requests();
        let last = reqs.last().expect("requests");
        assert_eq!((last.method, last.url.as_str()), ("DELETE", "http://pihole.test/api/auth"));
        assert_eq!(header(last, "sid"), Some("demo-sid"));
        assert_eq!(reqs.iter().filter(|r| r.method == "DELETE").count(), 1);
        assert_eq!(reqs.iter().filter(|r| r.url.ends_with("/api/dns/blocking")).count(), 0);

        let spy = Spy::new(vec![("/api/auth", 200, AUTH_OK), ("/api/stats/summary", 200, "not json")]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Down);
        assert_eq!(spy.requests().last().map(|r| r.method), Some("DELETE"));

        // Transport failure after sign-in: the release is still attempted.
        let spy = Spy::new(vec![("/api/auth", 200, AUTH_OK)]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "unreachable");
        let reqs = spy.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs.last().map(|r| r.method), Some("DELETE"));
    }

    #[test]
    fn v6_release_failure_warns_but_keeps_stats() {
        let spy = Spy::with_failing_delete(
            vec![("/api/auth", 200, AUTH_OK), ("/api/stats/summary", 200, SUMMARY), ("/api/dns/blocking", 200, BLOCKING_ON)],
            500,
        );
        let mut w = widget(6);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "20.2 % blocked");
        assert_eq!(st.detail, "48k queries · 1.2M domains · 23 clients");
        assert_eq!(line(&st, "Session:").text, "Session: release failed (HTTP 500)");
        assert_eq!(line(&st, "Session:").health, Health::Warn);
        assert_eq!(line(&st, "Blocking:").health, Health::Ok);
        assert_eq!(st.lines.len(), 7);
    }

    #[test]
    fn v6_computes_percent_and_tolerates_missing_fields() {
        let mut w = widget(6);
        let minimal = r#"{"queries":{"total":200,"blocked":50},"clients":{"active":2},"gravity":{"domains_being_blocked":900}}"#;
        let fake = Fake(vec![
            ("/api/auth", 200, r#"{"session":{"valid":true,"sid":"demo-sid"}}"#),
            ("/api/stats/summary", 200, minimal),
            ("/api/dns/blocking", 200, BLOCKING_ON),
        ]);
        let st = w.fetch(&fake);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "25 % blocked");
        assert_eq!(st.detail, "200 queries · 900 domains · 2 clients");
        assert_eq!(line(&st, "Queries:").text, "Queries: 200 (50 blocked, 25 %)");
        assert_eq!(line(&st, "Clients:").text, "Clients: 2 active / 0 total");
        assert_eq!(line(&st, "Blocklist:").text, "Blocklist: 900 domains");

        let empty = r#"{"queries":{"total":0,"blocked":0,"percent_blocked":0}}"#;
        let st =
            w.fetch(&Fake(vec![("/api/auth", 200, AUTH_OK), ("/api/stats/summary", 200, empty), ("/api/dns/blocking", 200, BLOCKING_ON)]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "0 % blocked");
        assert_eq!(st.detail, "0 queries · 0 domains · 0 clients");
    }

    #[test]
    fn v5_ok_single_request_and_same_tile() {
        let mut w = widget(5);
        w.url = "http://pihole.test/".into();
        let spy = Spy::new(vec![(V5_QUERY, 200, SUMMARY_V5)]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "20.2 % blocked");
        assert_eq!(st.detail, "48k queries · 1.2M domains · 23 clients");
        assert_eq!(line(&st, "Blocking:").text, "Blocking: enabled");
        assert_eq!(line(&st, "Queries:").text, "Queries: 48213 (9734 blocked, 20.2 %)");
        assert_eq!(line(&st, "Unique domains:").text, "Unique domains: 6120");
        assert_eq!(line(&st, "Forwarded:").text, "Forwarded: 25120 · cached: 13359");
        assert_eq!(line(&st, "Blocklist:").text, "Blocklist: 1243871 domains");
        assert_eq!(line(&st, "Clients:").text, "Clients: 23 active / 31 total");
        assert!(st.lines.iter().all(|l| l.health == Health::Ok));

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 1, "v5 makes a single request");
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].url, format!("{URL}/{V5_QUERY}"));
        assert!(reqs[0].headers.is_empty());
        assert!(reqs[0].body.is_none());
    }

    #[test]
    fn api_version_other_than_five_uses_v6() {
        for version in [0, 6, 7] {
            let mut w = widget(version);
            let st = w.fetch(&fake_v6(BLOCKING_ON));
            assert_eq!(st.health, Health::Ok, "api_version {version}");
            assert_eq!(st.main, "20.2 % blocked");
        }
    }

    #[test]
    fn v5_paused_is_warn() {
        let paused = r#"{"domains_being_blocked":1243871,"dns_queries_today":48213,"ads_blocked_today":9734,"ads_percentage_today":20.19,"unique_domains":6120,"queries_forwarded":25120,"queries_cached":13359,"clients_ever_seen":31,"unique_clients":23,"status":"disabled"}"#;
        let mut w = widget(5);
        let st = w.fetch(&Fake(vec![(V5_QUERY, 200, paused)]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "20.2 % blocked");
        assert_eq!(line(&st, "Blocking:").text, "Blocking: paused");
        assert_eq!(line(&st, "Blocking:").health, Health::Warn);
        assert_eq!(line(&st, "Queries:").health, Health::Ok);
    }

    #[test]
    fn v5_errors_are_down() {
        let mut w = widget(5);
        let st = w.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "unreachable");

        let st = w.fetch(&Fake(vec![(V5_QUERY, 401, r#"{"error":{"key":"unauthorized","message":"Unauthorized"}}"#)]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        let st = w.fetch(&Fake(vec![(V5_QUERY, 200, r#"{"error":{"key":"unauthorized","message":"Unauthorized"}}"#)]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "v5 API: Unauthorized");

        let st = w.fetch(&Fake(vec![(V5_QUERY, 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "v5 API: HTTP 500");

        let st = w.fetch(&Fake(vec![(V5_QUERY, 200, "not json")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("v5 API: bad JSON:"), "{}", st.detail);

        let st = w.fetch(&Fake(vec![(V5_QUERY, 200, "[]")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "v5 API: unexpected answer");

        let st = w.fetch(&Fake(vec![(V5_QUERY, 200, "{}")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "v5 API: unexpected answer");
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
        assert_eq!(compact(15_000_000), "15.0M");
        assert_eq!(fmt_pct(25.0), "25");
        assert_eq!(fmt_pct(0.0), "0");
        assert_eq!(fmt_pct(100.0), "100");
        assert_eq!(fmt_pct(20.19), "20.2");
        assert_eq!(fmt_pct(9.96), "10");
        assert_eq!(fmt_pct(9.94), "9.9");
    }

    #[test]
    fn actions_are_disabled_by_default() {
        for version in [5, 6] {
            let mut w = widget(version);
            assert!(w.actions().is_empty(), "api_version {version}");
            let spy = Spy::new(vec![]);
            let err = w.perform("pause5", &spy).expect_err("actions disabled");
            assert_eq!(err, ACTIONS_DISABLED);
            assert!(spy.requests().is_empty(), "no request when actions are disabled");
        }
    }

    #[test]
    fn actions_list_when_enabled() {
        let actions = actions_enabled(6).actions();
        assert_eq!(
            actions,
            vec![
                ActionInfo { id: "pause5", key: 'P', label: "pause 5 min", confirm: true },
                ActionInfo { id: "pause60", key: 'O', label: "pause 1 h", confirm: true },
                ActionInfo { id: "enable", key: 'E', label: "enable blocking", confirm: false },
            ]
        );
        assert_eq!(actions_enabled(5).actions().len(), 3);
    }

    #[test]
    fn v6_pause5_posts_timer_and_releases_session() {
        let mut w = actions_enabled(6);
        let spy = Spy::new(vec![("/api/auth", 200, AUTH_OK), ("/api/dns/blocking", 200, BLOCKING_PAUSED)]);
        assert_eq!(w.perform("pause5", &spy).expect("pause5"), "blocking paused 5 min");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!((reqs[0].method, reqs[0].url.as_str()), ("POST", "http://pihole.test/api/auth"));
        assert_eq!((reqs[1].method, reqs[1].url.as_str()), ("POST", "http://pihole.test/api/dns/blocking"));
        assert_eq!(header(&reqs[1], "sid"), Some("demo-sid"));
        assert_eq!(header(&reqs[1], "Content-Type"), Some("application/json"));
        let body: Value = serde_json::from_str(reqs[1].body.as_deref().expect("action body")).expect("action body is JSON");
        assert_eq!(body["blocking"], false);
        assert_eq!(body["timer"], 300);
        assert_eq!((reqs[2].method, reqs[2].url.as_str()), ("DELETE", "http://pihole.test/api/auth"));
        assert_eq!(header(&reqs[2], "sid"), Some("demo-sid"));
        assert!(reqs[2].body.is_none());
    }

    #[test]
    fn v6_pause60_and_enable_bodies() {
        let mut w = actions_enabled(6);
        let spy = Spy::new(vec![("/api/auth", 200, AUTH_OK), ("/api/dns/blocking", 200, BLOCKING_PAUSED)]);
        assert_eq!(w.perform("pause60", &spy).expect("pause60"), "blocking paused 1 h");
        let reqs = spy.requests();
        let body: Value = serde_json::from_str(reqs[1].body.as_deref().expect("action body")).expect("action body is JSON");
        assert_eq!(body["blocking"], false);
        assert_eq!(body["timer"], 3600);

        let spy = Spy::new(vec![("/api/auth", 200, AUTH_OK), ("/api/dns/blocking", 200, BLOCKING_ON)]);
        assert_eq!(w.perform("enable", &spy).expect("enable"), "blocking enabled");
        let reqs = spy.requests();
        let body: Value = serde_json::from_str(reqs[1].body.as_deref().expect("action body")).expect("action body is JSON");
        assert_eq!(body["blocking"], true);
        assert!(body.get("timer").is_none());
        assert_eq!(reqs.last().map(|r| r.method), Some("DELETE"));
    }

    #[test]
    fn v6_action_failure_still_releases_and_reports() {
        let mut w = actions_enabled(6);
        let spy = Spy::new(vec![("/api/auth", 200, AUTH_OK), ("/api/dns/blocking", 500, "")]);
        assert_eq!(w.perform("pause5", &spy).expect_err("action failed"), "blocking: HTTP 500");
        let reqs = spy.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!((reqs[2].method, reqs[2].url.as_str()), ("DELETE", "http://pihole.test/api/auth"));
        assert_eq!(header(&reqs[2], "sid"), Some("demo-sid"));

        let spy = Spy::new(vec![("/api/auth", 401, r#"{"session":{"valid":false}}"#)]);
        assert_eq!(w.perform("pause5", &spy).expect_err("auth failed"), "authentication failed");
        assert_eq!(spy.requests().len(), 1, "no session to release");
    }

    #[test]
    fn v6_release_failure_is_reported_in_the_message() {
        let mut w = actions_enabled(6);
        let spy = Spy::with_failing_delete(vec![("/api/auth", 200, AUTH_OK), ("/api/dns/blocking", 200, BLOCKING_ON)], 500);
        assert_eq!(w.perform("enable", &spy).expect("enable"), "blocking enabled (session release failed: HTTP 500)");
    }

    #[test]
    fn v5_actions_use_admin_api_queries() {
        let mut w = actions_enabled(5);
        let spy = Spy::new(vec![("disable=300&auth=test-pass", 200, "{}")]);
        assert_eq!(w.perform("pause5", &spy).expect("pause5"), "blocking paused 5 min");
        let reqs = spy.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].url, "http://pihole.test/admin/api.php?disable=300&auth=test-pass");
        assert!(reqs[0].headers.is_empty());
        assert!(reqs[0].body.is_none());

        let spy = Spy::new(vec![("disable=3600&auth=test-pass", 200, "{}")]);
        assert_eq!(w.perform("pause60", &spy).expect("pause60"), "blocking paused 1 h");
        assert_eq!(spy.requests()[0].url, "http://pihole.test/admin/api.php?disable=3600&auth=test-pass");

        let spy = Spy::new(vec![("enable&auth=test-pass", 200, "{}")]);
        assert_eq!(w.perform("enable", &spy).expect("enable"), "blocking enabled");
        assert_eq!(spy.requests()[0].url, "http://pihole.test/admin/api.php?enable&auth=test-pass");
    }

    #[test]
    fn v5_action_errors_are_reported() {
        let mut w = actions_enabled(5);
        let st = w.perform("pause5", &Fake(vec![])).expect_err("unreachable");
        assert_eq!(st, "unreachable");

        let spy = Spy::new(vec![("disable=300&auth=test-pass", 401, "")]);
        assert_eq!(w.perform("pause5", &spy).expect_err("auth failed"), "authentication failed");

        let spy = Spy::new(vec![("disable=300&auth=test-pass", 500, "")]);
        assert_eq!(w.perform("pause5", &spy).expect_err("http"), "v5 API: HTTP 500");

        let spy = Spy::new(vec![("disable=300&auth=test-pass", 200, r#"{"error":{"message":"Unauthorized"}}"#)]);
        assert_eq!(w.perform("pause5", &spy).expect_err("api error"), "v5 API: Unauthorized");

        let spy = Spy::new(vec![]);
        assert_eq!(w.perform("nope", &spy).expect_err("unknown"), "unknown action: nope");
        assert!(spy.requests().is_empty());
    }
}
