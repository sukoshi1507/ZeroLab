//! `docker` widget: container states from the Docker Engine API (`GET /containers/json?all=1`).
use crate::http::{Http, Request};
use crate::widget::{Health, Line, Widget, WidgetState};
use serde::Deserialize;

pub struct Docker {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
struct Container {
    #[serde(default, rename = "Id")]
    id: String,
    #[serde(default, rename = "Names")]
    names: Vec<String>,
    #[serde(default, rename = "State")]
    state: String,
    #[serde(default, rename = "Status")]
    status: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HealthCheck {
    None,
    Healthy,
    Unhealthy,
    Starting,
}

impl HealthCheck {
    /// Docker reports health inside the `Status` text ("Up 2 hours (healthy)", "(unhealthy)", "(health: starting)").
    fn from_status(status: &str) -> Self {
        let s = status.to_ascii_lowercase();
        if s.contains("unhealthy") {
            Self::Unhealthy
        } else if s.contains("starting") {
            Self::Starting
        } else if s.contains("healthy") {
            Self::Healthy
        } else {
            Self::None
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::None => "no healthcheck",
            Self::Healthy => "healthy",
            Self::Unhealthy => "unhealthy",
            Self::Starting => "starting",
        }
    }
}

fn display_name(c: &Container) -> String {
    if let Some(n) = c.names.iter().map(|n| n.trim_start_matches('/')).find(|n| !n.is_empty()) {
        return n.to_string();
    }
    let short: String = c.id.chars().take(12).collect();
    if short.is_empty() {
        "?".into()
    } else {
        short
    }
}

impl Widget for Docker {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let raw = self.url.trim();
        let (base, unix_socket) = match raw.strip_prefix("unix://") {
            Some(path) => {
                if path.is_empty() {
                    return WidgetState::down("missing unix socket path");
                }
                ("http://localhost", Some(path.to_string()))
            }
            None => (raw.trim_end_matches('/'), None),
        };
        let url = format!("{base}/containers/json?all=1");
        let r = match http.send(&Request { url, unix_socket, ..Default::default() }) {
            Ok(r) => r,
            Err(e) => return WidgetState::down(e),
        };
        if !(200..300).contains(&r.status) {
            return WidgetState::down(format!("HTTP {}", r.status));
        }
        let containers: Vec<Container> = match serde_json::from_str(&r.body) {
            Ok(c) => c,
            Err(e) => return WidgetState::down(format!("bad JSON: {e}")),
        };

        let total = containers.len();
        let mut running = 0usize;
        let mut stopped = 0usize;
        let mut unhealthy = 0usize;
        let mut lines = Vec::with_capacity(total);
        for c in &containers {
            let is_running = c.state.eq_ignore_ascii_case("running");
            let check = HealthCheck::from_status(&c.status);
            if is_running {
                running += 1;
            } else {
                stopped += 1;
            }
            if check == HealthCheck::Unhealthy {
                unhealthy += 1;
            }
            let line_health =
                if is_running && check != HealthCheck::Unhealthy && check != HealthCheck::Starting { Health::Ok } else { Health::Warn };
            let status = if c.status.is_empty() { c.state.as_str() } else { c.status.as_str() };
            lines.push(Line { text: format!("{} · {} · {}", display_name(c), status, check.label()), health: line_health });
        }

        let health = if unhealthy > 0 || stopped > 0 { Health::Warn } else { Health::Ok };
        let mut issues = Vec::new();
        if stopped > 0 {
            issues.push(format!("{stopped} stopped"));
        }
        if unhealthy > 0 {
            issues.push(format!("{unhealthy} unhealthy"));
        }
        let detail = if issues.is_empty() {
            if total == 0 {
                "no containers".into()
            } else {
                "all running".into()
            }
        } else {
            issues.join(", ")
        };

        WidgetState { health, main: format!("{running}/{total} running"), detail, lines }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Fake;

    const MIXED: &str = r#"[
        {"Id":"aaa111bbb222","Names":["/nginx"],"Image":"nginx:latest","State":"running","Status":"Up 2 hours (healthy)"},
        {"Id":"ccc333ddd444","Names":["/worker"],"Image":"worker:latest","State":"running","Status":"Up 10 minutes (unhealthy)"},
        {"Id":"eee555fff666","Names":["/redis"],"Image":"redis:7","State":"exited","Status":"Exited (0) 3 hours ago"}
    ]"#;

    const ALL_OK: &str = r#"[
        {"Id":"abc123","Names":["/app"],"State":"running","Status":"Up 5 minutes (healthy)"},
        {"Id":"def456","Names":["/db"],"State":"running","Status":"Up 3 days"}
    ]"#;

    fn widget(url: &str) -> Docker {
        Docker { name: "docker".into(), url: url.into() }
    }

    #[test]
    fn mixed_states_warn_with_one_line_per_container() {
        let mut w = widget("http://docker:2375");
        let st = w.fetch(&Fake(vec![("/containers/json?all=1", 200, MIXED)]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "2/3 running");
        assert!(st.detail.contains("1 stopped"), "{}", st.detail);
        assert!(st.detail.contains("1 unhealthy"), "{}", st.detail);
        assert_eq!(st.lines.len(), 3);
        assert_eq!(st.lines[0].health, Health::Ok);
        assert!(st.lines[0].text.contains("nginx"));
        assert!(st.lines[0].text.contains("Up 2 hours"));
        assert!(st.lines[0].text.ends_with("healthy"));
        assert_eq!(st.lines[1].health, Health::Warn);
        assert!(st.lines[1].text.contains("worker"));
        assert!(st.lines[1].text.ends_with("unhealthy"));
        assert_eq!(st.lines[2].health, Health::Warn);
        assert!(st.lines[2].text.contains("redis"));
        assert!(st.lines[2].text.contains("Exited"));
    }

    #[test]
    fn all_running_is_ok_and_trailing_slash_is_tolerated() {
        let mut w = widget("http://docker:2375/");
        let st = w.fetch(&Fake(vec![("/containers/json?all=1", 200, ALL_OK)]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "2/2 running");
        assert_eq!(st.detail, "all running");
        assert_eq!(st.lines.len(), 2);
        assert!(st.lines[0].text.contains("app") && st.lines[0].text.ends_with("healthy"));
        assert!(st.lines[1].text.contains("db") && st.lines[1].text.ends_with("no healthcheck"));
        assert!(st.lines.iter().all(|l| l.health == Health::Ok));
    }

    #[test]
    fn empty_list_is_ok() {
        let mut w = widget("http://docker:2375");
        let st = w.fetch(&Fake(vec![("/containers/json?all=1", 200, "[]")]));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "0/0 running");
        assert_eq!(st.detail, "no containers");
        assert!(st.lines.is_empty());
    }

    #[test]
    fn http_and_json_errors_are_down() {
        let mut w = widget("http://docker:2375");
        assert_eq!(w.fetch(&Fake(vec![("/containers/json?all=1", 500, "")])).health, Health::Down);
        assert_eq!(w.fetch(&Fake(vec![])).health, Health::Down);
        assert_eq!(w.fetch(&Fake(vec![("/containers/json?all=1", 200, "not json")])).health, Health::Down);
        assert_eq!(w.name(), "docker");
    }

    struct Capture {
        last: std::sync::Mutex<Option<Request>>,
    }

    impl Http for Capture {
        fn send(&self, req: &Request) -> Result<crate::http::Response, String> {
            *self.last.lock().expect("capture lock") = Some(req.clone());
            Ok(crate::http::Response { status: 200, body: "[]".into(), ..Default::default() })
        }
    }

    #[test]
    fn unix_socket_url_sets_request_socket() {
        let capture = Capture { last: std::sync::Mutex::new(None) };
        let mut w = widget("unix:///tmp/docker.sock");
        let st = w.fetch(&capture);
        assert_eq!(st.health, Health::Ok);
        let req = capture.last.lock().expect("capture lock").clone().expect("request seen");
        assert_eq!(req.unix_socket.as_deref(), Some("/tmp/docker.sock"));
        assert_eq!(req.url, "http://localhost/containers/json?all=1");
        assert!(req.method.is_empty());

        let mut w = widget("unix://");
        assert_eq!(w.fetch(&capture).health, Health::Down);
    }
}
