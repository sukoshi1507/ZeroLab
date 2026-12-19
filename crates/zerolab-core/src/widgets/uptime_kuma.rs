//! `uptime_kuma` widget: public status page (`/api/status-page/<slug>` + `/api/status-page/heartbeat/<slug>`).
use crate::http::{Http, Request};
use crate::widget::{Health, Line, Widget, WidgetState};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

pub struct UptimeKuma {
    pub name: String,
    pub url: String,
    pub slug: String,
}

#[derive(Debug, Deserialize)]
struct StatusPage {
    #[serde(default, rename = "publicGroupList")]
    groups: Vec<Group>,
}

#[derive(Debug, Deserialize)]
struct Group {
    #[serde(default, rename = "monitorList")]
    monitors: Vec<Monitor>,
}

#[derive(Debug, Deserialize)]
struct Monitor {
    #[serde(default)]
    id: Value,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Default, Deserialize)]
struct Heartbeats {
    #[serde(default, rename = "heartbeatList")]
    heartbeat_list: HashMap<String, Vec<Heartbeat>>,
    #[serde(default, rename = "uptimeList")]
    uptime_list: HashMap<String, Value>,
}

#[derive(Debug, Deserialize)]
struct Heartbeat {
    #[serde(default)]
    status: Option<i64>,
    #[serde(default)]
    ping: Option<Value>,
    #[serde(default)]
    msg: Option<String>,
}

fn get_json<T: DeserializeOwned>(http: &dyn Http, url: String, what: &str) -> Result<T, String> {
    let r = http.send(&Request { url, ..Default::default() })?;
    if !(200..300).contains(&r.status) {
        return Err(format!("{what}: HTTP {}", r.status));
    }
    serde_json::from_str::<T>(&r.body).map_err(|e| format!("{what}: bad JSON: {e}"))
}

fn id_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// `uptimeList` holds fractions (0.0..=1.0); tolerate a percentage already > 1.
fn parse_uptime(v: &Value) -> Option<f64> {
    let raw = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().trim_end_matches('%').parse::<f64>().ok()?,
        _ => return None,
    };
    if !raw.is_finite() || raw < 0.0 {
        return None;
    }
    Some(if raw <= 1.0 { raw * 100.0 } else { raw })
}

fn fmt_uptime(pct: f64) -> String {
    let text = format!("{:.2}", pct.clamp(0.0, 100.0));
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{text}%")
}

fn fmt_ping(v: Option<&Value>) -> String {
    let ms = match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.parse::<f64>().ok(),
        _ => None,
    };
    match ms {
        Some(ms) if ms.is_finite() && ms >= 0.0 => {
            if ms.fract() == 0.0 {
                format!("{ms:.0} ms")
            } else {
                format!("{ms:.1} ms")
            }
        }
        _ => "-".into(),
    }
}

impl Widget for UptimeKuma {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let base = self.url.trim_end_matches('/');
        let slug = self.slug.trim_matches('/');
        let page: StatusPage = match get_json(http, format!("{base}/api/status-page/{slug}"), "status page") {
            Ok(p) => p,
            Err(e) => return WidgetState::down(e),
        };
        let hb: Heartbeats = match get_json(http, format!("{base}/api/status-page/heartbeat/{slug}"), "heartbeats") {
            Ok(h) => h,
            Err(e) => return WidgetState::down(e),
        };

        let monitors: Vec<&Monitor> = page.groups.iter().flat_map(|g| g.monitors.iter()).collect();
        let total = monitors.len();
        let mut up_count = 0usize;
        let mut down_count = 0usize;
        let mut lines = Vec::with_capacity(total);

        for m in monitors {
            let id = id_key(&m.id);
            let last = hb.heartbeat_list.get(&id).and_then(|list| list.last());
            let status = last.and_then(|h| h.status);
            let (health, label) = match status {
                Some(0) => (Health::Down, "down"),
                Some(1) => (Health::Ok, "up"),
                Some(2) => (Health::Warn, "pending"),
                Some(3) => (Health::Warn, "maintenance"),
                _ => (Health::Warn, "unknown"),
            };
            if status == Some(1) {
                up_count += 1;
            } else if status == Some(0) {
                down_count += 1;
            }

            let name = if m.name.trim().is_empty() { format!("#{id}") } else { m.name.clone() };
            let ping = fmt_ping(last.and_then(|h| h.ping.as_ref()));
            let mut parts = vec![name, ping];
            match hb.uptime_list.get(&format!("{id}_24")).and_then(parse_uptime) {
                Some(pct) => parts.push(format!("{} 24h", fmt_uptime(pct))),
                None => parts.push("-".into()),
            }
            if status == Some(1) {
                // Up: ping and uptime say it all.
            } else {
                let msg = last.and_then(|h| h.msg.as_deref()).map(str::trim).filter(|s| !s.is_empty());
                match msg {
                    Some(msg) => parts.push(msg.to_string()),
                    None if status == Some(0) || status.is_none() => parts.push(label.into()),
                    None if status == Some(2) || status == Some(3) => parts.push(label.into()),
                    None => {}
                }
            }

            lines.push(Line { text: parts.join(" · "), health });
        }

        let other_count = total.saturating_sub(up_count + down_count);
        let health = if down_count > 0 {
            Health::Down
        } else if up_count < total {
            Health::Warn
        } else {
            Health::Ok
        };
        let detail = if total == 0 {
            "no monitors".into()
        } else if down_count > 0 && other_count > 0 {
            format!("{down_count} down, {other_count} pending")
        } else if down_count > 0 {
            format!("{down_count} down")
        } else if other_count > 0 {
            format!("{other_count} pending")
        } else {
            "all up".into()
        };

        WidgetState { health, main: format!("{up_count}/{total} up"), detail, lines }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Fake;

    const PAGE: &str = r#"{
        "config": {"title": "Homelab"},
        "incident": null,
        "publicGroupList": [
            {
                "id": 1,
                "name": "Services",
                "weight": 1,
                "monitorList": [
                    {"id": 1, "name": "Website", "type": "http", "url": "https://example.test"},
                    {"id": 2, "name": "Database", "type": "tcp"}
                ]
            },
            {
                "id": 2,
                "name": "Jobs",
                "weight": 2,
                "monitorList": [
                    {"id": 3, "name": "Backup", "type": "push"}
                ]
            }
        ]
    }"#;

    const HEARTBEATS_MIXED: &str = r#"{
        "heartbeatList": {
            "1": [
                {"status": 1, "time": "2026-12-19 10:00:00", "msg": "", "ping": 40},
                {"status": 1, "time": "2026-12-19 10:01:00", "msg": "", "ping": 42}
            ],
            "2": [
                {"status": 1, "time": "2026-12-19 10:00:00", "msg": "", "ping": 10},
                {"status": 0, "time": "2026-12-19 10:05:00", "msg": "connect ECONNREFUSED db:5432", "ping": null}
            ],
            "3": [
                {"status": 1, "time": "2026-12-19 10:01:00", "msg": "", "ping": 15}
            ]
        },
        "uptimeList": {"1_24": 0.999, "2_24": 0.5, "3_24": 1}
    }"#;

    const PAGE_ONE: &str = r#"{
        "publicGroupList": [
            {"id": 1, "name": "Services", "monitorList": [{"id": 7, "name": "Router", "type": "ping"}]}
        ]
    }"#;

    fn widget() -> UptimeKuma {
        UptimeKuma { name: "kuma".into(), url: "http://kuma:3001".into(), slug: "home".into() }
    }

    #[test]
    fn down_monitor_makes_tile_down() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![("/api/status-page/home", 200, PAGE), ("/api/status-page/heartbeat/home", 200, HEARTBEATS_MIXED)]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "2/3 up");
        assert_eq!(st.detail, "1 down");
        assert_eq!(st.lines.len(), 3);
        assert_eq!(st.lines[0].health, Health::Ok);
        assert!(st.lines[0].text.contains("Website"));
        assert!(st.lines[0].text.contains("42 ms"));
        assert!(st.lines[0].text.contains("99.9% 24h"));
        assert_eq!(st.lines[1].health, Health::Down);
        assert!(st.lines[1].text.contains("Database"));
        assert!(st.lines[1].text.contains("50% 24h"));
        assert!(st.lines[1].text.contains("ECONNREFUSED"));
        assert_eq!(st.lines[2].health, Health::Ok);
        assert!(st.lines[2].text.contains("Backup"));
        assert!(st.lines[2].text.contains("15 ms"));
        assert!(st.lines[2].text.contains("100% 24h"));
    }

    #[test]
    fn all_up_is_ok_with_missing_optional_fields() {
        let mut w = widget();
        let hb = r#"{"heartbeatList":{"7":[{"status":1}]},"uptimeList":{}}"#;
        let st = w.fetch(&Fake(vec![("/api/status-page/home", 200, PAGE_ONE), ("/api/status-page/heartbeat/home", 200, hb)]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "1/1 up");
        assert_eq!(st.detail, "all up");
        assert_eq!(st.lines.len(), 1);
        assert_eq!(st.lines[0].health, Health::Ok);
        assert!(st.lines[0].text.contains("Router"));
        assert!(st.lines[0].text.contains("-"));
    }

    #[test]
    fn pending_and_missing_heartbeat_are_warn() {
        let mut w = widget();
        let hb = r#"{"heartbeatList":{"7":[{"status":2,"msg":"Waiting for first check"}]},"uptimeList":{}}"#;
        let st = w.fetch(&Fake(vec![("/api/status-page/home", 200, PAGE_ONE), ("/api/status-page/heartbeat/home", 200, hb)]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "0/1 up");
        assert!(st.detail.contains("pending"));
        assert_eq!(st.lines[0].health, Health::Warn);
        assert!(st.lines[0].text.contains("Waiting for first check"));

        let st = w.fetch(&Fake(vec![
            ("/api/status-page/home", 200, PAGE_ONE),
            ("/api/status-page/heartbeat/home", 200, r#"{"heartbeatList":{},"uptimeList":{}}"#),
        ]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "0/1 up");
        assert_eq!(st.lines[0].health, Health::Warn);
        assert!(st.lines[0].text.contains("unknown"));
    }

    #[test]
    fn http_and_json_errors_are_down() {
        let mut w = widget();
        let st = w.fetch(&Fake(vec![
            ("/api/status-page/home", 500, ""),
            ("/api/status-page/heartbeat/home", 200, r#"{"heartbeatList":{},"uptimeList":{}}"#),
        ]));
        assert_eq!(st.health, Health::Down);
        // heartbeat endpoint missing from the fake -> unreachable
        let st = w.fetch(&Fake(vec![("/api/status-page/home", 200, PAGE_ONE)]));
        assert_eq!(st.health, Health::Down);
        let st = w.fetch(&Fake(vec![("/api/status-page/home", 200, "not json"), ("/api/status-page/heartbeat/home", 200, "{}")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(w.name(), "kuma");
    }
}
