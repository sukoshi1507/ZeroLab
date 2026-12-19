//! Connection diagnosis for one widget: can its config build, is the TCP endpoint reachable, and does the
//! widget get a healthy answer from the HTTP client? Errors are classified into short advice keys; the UI
//! translates them. Secrets are never repeated in a report message.
use crate::config::{resolve_widgets, Config, WidgetConfig};
use crate::http::Http;
use crate::widget::Health;
use serde_json::Value;
use std::cmp::Reverse;
use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// TCP connect budget of the `dns+connect` step.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);

/// Short advice key derived from a failure, translated by the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Advice {
    Dns,
    Refused,
    Timeout,
    Tls,
    Auth,
    NotFound,
    Other(String),
}

/// Outcome of one diagnostic step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail(String),
    Skipped,
}

/// One diagnostic step: a fixed label and its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub label: String,
    pub outcome: Outcome,
}

/// Result of [`test_connection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestReport {
    pub steps: Vec<Step>,
    pub advice: Option<Advice>,
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

/// True when `code` appears as its own number in `lower` (e.g. "HTTP 401", "(403)", "404").
fn has_code(lower: &str, code: &str) -> bool {
    lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|token| token == code)
}

/// Classifies an error message (curl codes, HTTP statuses, socket failures) into an advice key.
pub fn classify_error(message: &str) -> Advice {
    let lower = message.to_ascii_lowercase();
    if contains_any(
        &lower,
        &[
            "curl: (6)",
            "(6) could not resolve host",
            "could not resolve",
            "resolve host",
            "name or service not known",
            "nodename nor servname",
            "failed to lookup",
            "no address",
        ],
    ) {
        return Advice::Dns;
    }
    if contains_any(&lower, &["curl: (7)", "connection refused", "failed to connect", "couldn't connect"]) {
        return Advice::Refused;
    }
    if contains_any(&lower, &["curl: (28)", "timed out", "timeout"]) {
        return Advice::Timeout;
    }
    if contains_any(&lower, &["curl: (35)", "curl: (60)", "curl: (51)", "curl: (58)", "certificate", "ssl", "tls"]) {
        return Advice::Tls;
    }
    if has_code(&lower, "401")
        || has_code(&lower, "403")
        || contains_any(&lower, &["authentication", "unauthorized", "forbidden", "2fa", "auth failed", "invalid password"])
    {
        return Advice::Auth;
    }
    if has_code(&lower, "404") || lower.contains("not found") {
        return Advice::NotFound;
    }
    Advice::Other(message.trim().to_string())
}

/// Replaces every configured secret found in `text` with `***` (longest first, so overlapping secrets
/// cannot leave a fragment behind).
fn redact(text: &str, cfg: &WidgetConfig) -> String {
    let mut secrets: Vec<&str> = [cfg.password.as_deref(), cfg.token.as_deref(), cfg.api_key.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    secrets.sort_by_key(|s| Reverse(s.len()));
    let mut out = text.to_string();
    for secret in secrets {
        if out.contains(secret) {
            out = out.replace(secret, "***");
        }
    }
    out
}

fn sanitize_advice(advice: Advice, cfg: &WidgetConfig) -> Advice {
    match advice {
        Advice::Other(msg) => Advice::Other(redact(&msg, cfg)),
        other => other,
    }
}

/// Keeps the first specific advice; an `Other` can still be upgraded, and the first `Other` is kept
/// until something better arrives.
fn merge_advice(current: Option<Advice>, new: Advice) -> Option<Advice> {
    match current {
        None => Some(new),
        Some(Advice::Other(_)) => Some(new),
        Some(existing) => Some(existing),
    }
}

fn strip_tcp_scheme(raw: &str) -> &str {
    let s = raw.trim();
    if s.get(..6).is_some_and(|prefix| prefix.eq_ignore_ascii_case("tcp://")) {
        &s[6..]
    } else {
        s
    }
}

fn parse_port(text: &str) -> Option<u16> {
    let port: u16 = text.trim().parse().ok()?;
    (port != 0).then_some(port)
}

/// `host:port`, `[::1]:port` or `tcp://host:port` -> `(host, port)`.
fn parse_host_port(raw: &str) -> Option<(String, u16)> {
    let s = strip_tcp_scheme(raw);
    if s.is_empty() {
        return None;
    }
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        (host, after.strip_prefix(':')?)
    } else {
        let (host, port) = s.rsplit_once(':')?;
        if host.contains(':') {
            return None;
        }
        (host, port)
    };
    let host = host.trim();
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return None;
    }
    Some((host.to_string(), parse_port(port)?))
}

/// Extracts `(host, port)` from an http(s) URL (`http://host:port/path`), defaulting the port by scheme.
fn parse_url_host_port(raw: &str) -> Option<(String, u16)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (scheme, rest) = match s.split_once("://") {
        Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
        None => (String::new(), s),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map(|(_, host)| host).unwrap_or(authority);
    if authority.is_empty() {
        return None;
    }
    let default_port = if matches!(scheme.as_str(), "https" | "wss") { 443 } else { 80 };
    if let Some(after) = authority.strip_prefix('[') {
        let (host, tail) = after.split_once(']')?;
        let port = match tail.strip_prefix(':') {
            Some(port) => parse_port(port)?,
            None if tail.is_empty() => default_port,
            None => return None,
        };
        return (!host.is_empty()).then(|| (host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => {
            if host.is_empty() || host.contains(':') {
                return None;
            }
            Some((host.to_string(), parse_port(port)?))
        }
        None => Some((authority.to_string(), default_port)),
    }
}

fn port_from_json(value: &Value) -> Option<u16> {
    match value {
        Value::Number(n) => n.as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p != 0),
        Value::String(s) => parse_port(s),
        _ => None,
    }
}

enum Target {
    Skipped,
    Addr(String, u16),
    Bad(String),
}

fn tcp_target(cfg: &WidgetConfig, url: &str) -> Target {
    if let Some((host, port)) = parse_host_port(url) {
        return Target::Addr(host, port);
    }
    if let Some(port) = cfg.extra.get("port").and_then(port_from_json) {
        let host = if !url.is_empty() {
            strip_tcp_scheme(url)
        } else {
            cfg.extra.get("host").and_then(Value::as_str).map(str::trim).unwrap_or("")
        };
        if !host.is_empty() && !host.contains(':') && !host.contains('/') && !host.chars().any(char::is_whitespace) {
            return Target::Addr(host.to_string(), port);
        }
    }
    Target::Bad("bad tcp url (expected host:port)".to_string())
}

fn target(cfg: &WidgetConfig) -> Target {
    let kind = cfg.kind.trim().to_ascii_lowercase();
    let url = cfg.url.as_deref().map(str::trim).unwrap_or("");
    if kind == "docker" && url.starts_with("unix://") {
        return Target::Skipped;
    }
    if kind == "tcp" {
        return tcp_target(cfg, url);
    }
    match parse_url_host_port(url) {
        Some((host, port)) => Target::Addr(host, port),
        None => Target::Bad("bad url: no host".to_string()),
    }
}

enum Probe {
    Skipped,
    Pass,
    Fail(String, Advice),
}

fn probe(cfg: &WidgetConfig) -> Probe {
    let (host, port) = match target(cfg) {
        Target::Skipped => return Probe::Skipped,
        Target::Addr(host, port) => (host, port),
        Target::Bad(why) => return Probe::Fail(why.clone(), Advice::Other(why)),
    };
    let addrs = match (host.as_str(), port).to_socket_addrs() {
        Ok(it) => it.collect::<Vec<_>>(),
        Err(e) => return Probe::Fail(format!("resolve {host}: {e}"), Advice::Dns),
    };
    if addrs.is_empty() {
        return Probe::Fail(format!("resolve {host}: no address"), Advice::Dns);
    }
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut last: Option<io::Error> = None;
    for addr in addrs {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&addr, remaining) {
            Ok(stream) => {
                drop(stream);
                return Probe::Pass;
            }
            Err(e) => last = Some(e),
        }
    }
    let timeout_msg = format!("{host}:{port}: timeout ({} s)", CONNECT_TIMEOUT.as_secs());
    let (msg, advice) = match last {
        Some(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => (timeout_msg, Advice::Timeout),
        Some(e) if e.kind() == io::ErrorKind::ConnectionRefused => (format!("{host}:{port}: connection refused"), Advice::Refused),
        Some(e) => {
            let msg = format!("{host}:{port}: {e}");
            (msg.clone(), Advice::Other(msg))
        }
        None => (timeout_msg, Advice::Timeout),
    };
    Probe::Fail(msg, advice)
}

fn config_failure(steps: &mut Vec<Step>, detail: &str, cfg: &WidgetConfig) -> TestReport {
    steps.push(Step { label: "config".to_string(), outcome: Outcome::Fail(redact(detail, cfg)) });
    steps.push(Step { label: "dns+connect".to_string(), outcome: Outcome::Skipped });
    steps.push(Step { label: "réponse".to_string(), outcome: Outcome::Skipped });
    TestReport { steps: std::mem::take(steps), advice: None }
}

/// Tests one widget configuration: `config` builds the widget, `dns+connect` resolves and opens a TCP
/// connection to its host (4 s budget, skipped for unix sockets), and `réponse` runs `widget.fetch(http)`
/// once. Secrets configured on the widget are redacted from every reported message.
pub fn test_connection(cfg: &WidgetConfig, http: &dyn Http) -> TestReport {
    let mut steps = Vec::with_capacity(3);
    let mut advice: Option<Advice> = None;

    let config = Config { widgets: vec![cfg.clone()], ..Config::default() };
    let mut widget = match resolve_widgets(&config).into_iter().next().map(|slot| slot.outcome) {
        Some(Ok(widget)) => {
            steps.push(Step { label: "config".to_string(), outcome: Outcome::Pass });
            widget
        }
        Some(Err(state)) => return config_failure(&mut steps, &state.detail, cfg),
        None => return config_failure(&mut steps, "config error: no widget", cfg),
    };

    match probe(cfg) {
        Probe::Skipped => steps.push(Step { label: "dns+connect".to_string(), outcome: Outcome::Skipped }),
        Probe::Pass => steps.push(Step { label: "dns+connect".to_string(), outcome: Outcome::Pass }),
        Probe::Fail(msg, adv) => {
            advice = merge_advice(advice, sanitize_advice(adv, cfg));
            steps.push(Step { label: "dns+connect".to_string(), outcome: Outcome::Fail(redact(&msg, cfg)) });
        }
    }

    let state = widget.fetch(http);
    match state.health {
        Health::Ok => steps.push(Step { label: "réponse".to_string(), outcome: Outcome::Pass }),
        Health::Warn | Health::Down => {
            let raw = if !state.detail.trim().is_empty() {
                state.detail.trim()
            } else if !state.main.trim().is_empty() {
                state.main.trim()
            } else {
                "unreachable"
            };
            let msg = redact(raw, cfg);
            let adv = sanitize_advice(classify_error(&msg), cfg);
            advice = merge_advice(advice, adv);
            steps.push(Step { label: "réponse".to_string(), outcome: Outcome::Fail(msg) });
        }
    }

    TestReport { steps, advice }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Request, Response};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    fn config(kind: &str, name: &str, url: Option<&str>) -> WidgetConfig {
        WidgetConfig { kind: kind.into(), name: name.into(), url: url.map(str::to_string), ..WidgetConfig::default() }
    }

    fn step<'a>(report: &'a TestReport, label: &str) -> &'a Step {
        report.steps.iter().find(|s| s.label == label).unwrap_or_else(|| panic!("missing step {label}"))
    }

    #[test]
    fn classifies_curl_codes_and_http_statuses() {
        assert_eq!(classify_error("curl: (6) Could not resolve host: example.test"), Advice::Dns);
        assert_eq!(classify_error("curl: (7) Failed to connect to example.test port 80: Connection refused"), Advice::Refused);
        assert_eq!(classify_error("curl: (28) Operation timed out after 6000 milliseconds"), Advice::Timeout);
        for code in [35, 60, 51, 58] {
            assert_eq!(classify_error(&format!("curl: ({code}) SSL problem")), Advice::Tls, "code {code}");
        }
        assert_eq!(classify_error("HTTP 401"), Advice::Auth);
        assert_eq!(classify_error("stats: HTTP 403"), Advice::Auth);
        assert_eq!(classify_error("authentication failed"), Advice::Auth);
        assert_eq!(classify_error("HTTP 404"), Advice::NotFound);
        assert_eq!(classify_error("v5 API: HTTP 404"), Advice::NotFound);
        assert_eq!(classify_error("HTTP 500"), Advice::Other("HTTP 500".into()));
        assert_eq!(classify_error("  weird answer "), Advice::Other("weird answer".into()));
        // numeric tokens only: a port or column containing 401 is not an auth status
        assert_eq!(classify_error("connect to host:4013 failed"), Advice::Other("connect to host:4013 failed".into()));
    }

    #[test]
    fn invalid_config_fails_first_and_skips_the_rest() {
        let cfg = config("http", "No URL", None);
        let report = test_connection(&cfg, &Fake(vec![]));
        assert_eq!(report.steps.len(), 3);
        assert_eq!(report.steps[0].label, "config");
        match &report.steps[0].outcome {
            Outcome::Fail(msg) => assert!(msg.contains("missing url"), "{msg}"),
            other => panic!("config should fail: {other:?}"),
        }
        assert_eq!(report.steps[1].outcome, Outcome::Skipped);
        assert_eq!(report.steps[1].label, "dns+connect");
        assert_eq!(report.steps[2].outcome, Outcome::Skipped);
        assert_eq!(report.steps[2].label, "réponse");
        assert!(report.advice.is_none());

        let unknown = config("carrier_pigeon", "Bird", Some("http://host.test"));
        let report = test_connection(&unknown, &Fake(vec![]));
        assert!(matches!(&report.steps[0].outcome, Outcome::Fail(msg) if msg.contains("unknown type")));
    }

    /// Starts a loopback listener that accepts once in the background and returns its port.
    fn loopback_listener() -> (u16, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let handle = std::thread::spawn(move || {
            let _ = listener.accept();
        });
        (port, handle)
    }

    struct Counting {
        fake: Fake,
        calls: AtomicUsize,
        last: Mutex<Option<Request>>,
    }

    impl Counting {
        fn new(answers: Vec<(&'static str, u16, &'static str)>) -> Self {
            Self { fake: Fake(answers), calls: AtomicUsize::new(0), last: Mutex::new(None) }
        }
    }

    impl Http for Counting {
        fn send(&self, req: &Request) -> Result<Response, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last.lock().expect("lock") = Some(req.clone());
            self.fake.send(req)
        }
    }

    #[test]
    fn healthy_http_widget_passes_all_three_steps() {
        let (port, handle) = loopback_listener();
        let http = Counting::new(vec![("/health", 200, "ok")]);
        let cfg = config("http", "Router", Some(&format!("http://127.0.0.1:{port}/health")));
        let report = test_connection(&cfg, &http);
        handle.join().expect("accept thread");
        assert_eq!(
            report.steps.iter().map(|s| (s.label.as_str(), s.outcome.clone())).collect::<Vec<_>>(),
            vec![("config", Outcome::Pass), ("dns+connect", Outcome::Pass), ("réponse", Outcome::Pass),]
        );
        assert!(report.advice.is_none());
        assert_eq!(http.calls.load(Ordering::SeqCst), 1, "fetch runs exactly once");
        let req = http.last.lock().expect("lock").clone().expect("request seen");
        assert_eq!(req.url, format!("http://127.0.0.1:{port}/health"));
    }

    #[test]
    fn http_401_and_404_are_classified_from_the_response() {
        let (port, handle) = loopback_listener();
        let cfg = config("http", "Router", Some(&format!("http://127.0.0.1:{port}/private")));
        let report = test_connection(&cfg, &Fake(vec![("/private", 401, "")]));
        handle.join().expect("accept thread");
        assert_eq!(step(&report, "config").outcome, Outcome::Pass);
        assert_eq!(step(&report, "dns+connect").outcome, Outcome::Pass);
        assert_eq!(step(&report, "réponse").outcome, Outcome::Fail("HTTP 401".into()));
        assert_eq!(report.advice, Some(Advice::Auth));

        let (port, handle) = loopback_listener();
        let cfg = config("http", "Router", Some(&format!("http://127.0.0.1:{port}/missing")));
        let report = test_connection(&cfg, &Fake(vec![("/missing", 404, "")]));
        handle.join().expect("accept thread");
        assert_eq!(step(&report, "réponse").outcome, Outcome::Fail("HTTP 404".into()));
        assert_eq!(report.advice, Some(Advice::NotFound));
    }

    #[test]
    fn unix_socket_skips_tcp_and_classifies_fetch_errors() {
        let cfg = config("docker", "Socket", Some("unix:///tmp/example-docker.sock"));
        let report = test_connection(&cfg, &Fake(vec![("/containers/json?all=1", 200, "[]")]));
        assert_eq!(step(&report, "config").outcome, Outcome::Pass);
        assert_eq!(step(&report, "dns+connect").outcome, Outcome::Skipped);
        assert_eq!(step(&report, "réponse").outcome, Outcome::Pass);
        assert!(report.advice.is_none());

        let report = test_connection(&cfg, &Fake(vec![("/containers/json?all=1", 404, "")]));
        assert_eq!(step(&report, "réponse").outcome, Outcome::Fail("HTTP 404".into()));
        assert_eq!(report.advice, Some(Advice::NotFound));

        let report = test_connection(&cfg, &Fake(vec![("/containers/json?all=1", 500, "")]));
        assert_eq!(step(&report, "réponse").outcome, Outcome::Fail("HTTP 500".into()));
        assert_eq!(report.advice, Some(Advice::Other("HTTP 500".into())));

        struct CurlErr(&'static str);
        impl Http for CurlErr {
            fn send(&self, _req: &Request) -> Result<Response, String> {
                Err(self.0.to_string())
            }
        }
        let report = test_connection(&cfg, &CurlErr("curl: (35) SSL connect error"));
        assert_eq!(step(&report, "dns+connect").outcome, Outcome::Skipped);
        assert_eq!(step(&report, "réponse").outcome, Outcome::Fail("curl: (35) SSL connect error".into()));
        assert_eq!(report.advice, Some(Advice::Tls));
    }

    #[test]
    fn secrets_are_redacted_from_messages_and_advice() {
        let mut cfg = config("docker", "Socket", Some("unix:///tmp/example-docker.sock"));
        cfg.password = Some("p4ss-secret".into());
        cfg.token = Some("tok-secret".into());
        cfg.api_key = Some("key-secret".into());

        struct Leaky(&'static str);
        impl Http for Leaky {
            fn send(&self, _req: &Request) -> Result<Response, String> {
                Err(self.0.to_string())
            }
        }
        let leak = "curl: (28) timeout while sending p4ss-secret and tok-secret and key-secret";
        let report = test_connection(&cfg, &Leaky(leak));
        let msg = match &step(&report, "réponse").outcome {
            Outcome::Fail(msg) => msg.clone(),
            other => panic!("expected fail, got {other:?}"),
        };
        assert!(!msg.contains("p4ss-secret") && !msg.contains("tok-secret") && !msg.contains("key-secret"), "{msg}");
        assert!(msg.contains("***"), "{msg}");
        assert_eq!(report.advice, Some(Advice::Timeout));
        let advice = report.advice.unwrap();
        assert!(!format!("{advice:?}").contains("secret"));

        // Overlapping secrets: the longer one is removed first, no fragment remains.
        let mut cfg = config("docker", "Socket", Some("unix:///tmp/example-docker.sock"));
        cfg.password = Some("abc123".into());
        cfg.token = Some("abc".into());
        let report = test_connection(&cfg, &Leaky("curl: (7) refused abc123"));
        let msg = match &step(&report, "réponse").outcome {
            Outcome::Fail(msg) => msg.clone(),
            other => panic!("expected fail, got {other:?}"),
        };
        assert_eq!(msg, "curl: (7) refused ***");
        assert_eq!(report.advice, Some(Advice::Refused));

        // A config error does not leak a secret either.
        let mut bad = config("http", "Secret", None);
        bad.password = Some("hidden-value".into());
        let report = test_connection(&bad, &Fake(vec![]));
        assert!(!format!("{report:?}").contains("hidden-value"));
    }

    #[test]
    fn empty_secret_fields_do_not_redact_everything() {
        let mut cfg = config("docker", "Socket", Some("unix:///tmp/example-docker.sock"));
        cfg.password = Some("   ".into());
        cfg.token = None;
        struct ErrHttp;
        impl Http for ErrHttp {
            fn send(&self, _req: &Request) -> Result<Response, String> {
                Err("curl: (7) Failed to connect".into())
            }
        }
        let report = test_connection(&cfg, &ErrHttp);
        assert_eq!(step(&report, "réponse").outcome, Outcome::Fail("curl: (7) Failed to connect".into()));
        assert_eq!(report.advice, Some(Advice::Refused));
    }

    #[test]
    fn refused_loopback_port_is_classified_on_both_steps() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        let cfg = config("tcp", "SSH", Some(&format!("127.0.0.1:{port}")));
        let report = test_connection(&cfg, &Fake(vec![]));
        assert_eq!(step(&report, "config").outcome, Outcome::Pass);
        match &step(&report, "dns+connect").outcome {
            Outcome::Fail(msg) => assert!(msg.contains("refused"), "{msg}"),
            other => panic!("expected refused, got {other:?}"),
        }
        match &step(&report, "réponse").outcome {
            Outcome::Fail(msg) => assert!(!msg.is_empty()),
            other => panic!("tcp widget should fail on closed port: {other:?}"),
        }
        assert_eq!(report.advice, Some(Advice::Refused));
    }

    #[test]
    fn url_and_tcp_target_parsing() {
        assert_eq!(parse_url_host_port("http://router.test/status"), Some(("router.test".into(), 80)));
        assert_eq!(parse_url_host_port("https://nas.test:8443/api?x=1"), Some(("nas.test".into(), 8443)));
        assert_eq!(parse_url_host_port("http://user:pass@host.test/path"), Some(("host.test".into(), 80)));
        assert_eq!(parse_url_host_port("http://[::1]:9000/x"), Some(("::1".into(), 9000)));
        assert_eq!(parse_url_host_port("http://[::1]/x"), Some(("::1".into(), 80)));
        assert_eq!(parse_url_host_port("plain.test"), Some(("plain.test".into(), 80)));
        assert_eq!(parse_url_host_port(""), None);
        assert_eq!(parse_url_host_port("http:///nohost"), None);
        assert_eq!(parse_url_host_port("http://host.test:0"), None);

        assert_eq!(parse_host_port("127.0.0.1:2222"), Some(("127.0.0.1".into(), 2222)));
        assert_eq!(parse_host_port("tcp://nas.test:22"), Some(("nas.test".into(), 22)));
        assert_eq!(parse_host_port("[::1]:22"), Some(("::1".into(), 22)));
        assert_eq!(parse_host_port("host.test"), None);
        assert_eq!(parse_host_port("host.test:0"), None);

        let mut cfg = config("tcp", "SSH", Some("nas.test"));
        cfg.extra.insert("port".into(), Value::from(22));
        match target(&cfg) {
            Target::Addr(host, port) => assert_eq!((host.as_str(), port), ("nas.test", 22)),
            _ => panic!("expected host from extra port"),
        }

        let mut cfg = config("tcp", "SSH", None);
        cfg.extra.insert("host".into(), Value::from("nas.test"));
        cfg.extra.insert("port".into(), Value::from("2222"));
        match target(&cfg) {
            Target::Addr(host, port) => assert_eq!((host.as_str(), port), ("nas.test", 2222)),
            _ => panic!("expected host and port from extra"),
        }

        assert!(matches!(target(&config("docker", "D", Some("unix:///run/docker.sock"))), Target::Skipped));
        assert!(matches!(target(&config("docker", "D", Some("http://docker.test:2375/"))), Target::Addr(_, 2375)));
    }

    #[test]
    fn all_widget_kinds_extract_a_target_from_their_url() {
        let url = Some("https://service.test:8443/base");
        for kind in ["http", "pihole", "adguard", "docker", "uptime_kuma", "proxmox", "homeassistant", "truenas"] {
            match target(&config(kind, "S", url)) {
                Target::Addr(host, port) => assert_eq!((host.as_str(), port), ("service.test", 8443), "{kind}"),
                _ => panic!("{kind} should map to a host:port"),
            }
        }
    }
}
