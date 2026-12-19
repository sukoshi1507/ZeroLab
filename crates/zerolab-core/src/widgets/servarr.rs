//! `servarr` widgets: Sonarr, Radarr, Lidarr, Readarr (queue + health) and Prowlarr (indexers + health).
//!
//! Sonarr and Radarr answer on `/api/v3`, Lidarr and Readarr on `/api/v1`. `GET /api/<v>/queue` lists the
//! downloads in flight (`size`, `sizeleft`, `timeleft`, `trackedDownloadStatus`, `errorMessage`) and
//! `GET /api/<v>/health` the warnings; both read the `X-Api-Key` header. The tile counts the queue, the
//! detail names the most advanced download, the lines list the queue then the health warnings.
//!
//! Prowlarr (`/api/v1`) lists its indexers (`/api/v1/indexer`), the ones currently disabled
//! (`/api/v1/indexerstatus`, `disabledTill` set) and the same health warnings. Its tile is
//! `functional/enabled` indexers; only enabled indexers are counted, so a deliberately switched-off one
//! is not an alarm.
use crate::http::{Http, Request};
use crate::widget::{Health, Line, Widget, WidgetState};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::collections::HashMap;

/// The four Servarr applications sharing the queue/health API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServarrKind {
    Sonarr,
    Radarr,
    Lidarr,
    Readarr,
}

impl ServarrKind {
    /// Case-insensitive type name from the configuration (`sonarr`, `radarr`, `lidarr`, `readarr`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sonarr" => Some(Self::Sonarr),
            "radarr" => Some(Self::Radarr),
            "lidarr" => Some(Self::Lidarr),
            "readarr" => Some(Self::Readarr),
            _ => None,
        }
    }

    /// API version segment: Sonarr and Radarr are on v3, Lidarr and Readarr still on v1.
    fn api_version(self) -> &'static str {
        match self {
            Self::Sonarr | Self::Radarr => "v3",
            Self::Lidarr | Self::Readarr => "v1",
        }
    }
}

/// One Servarr instance. `url` is the server root (`http://sonarr.home`), a trailing slash is ignored.
pub struct Servarr {
    pub kind: ServarrKind,
    pub name: String,
    pub url: String,
    /// API key sent as `X-Api-Key`.
    pub api_key: String,
    /// Accept a self-signed certificate.
    pub insecure: bool,
}

/// One Prowlarr instance (same credentials as a Servarr).
pub struct Prowlarr {
    pub name: String,
    pub url: String,
    pub api_key: String,
    pub insecure: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct QueuePage {
    total_records: u64,
    records: Vec<QueueRecord>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct QueueRecord {
    title: String,
    status: String,
    tracked_download_status: String,
    error_message: String,
    size: f64,
    sizeleft: f64,
    timeleft: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct HealthEntry {
    #[serde(rename = "type")]
    kind: String,
    source: String,
    message: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Indexer {
    id: i64,
    name: String,
    #[serde(default = "yes")]
    enable: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct IndexerStatus {
    indexer_id: i64,
    disabled_till: Option<String>,
}

fn yes() -> bool {
    true
}

fn get_json<T: DeserializeOwned>(http: &dyn Http, url: &str, api_key: &str, insecure: bool, what: &str) -> Result<T, WidgetState> {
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

/// Percentage for a tile or detail: no decimal when whole ("45 %"), one otherwise ("12.5 %").
fn fmt_pct(pct: f64) -> String {
    if (pct - pct.round()).abs() < 0.05 {
        format!("{pct:.0}")
    } else {
        format!("{pct:.1}")
    }
}

/// Downloaded share of a queue record, 0..100.
fn progress(rec: &QueueRecord) -> f64 {
    if rec.size > 0.0 {
        ((rec.size - rec.sizeleft) / rec.size * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    }
}

/// Payload of a line: the progress and the ETA.
fn progress_eta(rec: &QueueRecord) -> String {
    format!("{} % · {}", fmt_pct(progress(rec)), eta_text(rec.timeleft.as_deref()))
}

fn title(rec: &QueueRecord) -> &str {
    let t = rec.title.trim();
    if t.is_empty() {
        "?"
    } else {
        t
    }
}

/// A download the server itself flags: warning/error state, an error message, or a failed status.
fn download_failed(rec: &QueueRecord) -> bool {
    matches!(rec.tracked_download_status.as_str(), "warning" | "error")
        || !rec.error_message.trim().is_empty()
        || rec.status.eq_ignore_ascii_case("failed")
}

/// Servarr `timeleft`: `HH:MM:SS` or `D.HH:MM:SS` -> seconds.
fn eta_seconds(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (days, clock) = match raw.split_once('.') {
        Some((d, rest)) => (d.trim().parse::<u64>().ok()?, rest),
        None => (0, raw),
    };
    let parts: Vec<u64> = clock.split(':').map(|p| p.trim().parse::<u64>().ok()).collect::<Option<Vec<_>>>()?;
    let (h, m, s) = match parts.as_slice() {
        [h, m, s] => (*h, *m, *s),
        [m, s] => (0, *m, *s),
        _ => return None,
    };
    if m >= 60 || s >= 60 {
        return None;
    }
    Some(((days * 24 + h) * 60 + m) * 60 + s)
}

/// Short ETA: "45 s", "5 min", "2 h 05", "1 d 2 h".
fn fmt_eta(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} s")
    } else if secs < 3_600 {
        format!("{} min", secs / 60)
    } else if secs < 86_400 {
        format!("{} h {:02}", secs / 3_600, (secs % 3_600) / 60)
    } else {
        format!("{} d {} h", secs / 86_400, (secs % 86_400) / 3_600)
    }
}

fn eta_text(raw: Option<&str>) -> String {
    raw.and_then(eta_seconds).map_or_else(|| "ETA unknown".to_string(), fmt_eta)
}

fn health_text(entry: &HealthEntry) -> String {
    let msg = entry.message.trim();
    let fallback = entry.source.trim();
    let body = if msg.is_empty() {
        if fallback.is_empty() {
            "health warning"
        } else {
            fallback
        }
    } else {
        msg
    };
    let kind = entry.kind.trim();
    if kind.is_empty() {
        body.to_string()
    } else {
        format!("{kind}: {body}")
    }
}

fn queue_tile(page: &QueuePage, warnings: &[HealthEntry]) -> WidgetState {
    let total = page.total_records.max(page.records.len() as u64);
    let mut failing = 0usize;
    let mut lines = Vec::with_capacity(page.records.len() + warnings.len());
    for rec in &page.records {
        let bad = download_failed(rec);
        if bad {
            failing += 1;
        }
        lines.push(Line { text: format!("{} · {}", title(rec), progress_eta(rec)), health: if bad { Health::Warn } else { Health::Ok } });
    }
    for w in warnings {
        lines.push(Line { text: health_text(w), health: Health::Warn });
    }
    let health = if failing > 0 || !warnings.is_empty() { Health::Warn } else { Health::Ok };
    let detail = page
        .records
        .iter()
        .max_by(|a, b| progress(a).total_cmp(&progress(b)))
        .map_or_else(|| "queue empty".to_string(), |rec| format!("{} · {}", title(rec), progress_eta(rec)));
    WidgetState { health, main: format!("{total} in queue"), detail, lines }
}

impl Widget for Servarr {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let base = self.url.trim().trim_end_matches('/');
        let v = self.kind.api_version();
        let page: QueuePage = match get_json(http, &format!("{base}/api/{v}/queue"), &self.api_key, self.insecure, "queue") {
            Ok(p) => p,
            Err(state) => return state,
        };
        // Health is a bonus: a failing call must not hide a queue that answered fine.
        let warnings = get_json::<Vec<HealthEntry>>(http, &format!("{base}/api/{v}/health"), &self.api_key, self.insecure, "health")
            .unwrap_or_default();
        queue_tile(&page, &warnings)
    }
}

fn prowlarr_tile(indexers: &[Indexer], statuses: &[IndexerStatus], warnings: &[HealthEntry]) -> WidgetState {
    let enabled: Vec<&Indexer> = indexers.iter().filter(|i| i.enable).collect();
    let total = enabled.len();
    let disabled: HashMap<i64, &str> = statuses
        .iter()
        .filter_map(|s| {
            let till = s.disabled_till.as_deref().map(str::trim).filter(|t| !t.is_empty())?;
            Some((s.indexer_id, till))
        })
        .collect();
    let mut lines = Vec::new();
    let mut failing = 0usize;
    for idx in &enabled {
        if let Some(till) = disabled.get(&idx.id) {
            failing += 1;
            let name = if idx.name.trim().is_empty() { format!("indexer #{}", idx.id) } else { idx.name.clone() };
            // Prowlarr sends an ISO-8601 UTC stamp; the date and hour are enough on a tile line.
            let until = till.chars().take(16).collect::<String>();
            lines.push(Line { text: format!("{name} · disabled until {until} UTC"), health: Health::Warn });
        }
    }
    for w in warnings {
        lines.push(Line { text: health_text(w), health: Health::Warn });
    }
    let functional = total - failing;
    let health = if failing > 0 || !warnings.is_empty() { Health::Warn } else { Health::Ok };
    let detail = if total == 0 {
        "no indexers".to_string()
    } else if failing == 0 {
        "all functional".to_string()
    } else {
        format!("{failing} failing")
    };
    WidgetState { health, main: format!("{functional}/{total}"), detail, lines }
}

impl Widget for Prowlarr {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let base = self.url.trim().trim_end_matches('/');
        let indexers: Vec<Indexer> = match get_json(http, &format!("{base}/api/v1/indexer"), &self.api_key, self.insecure, "indexer") {
            Ok(i) => i,
            Err(state) => return state,
        };
        // Statuses and health are optional: without them the indexer list still gives the tile.
        let statuses =
            get_json::<Vec<IndexerStatus>>(http, &format!("{base}/api/v1/indexerstatus"), &self.api_key, self.insecure, "indexerstatus")
                .unwrap_or_default();
        let warnings = get_json::<Vec<HealthEntry>>(http, &format!("{base}/api/v1/health"), &self.api_key, self.insecure, "health")
            .unwrap_or_default();
        prowlarr_tile(&indexers, &statuses, &warnings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Response};
    use std::sync::Mutex;

    const URL: &str = "http://servarr.test";

    const QUEUE: &str = r#"{"page":1,"pageSize":10,"totalRecords":2,"records":[
        {"title":"Show.S01E01.1080p","status":"downloading","trackedDownloadStatus":"ok","errorMessage":"","size":2000000000,"sizeleft":500000000,"timeleft":"00:10:00"},
        {"title":"Movie.2024.2160p","status":"downloading","trackedDownloadStatus":"ok","errorMessage":"","size":1000000000,"sizeleft":100000000,"timeleft":"1.02:03:04"}
    ]}"#;
    const QUEUE_WARN: &str = r#"{"totalRecords":2,"records":[
        {"title":"Show.S01E02","status":"downloading","trackedDownloadStatus":"warning","errorMessage":"","size":1000,"sizeleft":500,"timeleft":"00:00:30"},
        {"title":"Broken.Release","status":"failed","trackedDownloadStatus":"ok","errorMessage":"Import failed","size":0,"sizeleft":0,"timeleft":null}
    ]}"#;
    const HEALTH_WARN: &str =
        r#"[{"source":"IndexerLongTermStatusCheck","type":"warning","message":"Indexer NZBgeek is failing","wikiUrl":""}]"#;

    fn sonarr() -> Servarr {
        Servarr { kind: ServarrKind::Sonarr, name: "Sonarr".into(), url: URL.into(), api_key: "test-key".into(), insecure: false }
    }

    fn prowlarr() -> Prowlarr {
        Prowlarr { name: "Prowlarr".into(), url: URL.into(), api_key: "test-key".into(), insecure: false }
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
    fn queue_ok_tile_detail_and_lines() {
        let mut w = sonarr();
        let spy = Spy::new(vec![("/api/v3/queue", 200, QUEUE), ("/api/v3/health", 200, "[]")]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "2 in queue");
        assert_eq!(st.detail, "Movie.2024.2160p · 90 % · 1 d 2 h");
        assert_eq!(st.lines.len(), 2);
        assert!(st.lines.iter().all(|l| l.health == Health::Ok));
        assert_eq!(st.lines[0].text, "Show.S01E01.1080p · 75 % · 10 min");
        assert_eq!(st.lines[1].text, "Movie.2024.2160p · 90 % · 1 d 2 h");
        assert_eq!(w.name(), "Sonarr");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].url, "http://servarr.test/api/v3/queue");
        assert_eq!(header(&reqs[0], "X-Api-Key"), Some("test-key"));
        assert_eq!(reqs[0].method, "GET");
        assert!(reqs[0].body.is_none());
        assert!(!reqs[0].insecure);
        assert_eq!(reqs[1].url, "http://servarr.test/api/v3/health");
        assert_eq!(header(&reqs[1], "X-Api-Key"), Some("test-key"));
    }

    #[test]
    fn lidarr_and_readarr_use_v1_and_trailing_slash_is_trimmed() {
        for kind in [ServarrKind::Lidarr, ServarrKind::Readarr] {
            let mut w =
                Servarr { kind, name: "Music".into(), url: "http://servarr.test/".into(), api_key: "test-key".into(), insecure: true };
            let spy = Spy::new(vec![("/api/v1/queue", 200, "{}"), ("/api/v1/health", 200, "[]")]);
            let st = w.fetch(&spy);
            assert_eq!(st.health, Health::Ok, "{kind:?}");
            assert_eq!(st.main, "0 in queue");
            assert_eq!(st.detail, "queue empty");
            assert!(st.lines.is_empty());
            let reqs = spy.requests();
            assert_eq!(reqs[0].url, "http://servarr.test/api/v1/queue");
            assert_eq!(reqs[1].url, "http://servarr.test/api/v1/health");
            assert!(reqs.iter().all(|r| r.insecure));
        }
        assert_eq!(ServarrKind::parse(" Radarr "), Some(ServarrKind::Radarr));
        assert_eq!(ServarrKind::parse("lidarr"), Some(ServarrKind::Lidarr));
        assert_eq!(ServarrKind::parse("prowlarr"), None);
    }

    #[test]
    fn health_warnings_and_download_errors_warn() {
        let mut w = sonarr();
        let st = w.fetch(&Fake(vec![("/api/v3/queue", 200, QUEUE), ("/api/v3/health", 200, HEALTH_WARN)]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "2 in queue");
        assert_eq!(st.lines.len(), 3);
        assert_eq!(st.lines[0].health, Health::Ok);
        assert_eq!(st.lines[2].text, "warning: Indexer NZBgeek is failing");
        assert_eq!(st.lines[2].health, Health::Warn);

        let st = w.fetch(&Fake(vec![("/api/v3/queue", 200, QUEUE_WARN), ("/api/v3/health", 200, "[]")]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "2 in queue");
        // The most advanced record is the 50 % one (the failed record has no size).
        assert_eq!(st.detail, "Show.S01E02 · 50 % · 30 s");
        assert_eq!(st.lines.len(), 2);
        assert_eq!(st.lines[0].text, "Show.S01E02 · 50 % · 30 s");
        assert_eq!(st.lines[0].health, Health::Warn);
        assert_eq!(st.lines[1].text, "Broken.Release · 0 % · ETA unknown");
        assert_eq!(st.lines[1].health, Health::Warn);
    }

    #[test]
    fn health_failure_does_not_hide_a_working_queue() {
        let mut w = sonarr();
        let fake = Fake(vec![("/api/v3/queue", 200, QUEUE)]);
        let st = w.fetch(&fake);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "2 in queue");
        assert_eq!(st.lines.len(), 2);

        let st = w.fetch(&Fake(vec![("/api/v3/queue", 200, QUEUE), ("/api/v3/health", 500, "")]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.lines.len(), 2);
    }

    #[test]
    fn unreachable_auth_and_bad_answers_are_down() {
        let mut w = sonarr();
        let st = w.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert_eq!(st.detail, "unreachable");

        let st = w.fetch(&Fake(vec![("/api/v3/queue", 401, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        let st = w.fetch(&Fake(vec![("/api/v3/queue", 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "queue: HTTP 500");

        let st = w.fetch(&Fake(vec![("/api/v3/queue", 200, "not json")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("queue: bad JSON:"), "{}", st.detail);
        assert!(st.lines.is_empty());
    }

    #[test]
    fn eta_and_percent_helpers() {
        assert_eq!(eta_seconds("00:05:00"), Some(300));
        assert_eq!(eta_seconds("01:02:03"), Some(3_723));
        assert_eq!(eta_seconds("1.02:03:04"), Some(86_400 + 7_384));
        assert_eq!(eta_seconds(""), None);
        assert_eq!(eta_seconds("bogus"), None);
        assert_eq!(eta_seconds("00:61:00"), None);
        assert_eq!(fmt_eta(45), "45 s");
        assert_eq!(fmt_eta(300), "5 min");
        assert_eq!(fmt_eta(3_600 + 5 * 60), "1 h 05");
        assert_eq!(fmt_eta(86_400 + 2 * 3_600), "1 d 2 h");
        assert_eq!(fmt_pct(75.0), "75");
        assert_eq!(fmt_pct(12.5), "12.5");
        assert_eq!(fmt_pct(0.0), "0");
    }

    const INDEXERS: &str = r#"[
        {"id":1,"name":"NZBgeek","enable":true},
        {"id":2,"name":"TorrentLeech","enable":true},
        {"id":3,"name":"Off","enable":false}
    ]"#;
    const STATUSES: &str = r#"[{"indexerId":2,"disabledTill":"2026-12-19T10:00:00Z"}]"#;

    #[test]
    fn prowlarr_counts_functional_indexers_and_lists_failures() {
        let mut w = prowlarr();
        let spy =
            Spy::new(vec![("/api/v1/indexer", 200, INDEXERS), ("/api/v1/indexerstatus", 200, STATUSES), ("/api/v1/health", 200, "[]")]);
        let st = w.fetch(&spy);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "1/2", "the switched-off indexer is not counted");
        assert_eq!(st.detail, "1 failing");
        assert_eq!(st.lines.len(), 1);
        assert_eq!(st.lines[0].text, "TorrentLeech · disabled until 2026-12-19T10:00 UTC");
        assert_eq!(st.lines[0].health, Health::Warn);
        assert_eq!(w.name(), "Prowlarr");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].url, "http://servarr.test/api/v1/indexer");
        assert_eq!(reqs[1].url, "http://servarr.test/api/v1/indexerstatus");
        assert_eq!(reqs[2].url, "http://servarr.test/api/v1/health");
        assert!(reqs.iter().all(|r| header(r, "X-Api-Key") == Some("test-key")));
    }

    #[test]
    fn prowlarr_all_functional_and_health_warning() {
        let mut w = prowlarr();
        let st =
            w.fetch(&Fake(vec![("/api/v1/indexer", 200, INDEXERS), ("/api/v1/indexerstatus", 200, "[]"), ("/api/v1/health", 200, "[]")]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "2/2");
        assert_eq!(st.detail, "all functional");
        assert!(st.lines.is_empty());

        let st = w.fetch(&Fake(vec![
            ("/api/v1/indexer", 200, INDEXERS),
            ("/api/v1/indexerstatus", 200, r#"[{"indexerId":2,"disabledTill":null}]"#),
            ("/api/v1/health", 200, HEALTH_WARN),
        ]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "2/2");
        assert_eq!(st.lines.len(), 1);
        assert_eq!(st.lines[0].text, "warning: Indexer NZBgeek is failing");

        let st = w.fetch(&Fake(vec![("/api/v1/indexer", 200, "[]"), ("/api/v1/indexerstatus", 200, "[]"), ("/api/v1/health", 200, "[]")]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "0/0");
        assert_eq!(st.detail, "no indexers");
    }

    #[test]
    fn prowlarr_unreachable_and_unauthorized_are_down() {
        let mut w = prowlarr();
        assert_eq!(w.fetch(&Fake(vec![])).detail, "unreachable");
        let st = w.fetch(&Fake(vec![("/api/v1/indexer", 401, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");
        let st = w.fetch(&Fake(vec![("/api/v1/indexer", 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "indexer: HTTP 500");
    }
}
