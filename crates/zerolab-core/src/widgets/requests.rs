//! `requests` widget: Jellyseerr and Overseerr (same API): media request counts and version.
//!
//! `GET /api/v1/request/count` with `X-Api-Key` answers `total`, `pending`, `approved`, `processing`,
//! `available`, `declined`; `GET /api/v1/status` gives `version` and `updateAvailable`. The tile counts
//! the pending requests, the detail sums up the rest, the version is a line.
use crate::http::{Http, Request};
use crate::widget::{Health, Line, Widget, WidgetState};
use serde::Deserialize;

/// The two applications sharing the request API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Jellyseerr,
    Overseerr,
}

impl RequestKind {
    /// Case-insensitive type name from the configuration (`jellyseerr`, `overseerr`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "jellyseerr" => Some(Self::Jellyseerr),
            "overseerr" => Some(Self::Overseerr),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Jellyseerr => "Jellyseerr",
            Self::Overseerr => "Overseerr",
        }
    }
}

/// One Jellyseerr/Overseerr instance. `url` is the server root (`http://jellyseerr.home`); a trailing
/// slash is ignored.
pub struct Requests {
    pub kind: RequestKind,
    pub name: String,
    pub url: String,
    /// API key sent as `X-Api-Key`.
    pub api_key: String,
    /// Accept a self-signed certificate.
    pub insecure: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Counts {
    total: u64,
    pending: u64,
    approved: u64,
    processing: u64,
    available: u64,
    declined: u64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Status {
    version: String,
    update_available: bool,
}

fn get_json<T: serde::de::DeserializeOwned>(
    http: &dyn Http,
    url: &str,
    api_key: &str,
    insecure: bool,
    what: &str,
) -> Result<T, WidgetState> {
    let req = Request {
        method: "GET",
        url: url.to_string(),
        headers: vec![("X-Api-Key".to_string(), api_key.to_string()), ("Accept".to_string(), "application/json".to_string())],
        insecure,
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

impl Widget for Requests {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let base = self.url.trim().trim_end_matches('/');
        let counts: Counts = match get_json(http, &format!("{base}/api/v1/request/count"), &self.api_key, self.insecure, "count") {
            Ok(c) => c,
            Err(state) => return state,
        };
        // The version is a bonus: a failing status call must not hide the counts.
        let status = get_json::<Status>(http, &format!("{base}/api/v1/status"), &self.api_key, self.insecure, "status").ok();

        let mut health = Health::Ok;
        let mut lines = vec![
            Line { text: format!("Pending: {} · processing: {}", counts.pending, counts.processing), health: Health::Ok },
            Line { text: format!("Approved: {} · declined: {}", counts.approved, counts.declined), health: Health::Ok },
            Line { text: format!("Available: {} of {}", counts.available, counts.total), health: Health::Ok },
        ];
        if let Some(s) = status {
            let version = s.version.trim();
            let version = if version.is_empty() { "unknown" } else { version };
            let (text, line_health) = if s.update_available {
                health = Health::Warn;
                (format!("Version: {version} ({} update available)", self.kind.label()), Health::Warn)
            } else {
                (format!("Version: {version} ({})", self.kind.label()), Health::Ok)
            };
            lines.push(Line { text, health: line_health });
        }

        WidgetState {
            health,
            main: format!("{} pending", counts.pending),
            detail: format!("{} total · {} approved · {} available", counts.total, counts.approved, counts.available),
            lines,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Response};
    use std::sync::Mutex;

    const URL: &str = "http://requests.test";
    const COUNTS: &str = r#"{"total":7,"movie":4,"tv":3,"pending":2,"approved":1,"declined":0,"processing":1,"available":3,"completed":3}"#;
    const STATUS: &str = r#"{"version":"1.33.0","commitTag":"local","updateAvailable":false,"commitsBehind":0}"#;
    const STATUS_UPDATE: &str = r#"{"version":"1.33.0","updateAvailable":true,"commitsBehind":12}"#;

    fn widget(kind: RequestKind) -> Requests {
        Requests { kind, name: kind.label().into(), url: URL.into(), api_key: "test-key".into(), insecure: false }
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
    fn counts_tile_detail_lines_and_version() {
        let mut w = widget(RequestKind::Jellyseerr);
        let spy = Spy::new(vec![("/api/v1/request/count", 200, COUNTS), ("/api/v1/status", 200, STATUS)]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "2 pending");
        assert_eq!(st.detail, "7 total · 1 approved · 3 available");
        assert_eq!(st.lines.len(), 4);
        assert!(st.lines.iter().all(|l| l.health == Health::Ok));
        assert_eq!(st.lines[0].text, "Pending: 2 · processing: 1");
        assert_eq!(st.lines[1].text, "Approved: 1 · declined: 0");
        assert_eq!(st.lines[2].text, "Available: 3 of 7");
        assert_eq!(st.lines[3].text, "Version: 1.33.0 (Jellyseerr)");
        assert_eq!(w.name(), "Jellyseerr");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].url, "http://requests.test/api/v1/request/count");
        assert_eq!(header(&reqs[0], "X-Api-Key"), Some("test-key"));
        assert!(!reqs[0].insecure);
        assert_eq!(reqs[1].url, "http://requests.test/api/v1/status");
        assert_eq!(header(&reqs[1], "X-Api-Key"), Some("test-key"));
    }

    #[test]
    fn overseerr_uses_v1_and_its_label() {
        let mut w = widget(RequestKind::Overseerr);
        w.url = "http://requests.test/".into();
        w.insecure = true;
        let spy = Spy::new(vec![("/api/v1/request/count", 200, COUNTS), ("/api/v1/status", 200, STATUS)]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "2 pending");
        assert_eq!(st.lines[3].text, "Version: 1.33.0 (Overseerr)");
        let reqs = spy.requests();
        assert_eq!(reqs[0].url, "http://requests.test/api/v1/request/count");
        assert!(reqs.iter().all(|r| r.insecure));
        assert_eq!(RequestKind::parse(" Jellyseerr "), Some(RequestKind::Jellyseerr));
        assert_eq!(RequestKind::parse("sonarr"), None);
    }

    #[test]
    fn update_available_warns_and_status_failure_is_tolerated() {
        let mut w = widget(RequestKind::Jellyseerr);
        let st = w.fetch(&Fake(vec![("/api/v1/request/count", 200, COUNTS), ("/api/v1/status", 200, STATUS_UPDATE)]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.lines.len(), 4);
        assert_eq!(st.lines[3].text, "Version: 1.33.0 (Jellyseerr update available)");
        assert_eq!(st.lines[3].health, Health::Warn);

        let st = w.fetch(&Fake(vec![("/api/v1/request/count", 200, COUNTS)]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.lines.len(), 3);

        let st = w.fetch(&Fake(vec![("/api/v1/request/count", 200, COUNTS), ("/api/v1/status", 500, "")]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.lines.len(), 3);
    }

    #[test]
    fn missing_fields_default_to_zero() {
        let mut w = widget(RequestKind::Jellyseerr);
        let st = w.fetch(&Fake(vec![("/api/v1/request/count", 200, "{}")]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "0 pending");
        assert_eq!(st.detail, "0 total · 0 approved · 0 available");
        assert_eq!(st.lines.len(), 3);
    }

    #[test]
    fn unreachable_auth_and_bad_answers_are_down() {
        let mut w = widget(RequestKind::Jellyseerr);
        let st = w.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert_eq!(st.detail, "unreachable");
        assert!(st.lines.is_empty());

        let st = w.fetch(&Fake(vec![("/api/v1/request/count", 401, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        let st = w.fetch(&Fake(vec![("/api/v1/request/count", 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "count: HTTP 500");

        let st = w.fetch(&Fake(vec![("/api/v1/request/count", 200, "not json")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("count: bad JSON:"), "{}", st.detail);
    }
}
