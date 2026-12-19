//! `speedtest` widget: latest Speedtest Tracker result (`GET /api/v1/results/latest`).
//!
//! Speedtest Tracker (alexjustesen/speedtest-tracker, API v1) answers
//! `{"data":{"download":..,"upload":..,"ping":..,"jitter":..,"status":"completed","created_at":"...Z"}}`.
//! The speed numbers are raw Ookla CLI `bandwidth` values, i.e. bytes per second; the one
//! conversion factor below turns them into decimal Mbit/s. Numbers may also come back as JSON
//! strings. Dates are parsed by a tiny ISO-8601 UTC parser so no date crate is needed.
use crate::http::{Http, Request};
use crate::widget::{Health, Line, Widget, WidgetState};
use serde::Deserialize;

/// The API's `download`/`upload` numbers are bytes per second; multiplying by this constant
/// gives Mbit/s (1 Mbit/s = 1_000_000 bit/s). If a Speedtest Tracker version returns bits/s
/// instead, this is the only line to change (`1.0 / 1_000_000.0`).
pub const API_SPEED_TO_MBPS: f64 = 8.0 / 1_000_000.0;

/// A test is stale once it is older than this (26 h), so a daily schedule has a 2 h margin.
pub const STALE_AFTER_S: i64 = 26 * 3600;

/// Speedtest Tracker tile. `url` is the server root (`http://speedtest.test`), a trailing slash
/// is ignored.
pub struct Speedtest {
    pub name: String,
    pub url: String,
    /// API token, sent as `Authorization: Bearer TOKEN`.
    pub token: String,
    /// Accept a self-signed certificate: defaults to true (self-hosted instances often ship one).
    pub insecure: bool,
    /// Optional minimum download speed in Mbit/s; below it the tile warns. `None` disables the check.
    pub min_down_mbps: Option<f64>,
}

impl Default for Speedtest {
    fn default() -> Self {
        Self { name: String::new(), url: String::new(), token: String::new(), insecure: true, min_down_mbps: None }
    }
}

impl Speedtest {
    pub fn new(name: impl Into<String>, url: impl Into<String>, token: impl Into<String>) -> Self {
        Self { name: name.into(), url: url.into(), token: token.into(), ..Self::default() }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LatestResponse {
    data: Option<LatestResult>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LatestResult {
    #[serde(default, deserialize_with = "de_opt_f64")]
    download: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64")]
    upload: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64")]
    ping: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_f64")]
    jitter: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_string")]
    status: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string")]
    created_at: Option<String>,
}

/// Accepts a JSON number or a numeric JSON string; anything else becomes `None`.
fn de_opt_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    })
}

fn de_opt_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::String(s) => Some(s),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    })
}

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (i64::from(month) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Civil date `(year, month, day)` for a count of days since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}

fn take_digits(bytes: &[u8], pos: &mut usize, count: usize) -> Option<u32> {
    let slice = bytes.get(*pos..*pos + count)?;
    let mut value = 0u32;
    for &b in slice {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(b - b'0');
    }
    *pos += count;
    Some(value)
}

/// Parse an ISO-8601 UTC timestamp (`2026-12-19T10:00:00.123456Z`, `+00:00`, or any `±HH:MM`
/// offset) into Unix seconds. A timestamp without a zone is taken as UTC. Fractions of a
/// second are accepted and truncated.
pub fn parse_iso8601_utc(input: &str) -> Option<i64> {
    let bytes = input.trim().as_bytes();
    let mut pos = 0usize;
    let year = i64::from(take_digits(bytes, &mut pos, 4)?);
    if bytes.get(pos) != Some(&b'-') {
        return None;
    }
    pos += 1;
    let month = take_digits(bytes, &mut pos, 2)?;
    if bytes.get(pos) != Some(&b'-') {
        return None;
    }
    pos += 1;
    let day = take_digits(bytes, &mut pos, 2)?;
    if !matches!(bytes.get(pos), Some(b'T' | b't' | b' ')) {
        return None;
    }
    pos += 1;
    let hour = take_digits(bytes, &mut pos, 2)?;
    if bytes.get(pos) != Some(&b':') {
        return None;
    }
    pos += 1;
    let minute = take_digits(bytes, &mut pos, 2)?;
    if bytes.get(pos) != Some(&b':') {
        return None;
    }
    pos += 1;
    let second = take_digits(bytes, &mut pos, 2)?;

    if matches!(bytes.get(pos), Some(b'.' | b',')) {
        pos += 1;
        let start = pos;
        while bytes.get(pos).is_some_and(|b| b.is_ascii_digit()) {
            pos += 1;
        }
        if pos == start {
            return None;
        }
    }

    let offset_s = match bytes.get(pos) {
        None => 0i64,
        Some(b'Z' | b'z') => {
            pos += 1;
            0
        }
        Some(&sign @ (b'+' | b'-')) => {
            pos += 1;
            let off_h = take_digits(bytes, &mut pos, 2)?;
            if bytes.get(pos) == Some(&b':') {
                pos += 1;
            }
            let off_m = if bytes.get(pos).is_some_and(|b| b.is_ascii_digit()) { take_digits(bytes, &mut pos, 2)? } else { 0 };
            if off_h > 23 || off_m > 59 {
                return None;
            }
            let total = i64::from(off_h) * 3600 + i64::from(off_m) * 60;
            if sign == b'+' {
                total
            } else {
                -total
            }
        }
        Some(_) => return None,
    };
    if pos != bytes.len() {
        return None;
    }
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
    Some(seconds - offset_s)
}

/// Render Unix seconds as `YYYY-MM-DD HH:MM UTC`.
fn fmt_utc(epoch_s: i64) -> String {
    let days = epoch_s.div_euclid(86_400);
    let rem = epoch_s.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02} UTC", rem / 3600, (rem % 3600) / 60)
}

fn fmt_trim(value: f64, decimals: usize) -> String {
    let mut text = format!("{value:.decimals$}");
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    text
}

fn fmt_mbps(mbps: f64) -> String {
    format!("{} Mbit/s", fmt_trim(mbps, 1))
}

fn fmt_ms(ms: f64) -> String {
    format!("{} ms", fmt_trim(ms, 1))
}

fn fmt_age(age_s: i64) -> String {
    if age_s < 60 {
        "just now".into()
    } else if age_s < 3600 {
        format!("{}m ago", age_s / 60)
    } else {
        format!("{}h ago", age_s / 3600)
    }
}

fn to_mbps(raw: Option<f64>) -> f64 {
    let value = raw.unwrap_or(0.0);
    if value.is_finite() && value > 0.0 {
        value * API_SPEED_TO_MBPS
    } else {
        0.0
    }
}

fn non_negative(raw: Option<f64>) -> Option<f64> {
    raw.filter(|v| v.is_finite() && *v >= 0.0)
}

fn tile(result: &LatestResult, now_s: i64, min_down_mbps: Option<f64>) -> WidgetState {
    let status_raw = result.status.as_deref().unwrap_or("").trim();
    let status_lower = status_raw.to_ascii_lowercase();
    if status_lower == "failed" {
        return WidgetState::down("test failed");
    }

    let down = to_mbps(result.download);
    let up = to_mbps(result.upload);
    let ping = non_negative(result.ping);
    let jitter = non_negative(result.jitter);

    let created = result.created_at.as_deref().and_then(parse_iso8601_utc);
    let age = created.map(|t| now_s.saturating_sub(t).max(0));
    let stale = age.is_some_and(|a| a > STALE_AFTER_S);
    let below_min = min_down_mbps.filter(|m| m.is_finite()).is_some_and(|min| down < min);
    let status_warn = !status_raw.is_empty() && status_lower != "completed";
    let status_text = if status_raw.is_empty() { "unknown" } else { status_raw };

    let health = if stale || below_min || status_warn { Health::Warn } else { Health::Ok };

    let age_text = age.map(fmt_age).unwrap_or_else(|| "time unknown".into());
    let ping_text = ping.map(fmt_ms).unwrap_or_else(|| "n/a".into());
    let detail = format!("{} up · {ping_text} · {age_text}", fmt_mbps(up));

    let download_text = match (below_min, min_down_mbps) {
        (true, Some(min)) => format!("Download: {} (below {} Mbit/s)", fmt_mbps(down), fmt_trim(min, 1)),
        _ => format!("Download: {}", fmt_mbps(down)),
    };

    let mut lines = Vec::with_capacity(6);
    lines.push(Line { text: download_text, health: if below_min { Health::Warn } else { Health::Ok } });
    lines.push(Line { text: format!("Upload: {}", fmt_mbps(up)), health: Health::Ok });
    lines.push(Line {
        text: match ping {
            Some(v) => format!("Ping: {}", fmt_ms(v)),
            None => "Ping: n/a".into(),
        },
        health: Health::Ok,
    });
    if let Some(jitter_ms) = jitter {
        lines.push(Line { text: format!("Jitter: {}", fmt_ms(jitter_ms)), health: Health::Ok });
    }
    lines.push(Line { text: format!("Status: {status_text}"), health: if status_warn { Health::Warn } else { Health::Ok } });
    lines.push(Line {
        text: match created {
            Some(epoch) => format!("Date: {}", fmt_utc(epoch)),
            None => "Date: unknown".into(),
        },
        health: if stale { Health::Warn } else { Health::Ok },
    });

    WidgetState { health, main: fmt_mbps(down), detail, lines }
}

impl Widget for Speedtest {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let base = self.url.trim().trim_end_matches('/');
        let req = Request {
            method: "GET",
            url: format!("{base}/api/v1/results/latest"),
            headers: vec![
                ("Authorization".to_string(), format!("Bearer {}", self.token)),
                ("Accept".to_string(), "application/json".to_string()),
            ],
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
            return WidgetState::down(format!("HTTP {}", reply.status));
        }
        let parsed: LatestResponse = match serde_json::from_str(&reply.body) {
            Ok(p) => p,
            Err(e) => return WidgetState::down(format!("bad JSON: {e}")),
        };
        let Some(result) = parsed.data else {
            return WidgetState::down("no result");
        };
        tile(&result, now_unix(), self.min_down_mbps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Response};
    use std::sync::Mutex;

    const URL: &str = "http://speedtest.test";
    const PATH: &str = "/api/v1/results/latest";
    /// 2026-12-19T10:00:00Z, computed with `days_from_civil` in the tests below.
    const NOW: i64 = 1_797_674_400;

    fn widget() -> Speedtest {
        Speedtest::new("Speedtest", URL, "demo-token")
    }

    fn iso_at(epoch_s: i64) -> String {
        let days = epoch_s.div_euclid(86_400);
        let rem = epoch_s.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem % 3600) / 60, rem % 60)
    }

    fn line<'a>(state: &'a WidgetState, prefix: &str) -> &'a Line {
        state.lines.iter().find(|l| l.text.starts_with(prefix)).unwrap_or_else(|| {
            panic!("no line starting with {prefix:?}: {:?}", state.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>())
        })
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
    fn iso8601_parser_accepts_utc_fractions_and_offsets() {
        assert_eq!(parse_iso8601_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601_utc("2000-01-01T00:00:00Z"), Some(946_684_800));
        assert_eq!(parse_iso8601_utc("2024-02-29T23:59:59Z"), Some(1_709_251_199));
        assert_eq!(parse_iso8601_utc("2026-12-19T10:00:00.123456Z"), Some(NOW));
        assert_eq!(parse_iso8601_utc("2026-12-19T12:00:00+02:00"), Some(NOW));
        assert_eq!(parse_iso8601_utc("2026-12-19T05:00:00-0500"), Some(NOW));
        assert_eq!(parse_iso8601_utc("2026-12-19T10:00:00"), Some(NOW));
        assert_eq!(parse_iso8601_utc("2026-12-19 10:00:00z"), Some(NOW));

        assert_eq!(parse_iso8601_utc("2023-02-29T00:00:00Z"), None);
        assert_eq!(parse_iso8601_utc("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_iso8601_utc("2026-12-19T24:00:00Z"), None);
        assert_eq!(parse_iso8601_utc("2026-12-19T10:00:00+25:00"), None);
        assert_eq!(parse_iso8601_utc("2026-12-19"), None);
        assert_eq!(parse_iso8601_utc("2026-12-19T10:00:00.Z"), None);
        assert_eq!(parse_iso8601_utc("2026-12-19T10:00:00Zx"), None);
        assert_eq!(parse_iso8601_utc("not a date"), None);

        assert_eq!(fmt_utc(946_684_800), "2000-01-01 00:00 UTC");
        assert_eq!(fmt_utc(NOW), "2026-12-19 10:00 UTC");
        for epoch in [0, 946_684_800, NOW, 1_709_251_199] {
            assert_eq!(parse_iso8601_utc(&iso_at(epoch)), Some(epoch), "round-trip {epoch}");
        }
    }

    #[test]
    fn age_and_speed_formatting() {
        assert_eq!(fmt_age(0), "just now");
        assert_eq!(fmt_age(59), "just now");
        assert_eq!(fmt_age(60), "1m ago");
        assert_eq!(fmt_age(125), "2m ago");
        assert_eq!(fmt_age(3600), "1h ago");
        assert_eq!(fmt_age(7200), "2h ago");
        assert_eq!(fmt_age(26 * 3600 + 59), "26h ago");
        assert_eq!(fmt_mbps(412.0), "412 Mbit/s");
        assert_eq!(fmt_mbps(412.34), "412.3 Mbit/s");
        assert_eq!(fmt_mbps(0.0), "0 Mbit/s");
        assert_eq!(fmt_ms(14.3), "14.3 ms");
        assert_eq!(fmt_ms(14.0), "14 ms");
    }

    #[test]
    fn fresh_result_ok_tile_and_lines() {
        let body = format!(
            r#"{{"data":{{"ping":14.3,"download":51500000,"upload":10625000,"jitter":1.2,"status":"completed","created_at":"{}"}}}}"#,
            iso_at(NOW - 7200)
        );
        let parsed: LatestResponse = serde_json::from_str(&body).expect("sample JSON");
        let st = tile(&parsed.data.expect("data"), NOW, None);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "412 Mbit/s");
        assert_eq!(st.detail, "85 Mbit/s up · 14.3 ms · 2h ago");
        assert_eq!(st.lines.len(), 6);
        assert_eq!(st.lines[0].text, "Download: 412 Mbit/s");
        assert_eq!(st.lines[1].text, "Upload: 85 Mbit/s");
        assert_eq!(st.lines[2].text, "Ping: 14.3 ms");
        assert_eq!(st.lines[3].text, "Jitter: 1.2 ms");
        assert_eq!(st.lines[4].text, "Status: completed");
        assert_eq!(st.lines[5].text, "Date: 2026-12-19 08:00 UTC");
        assert!(st.lines.iter().all(|l| l.health == Health::Ok));
    }

    #[test]
    fn numbers_as_json_strings_and_optional_jitter() {
        let body = format!(
            r#"{{"data":{{"ping":"14.3","download":"51500000","upload":"10625000","status":"completed","created_at":"{}"}}}}"#,
            iso_at(NOW - 120)
        );
        let parsed: LatestResponse = serde_json::from_str(&body).expect("numeric strings");
        let st = tile(&parsed.data.expect("data"), NOW, None);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "412 Mbit/s");
        assert_eq!(st.detail, "85 Mbit/s up · 14.3 ms · 2m ago");
        assert_eq!(st.lines.len(), 5, "no jitter line when absent");
        assert!(st.lines.iter().all(|l| !l.text.starts_with("Jitter:")));
    }

    #[test]
    fn stale_after_26_hours_warns() {
        let make = |age_s: i64| {
            let body = format!(
                r#"{{"data":{{"ping":10,"download":51500000,"upload":10625000,"status":"completed","created_at":"{}"}}}}"#,
                iso_at(NOW - age_s)
            );
            let parsed: LatestResponse = serde_json::from_str(&body).expect("sample JSON");
            tile(&parsed.data.expect("data"), NOW, None)
        };

        let at_limit = make(STALE_AFTER_S);
        assert_eq!(at_limit.health, Health::Ok, "exactly 26 h old is still fresh");
        assert_eq!(line(&at_limit, "Date:").health, Health::Ok);

        let stale = make(STALE_AFTER_S + 1);
        assert_eq!(stale.health, Health::Warn);
        assert_eq!(stale.main, "412 Mbit/s");
        assert_eq!(stale.detail, "85 Mbit/s up · 10 ms · 26h ago");
        assert_eq!(line(&stale, "Date:").health, Health::Warn);
        assert_eq!(line(&stale, "Download:").health, Health::Ok);
    }

    #[test]
    fn optional_minimum_download_threshold_warns() {
        let body = format!(
            r#"{{"data":{{"ping":10,"download":51500000,"upload":10625000,"status":"completed","created_at":"{}"}}}}"#,
            iso_at(NOW - 60)
        );
        let parsed: LatestResponse = serde_json::from_str(&body).expect("sample JSON");
        let data = parsed.data.expect("data");

        let below = tile(&data, NOW, Some(500.0));
        assert_eq!(below.health, Health::Warn);
        assert_eq!(below.main, "412 Mbit/s");
        assert_eq!(line(&below, "Download:").text, "Download: 412 Mbit/s (below 500 Mbit/s)");
        assert_eq!(line(&below, "Download:").health, Health::Warn);
        assert_eq!(line(&below, "Upload:").health, Health::Ok);

        assert_eq!(tile(&data, NOW, Some(412.0)).health, Health::Ok, "equal to the threshold is fine");
        assert_eq!(tile(&data, NOW, Some(300.0)).health, Health::Ok);
        assert_eq!(tile(&data, NOW, None).health, Health::Ok);
    }

    #[test]
    fn failed_status_is_down_even_with_fresh_date() {
        let body = format!(r#"{{"data":{{"ping":0,"download":0,"upload":0,"status":"failed","created_at":"{}"}}}}"#, iso_at(NOW));
        let parsed: LatestResponse = serde_json::from_str(&body).expect("sample JSON");
        let st = tile(&parsed.data.expect("data"), NOW, None);
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert_eq!(st.detail, "test failed");
        assert!(st.lines.is_empty());
    }

    #[test]
    fn fetch_request_uses_bearer_token_and_accept_json() {
        let body = format!(
            r#"{{"data":{{"ping":14.3,"download":51500000,"upload":10625000,"jitter":1.2,"status":"completed","created_at":"{}"}}}}"#,
            iso_at(now_unix() - 3600)
        );
        let leaked: &'static str = Box::leak(body.into_boxed_str());
        let spy = Spy::new(vec![(PATH, 200, leaked)]);
        let mut w = widget();
        w.url = format!("{URL}/");
        w.token = "demo-token".into();
        w.insecure = false;
        w.min_down_mbps = Some(500.0);
        let st = w.fetch(&spy);
        assert_eq!(w.name(), "Speedtest");
        assert_eq!(st.health, Health::Warn, "412 Mbit/s is below the configured 500");
        assert_eq!(st.main, "412 Mbit/s");
        assert_eq!(st.detail, "85 Mbit/s up · 14.3 ms · 1h ago");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].url, format!("{URL}{PATH}"));
        assert_eq!(header(&reqs[0], "Authorization"), Some("Bearer demo-token"));
        assert_eq!(header(&reqs[0], "Accept"), Some("application/json"));
        assert!(!reqs[0].insecure);
        assert!(reqs[0].body.is_none());
        assert!(reqs[0].unix_socket.is_none());

        // Defaults: insecure true (self-signed homelab instances), threshold none.
        let d = Speedtest::default();
        assert!(d.insecure);
        assert_eq!(d.min_down_mbps, None);
    }

    #[test]
    fn unreachable_and_http_and_json_errors_are_down() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert_eq!(st.detail, "unreachable");

        let st = w.fetch(&Fake(vec![(PATH, 401, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        let st = w.fetch(&Fake(vec![(PATH, 403, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        let st = w.fetch(&Fake(vec![(PATH, 500, "")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "HTTP 500");

        let st = w.fetch(&Fake(vec![(PATH, 200, "not json")]));
        assert_eq!(st.health, Health::Down);
        assert!(st.detail.starts_with("bad JSON:"), "{}", st.detail);

        let st = w.fetch(&Fake(vec![(PATH, 200, "{}")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "no result");

        let st = w.fetch(&Fake(vec![(PATH, 200, r#"{"data":null}"#)]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "no result");
    }

    #[test]
    fn missing_fields_are_tolerated_without_fake_numbers() {
        let st = w_missing();
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "0 Mbit/s");
        assert_eq!(st.detail, "0 Mbit/s up · n/a · time unknown");
        assert_eq!(line(&st, "Download:").text, "Download: 0 Mbit/s");
        assert_eq!(line(&st, "Upload:").text, "Upload: 0 Mbit/s");
        assert_eq!(line(&st, "Ping:").text, "Ping: n/a");
        assert_eq!(line(&st, "Status:").text, "Status: unknown");
        assert_eq!(line(&st, "Date:").text, "Date: unknown");
        assert_eq!(st.lines.len(), 5);
    }

    fn w_missing() -> WidgetState {
        let mut w = widget();
        w.url = URL.into();
        w.min_down_mbps = None;
        let body = r#"{"data":{"download":null,"upload":"","ping":"abc","status":"","created_at":"garbage"}}"#;
        w.fetch(&Fake(vec![(PATH, 200, body)]))
    }
}
