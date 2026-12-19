//! `tls_cert` widget: days left before the TLS certificate of each host expires.
//!
//! No TLS stack here: the real source shells out to the external `openssl` binary through two
//! `Command`s chained by a pipe (never a shell): `openssl s_client -connect host:port -servername host`
//! with stdin on `/dev/null`, piped to `openssl x509 -noout -enddate`. The whole pipeline shares an
//! 8 s deadline (the processes are killed when it expires) and its output is capped at 64 KiB.
use crate::http::Http;
use crate::widget::{Health, Line, Widget, WidgetState};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Port used when a host entry names none.
pub const DEFAULT_PORT: u16 = 443;

const OPENSSL: &str = "openssl";
const TIMEOUT_S: u64 = 8;
const MAX_OUTPUT: usize = 64 * 1024;
const MAX_ERROR_CHARS: usize = 120;
const POLL: Duration = Duration::from_millis(10);
const SECS_PER_DAY: i64 = 86_400;

/// Where a certificate's `notAfter` line comes from. `host` is a bare hostname (no scheme or port).
pub trait CertSource {
    /// Return the `notAfter=...` line of the server certificate for `host:port`.
    fn not_after(&self, host: &str, port: u16) -> Result<String, String>;
}

/// Real source: the external `openssl` binary, two processes chained by a pipe, no shell.
pub struct OpenSsl;

impl CertSource for OpenSsl {
    fn not_after(&self, host: &str, port: u16) -> Result<String, String> {
        run_openssl(host, port)
    }
}

fn read_bounded<R: Read>(mut reader: R, overflow: Option<Arc<AtomicBool>>) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = reader.by_ref().take((MAX_OUTPUT as u64) + 1).read_to_end(&mut buf);
    if buf.len() > MAX_OUTPUT {
        if let Some(flag) = overflow {
            flag.store(true, Ordering::Relaxed);
        }
    }
    buf
}

fn join_reader(handle: Option<thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    handle.and_then(|h| h.join().ok()).unwrap_or_default()
}

fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("").to_string()
}

fn clip(text: &str, max: usize) -> String {
    let line = first_line(text);
    if line.chars().count() <= max {
        return line;
    }
    let mut out: String = line.chars().take(max.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn kill_and_wait(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn run_openssl(host: &str, port: u16) -> Result<String, String> {
    let address = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let mut s_client = Command::new(OPENSSL);
    s_client
        .arg("s_client")
        .args(["-connect", &address, "-servername", host])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut s_client = s_client.spawn().map_err(|e| format!("openssl s_client: {e}"))?;
    let s_client_stdout = match s_client.stdout.take() {
        Some(stdout) => stdout,
        None => {
            kill_and_wait(&mut s_client);
            return Err("openssl s_client: stdout not captured".into());
        }
    };
    let mut x509 = Command::new(OPENSSL);
    x509.args(["x509", "-noout", "-enddate"]).stdin(Stdio::from(s_client_stdout)).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut x509 = match x509.spawn() {
        Ok(child) => child,
        Err(e) => {
            kill_and_wait(&mut s_client);
            return Err(format!("openssl x509: {e}"));
        }
    };

    let overflow = Arc::new(AtomicBool::new(false));
    let flag_out = Arc::clone(&overflow);
    let flag_err = Arc::clone(&overflow);
    let flag_s_err = Arc::clone(&overflow);
    let out_reader = x509.stdout.take().map(|p| thread::spawn(move || read_bounded(p, Some(flag_out))));
    let err_reader = x509.stderr.take().map(|p| thread::spawn(move || read_bounded(p, Some(flag_err))));
    let s_client_err_reader = s_client.stderr.take().map(|p| thread::spawn(move || read_bounded(p, Some(flag_s_err))));

    let deadline = Instant::now() + Duration::from_secs(TIMEOUT_S);
    let mut x509_status = None;
    let mut timed_out = false;
    let mut too_large = false;
    let mut wait_error: Option<String> = None;
    loop {
        match x509.try_wait() {
            Ok(Some(status)) => {
                x509_status = Some(status);
                break;
            }
            Ok(None) => {}
            Err(e) => {
                wait_error = Some(format!("openssl x509: {e}"));
                kill_and_wait(&mut x509);
                kill_and_wait(&mut s_client);
                break;
            }
        }
        if overflow.load(Ordering::Relaxed) {
            too_large = true;
            kill_and_wait(&mut x509);
            kill_and_wait(&mut s_client);
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            kill_and_wait(&mut x509);
            kill_and_wait(&mut s_client);
            break;
        }
        thread::sleep(POLL);
    }
    if x509_status.is_some() && !matches!(s_client.try_wait(), Ok(Some(_))) {
        // x509 got its EOF and exited: do not wait up to 8 s for a lingering s_client.
        kill_and_wait(&mut s_client);
    }

    let stdout = join_reader(out_reader);
    let x509_err = join_reader(err_reader);
    let s_client_err = join_reader(s_client_err_reader);
    if let Some(err) = wait_error {
        return Err(err);
    }
    if too_large || stdout.len() > MAX_OUTPUT {
        return Err(format!("openssl: answer larger than {MAX_OUTPUT} bytes"));
    }
    if timed_out {
        return Err(format!("openssl: timed out after {TIMEOUT_S} s"));
    }

    let Some(status) = x509_status else { return Err("openssl: no exit status".into()) };
    let answer = String::from_utf8_lossy(&stdout).trim().to_string();
    if !status.success() || answer.is_empty() {
        let from_x509 = clip(&String::from_utf8_lossy(&x509_err), MAX_ERROR_CHARS);
        let from_s_client = clip(&String::from_utf8_lossy(&s_client_err), MAX_ERROR_CHARS);
        let fallback = if answer.is_empty() { "openssl: empty answer".to_string() } else { format!("openssl x509 exited with {status}") };
        let why = if !from_s_client.is_empty() {
            from_s_client
        } else if !from_x509.is_empty() {
            from_x509
        } else {
            fallback
        };
        return Err(why);
    }
    Ok(answer)
}

/// A parsed `notAfter=Mon DD HH:MM:SS YYYY GMT` date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Expiry {
    year: i32,
    month: u32,
    day: u32,
    /// Seconds since the Unix epoch (UTC).
    unix: i64,
}

fn month_number(token: &str) -> Option<u32> {
    let head = token.get(..3)?;
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    MONTHS.iter().position(|m| head.eq_ignore_ascii_case(m)).map(|i| i as u32 + 1)
}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (i64::from(month) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_not_after(raw: &str) -> Result<Expiry, String> {
    let line = raw.trim();
    let line = line.strip_prefix("notAfter=").unwrap_or(line).trim();
    let mut parts = line.split_whitespace();
    let month_tok = parts.next().ok_or_else(|| "missing month".to_string())?;
    let day_tok = parts.next().ok_or_else(|| "missing day".to_string())?;
    let time_tok = parts.next().ok_or_else(|| "missing time".to_string())?;
    let year_tok = parts.next().ok_or_else(|| "missing year".to_string())?;
    let tz_tok = parts.next().ok_or_else(|| "missing timezone".to_string())?;
    if parts.next().is_some() {
        return Err("trailing text".into());
    }
    let month = month_number(month_tok).ok_or_else(|| format!("bad month {month_tok:?}"))?;
    let day: u32 = day_tok.parse().map_err(|_| format!("bad day {day_tok:?}"))?;
    let year: i32 = year_tok.parse().map_err(|_| format!("bad year {year_tok:?}"))?;
    if year_tok.len() != 4 || !(1970..=9999).contains(&year) {
        return Err(format!("bad year {year_tok:?}"));
    }
    if day == 0 || day > days_in_month(year, month) {
        return Err(format!("bad day {day_tok:?}"));
    }
    let mut hms = time_tok.split(':');
    let hh: u32 = hms.next().and_then(|v| v.parse().ok()).ok_or_else(|| format!("bad time {time_tok:?}"))?;
    let mm: u32 = hms.next().and_then(|v| v.parse().ok()).ok_or_else(|| format!("bad time {time_tok:?}"))?;
    let ss: u32 = hms.next().and_then(|v| v.parse().ok()).ok_or_else(|| format!("bad time {time_tok:?}"))?;
    if hms.next().is_some() || hh > 23 || mm > 59 || ss > 60 {
        return Err(format!("bad time {time_tok:?}"));
    }
    if !tz_tok.eq_ignore_ascii_case("GMT") {
        return Err(format!("bad timezone {tz_tok:?}"));
    }
    let unix = days_from_civil(i64::from(year), month, day) * SECS_PER_DAY + i64::from(hh * 3600 + mm * 60 + ss);
    Ok(Expiry { year, month, day, unix })
}

fn parse_port(port: &str) -> Result<u16, String> {
    if port.is_empty() {
        return Err("empty port".into());
    }
    let port: u16 = port.parse().map_err(|_| format!("bad port {port:?}"))?;
    if port == 0 {
        return Err("bad port 0".into());
    }
    Ok(port)
}

fn strip_https(s: &str) -> Result<&str, String> {
    if let Some(head) = s.get(..8) {
        if head.eq_ignore_ascii_case("https://") {
            return Ok(&s[8..]);
        }
    }
    if s.contains("://") {
        return Err("only https:// URLs are accepted".into());
    }
    Ok(s)
}

fn validate_host(host: &str) -> Result<(), String> {
    if host.is_empty() || host.starts_with('-') {
        return Err("bad host".into());
    }
    if host.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '[' | ']' | '/' | '?' | '#' | '@')) {
        return Err("bad host".into());
    }
    Ok(())
}

struct Target {
    /// Bare hostname (no brackets) passed to `-servername`.
    host: String,
    port: u16,
    /// How the host is shown in lines: `host`, `host:port` or `[host]:port`.
    label: String,
}

fn parse_target(raw: &str) -> Result<Target, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty host".into());
    }
    let rest = strip_https(trimmed)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("missing host".into());
    }
    let (host, port, bracketed) = if let Some(after) = authority.strip_prefix('[') {
        let (host, tail) = after.split_once(']').ok_or_else(|| "unclosed '[' in host".to_string())?;
        if host.is_empty() {
            return Err("empty host".into());
        }
        let port = if tail.is_empty() {
            DEFAULT_PORT
        } else if let Some(p) = tail.strip_prefix(':') {
            parse_port(p)?
        } else {
            return Err("unexpected text after ']'".into());
        };
        (host.to_string(), port, true)
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, parse_port(port)?),
            None => (authority, DEFAULT_PORT),
        };
        (host.to_string(), port, false)
    };
    validate_host(&host)?;
    let shown = if bracketed { format!("[{host}]") } else { host.clone() };
    let label = if port == DEFAULT_PORT { shown } else { format!("{shown}:{port}") };
    Ok(Target { host, port, label })
}

/// TLS certificate expiry tile. Each entry of `hosts` is `host`, `host:port` or
/// `https://host[:port]/...`; the port defaults to 443.
pub struct TlsCert {
    pub name: String,
    pub hosts: Vec<String>,
    /// Days left at or above which the certificate is Ok.
    pub warn_days: u32,
    /// Days left under which the certificate is Down.
    pub down_days: u32,
}

impl Default for TlsCert {
    fn default() -> Self {
        Self { name: String::new(), hosts: Vec::new(), warn_days: 21, down_days: 7 }
    }
}

impl TlsCert {
    pub fn new<I, S>(name: impl Into<String>, hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self { name: name.into(), hosts: hosts.into_iter().map(Into::into).collect(), ..Self::default() }
    }

    /// Poll every host through `source` at the injected time `now` (tests use a fake source and clock).
    pub fn fetch_at(&self, source: &dyn CertSource, now: SystemTime) -> WidgetState {
        if self.hosts.is_empty() {
            return WidgetState::down("no hosts");
        }
        let now_unix = unix_seconds(now);
        let rows: Vec<Row> = self.hosts.iter().map(|raw| evaluate(source, raw, now_unix, self.warn_days, self.down_days)).collect();
        let failure = rows.iter().find_map(|row| match &row.outcome {
            Outcome::Failed { reason } => Some((row.label.clone(), reason.clone())),
            Outcome::Cert { .. } => None,
        });
        let lines: Vec<Line> = rows.iter().map(|row| row.line.clone()).collect();
        if let Some((label, reason)) = failure {
            return WidgetState { health: Health::Down, main: "down".into(), detail: format!("{label}: {reason}"), lines };
        }
        let worst = rows
            .iter()
            .filter_map(|row| match &row.outcome {
                Outcome::Cert { days, expired, date, unix, health } => Some((*days, *expired, date.as_str(), *unix, *health)),
                Outcome::Failed { .. } => None,
            })
            .min_by_key(|(_, _, _, unix, _)| *unix);
        let Some((days, expired, date, _unix, health)) = worst else {
            return WidgetState::down("no hosts");
        };
        let main = if expired { "expired".to_string() } else { format!("{days} days") };
        WidgetState { health, main, detail: format!("expires {date}"), lines }
    }
}

impl Widget for TlsCert {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, _http: &dyn Http) -> WidgetState {
        self.fetch_at(&OpenSsl, SystemTime::now())
    }
}

enum Outcome {
    Cert { days: i64, expired: bool, date: String, unix: i64, health: Health },
    Failed { reason: String },
}

struct Row {
    label: String,
    line: Line,
    outcome: Outcome,
}

fn failed_row(label: String, reason: String) -> Row {
    let text = format!("{label} · {reason}");
    Row { label, line: Line { text, health: Health::Down }, outcome: Outcome::Failed { reason } }
}

fn clean_error(text: &str, fallback: &str) -> String {
    let clipped = clip(text, MAX_ERROR_CHARS);
    if clipped.is_empty() {
        fallback.to_string()
    } else {
        clipped
    }
}

fn unix_seconds(now: SystemTime) -> i64 {
    match now.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs().min(i64::MAX as u64) as i64,
        Err(e) => {
            let d = e.duration();
            -(d.as_secs().min(i64::MAX as u64) as i64) - i64::from(d.subsec_nanos() > 0)
        }
    }
}

fn evaluate(source: &dyn CertSource, raw: &str, now_unix: i64, warn_days: u32, down_days: u32) -> Row {
    let target = match parse_target(raw) {
        Ok(t) => t,
        Err(e) => {
            let trimmed = raw.trim();
            let label = if trimmed.is_empty() { "?".to_string() } else { trimmed.to_string() };
            return failed_row(label, format!("bad host: {}", clean_error(&e, "invalid")));
        }
    };
    let label = target.label.clone();
    let text = match source.not_after(&target.host, target.port) {
        Ok(t) => t,
        Err(e) => return failed_row(label, format!("unreachable: {}", clean_error(&e, "no answer"))),
    };
    let expiry = match parse_not_after(&text) {
        Ok(x) => x,
        Err(e) => return failed_row(label, format!("bad certificate: {}", clean_error(&e, "bad notAfter"))),
    };
    let date = format!("{:04}-{:02}-{:02}", expiry.year, expiry.month, expiry.day);
    let diff = expiry.unix.saturating_sub(now_unix);
    let (days, expired, health) = if diff <= 0 {
        (0, true, Health::Down)
    } else {
        let days = diff / SECS_PER_DAY;
        let health = if days < i64::from(down_days) {
            Health::Down
        } else if days < i64::from(warn_days) {
            Health::Warn
        } else {
            Health::Ok
        };
        (days, false, health)
    };
    let line_text =
        if expired { format!("{label} · expired · expires {date}") } else { format!("{label} · {days} days · expires {date}") };
    Row { label, line: Line { text: line_text, health }, outcome: Outcome::Cert { days, expired, date, unix: expiry.unix, health } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Fake;
    use std::sync::Mutex;

    const CERT: &str = "notAfter=Mar  1 12:00:00 2027 GMT";
    /// Epoch seconds of 2027-03-01 12:00:00 UTC.
    const CERT_UNIX: i64 = 1_803_902_400;
    const DATE: &str = "2027-03-01";
    const DAY: i64 = 86_400;

    type Answer = ((String, u16), Result<String, String>);
    type AnswerSpec<'a> = ((&'a str, u16), Result<&'a str, &'a str>);

    #[derive(Default)]
    struct FakeSource {
        answers: Vec<Answer>,
        seen: Mutex<Vec<(String, u16)>>,
    }

    impl FakeSource {
        fn new(answers: Vec<AnswerSpec<'_>>) -> Self {
            let answers = answers
                .into_iter()
                .map(|((host, port), answer)| ((host.to_string(), port), answer.map(str::to_string).map_err(str::to_string)))
                .collect();
            Self { answers, seen: Mutex::new(Vec::new()) }
        }

        fn seen(&self) -> Vec<(String, u16)> {
            self.seen.lock().expect("fake source lock").clone()
        }
    }

    impl CertSource for FakeSource {
        fn not_after(&self, host: &str, port: u16) -> Result<String, String> {
            self.seen.lock().expect("fake source lock").push((host.to_string(), port));
            match self.answers.iter().find(|((h, p), _)| h == host && *p == port) {
                Some((_, answer)) => answer.clone(),
                None => Err("no fake answer".to_string()),
            }
        }
    }

    fn at(unix: i64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(u64::try_from(unix).expect("positive test clock"))
    }

    fn widget(hosts: &[&str]) -> TlsCert {
        TlsCert { name: "certs".into(), hosts: hosts.iter().map(|h| (*h).to_string()).collect(), ..Default::default() }
    }

    fn cert_source(host: &str) -> FakeSource {
        FakeSource::new(vec![((host, 443), Ok(CERT))])
    }

    #[test]
    fn parses_not_after_and_civil_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 1, 1), 10_957);
        assert_eq!(days_from_civil(2024, 2, 29), 19_782);
        assert_eq!(days_from_civil(2027, 3, 1), 20_878);

        let e = parse_not_after("notAfter=Mar  1 12:00:00 2027 GMT\n").expect("valid line");
        assert_eq!((e.year, e.month, e.day, e.unix), (2027, 3, 1, CERT_UNIX));
        let e = parse_not_after("Mar 01 12:00:00 2027 GMT").expect("valid without prefix");
        assert_eq!(e.unix, CERT_UNIX);
        let e = parse_not_after("notAfter=Feb 29 00:00:00 2024 GMT").expect("leap day");
        assert_eq!((e.year, e.month, e.day, e.unix), (2024, 2, 29, 1_709_164_800));
    }

    #[test]
    fn rejects_malformed_dates() {
        for bad in [
            "",
            "notAfter=",
            "notAfter=Mar  1 12:00:00 2027",
            "notAfter=Mar  1 12:00:00 2027 UTC",
            "notAfter=Foo  1 12:00:00 2027 GMT",
            "notAfter=Mar 32 12:00:00 2027 GMT",
            "notAfter=Feb 29 12:00:00 2027 GMT",
            "notAfter=Mar  1 24:00:00 2027 GMT",
            "notAfter=Mar  1 12:60:00 2027 GMT",
            "notAfter=Mar  1 12:00 2027 GMT",
            "notAfter=Mar  1 12:00:00 27 GMT",
            "notAfter=Mar  1 12:00:00 2027 GMT extra",
            "notAfter=Mar  1 12:00:00 1969 GMT",
            "notAfter=whatever",
        ] {
            assert!(parse_not_after(bad).is_err(), "{bad:?} should be rejected");
        }
        assert!(parse_not_after("notAfter=Feb 29 12:00:00 2024 GMT").is_ok());
        assert!(parse_not_after("notAfter=Mar 1 12:00:00 2027 GMT").is_ok());
    }

    #[test]
    fn parses_hosts_ports_and_https_urls() {
        let t = parse_target("alpha.test").expect("host");
        assert_eq!((t.host.as_str(), t.port, t.label.as_str()), ("alpha.test", 443, "alpha.test"));
        let t = parse_target("  alpha.test:8443  ").expect("host:port");
        assert_eq!((t.host.as_str(), t.port, t.label.as_str()), ("alpha.test", 8443, "alpha.test:8443"));
        let t = parse_target("https://beta.test/some/path?x=1").expect("url");
        assert_eq!((t.host.as_str(), t.port, t.label.as_str()), ("beta.test", 443, "beta.test"));
        let t = parse_target("https://beta.test:9443/path#frag").expect("url with port");
        assert_eq!((t.host.as_str(), t.port, t.label.as_str()), ("beta.test", 9443, "beta.test:9443"));
        let t = parse_target("HTTPS://gamma.test/").expect("scheme is case-insensitive");
        assert_eq!((t.host.as_str(), t.port, t.label.as_str()), ("gamma.test", 443, "gamma.test"));
        let t = parse_target("delta.test:443").expect("explicit default port");
        assert_eq!((t.host.as_str(), t.port, t.label.as_str()), ("delta.test", 443, "delta.test"));
        // Documentation-only IPv6 range, never a real address.
        let t = parse_target("[2001:db8::10]:8443").expect("bracketed host");
        assert_eq!((t.host.as_str(), t.port, t.label.as_str()), ("2001:db8::10", 8443, "[2001:db8::10]:8443"));
    }

    #[test]
    fn rejects_bad_hosts() {
        for bad in [
            "",
            "   ",
            "http://alpha.test",
            "ftp://alpha.test",
            "alpha.test:0",
            "alpha.test:70000",
            "alpha.test:",
            ":443",
            "https://",
            "alpha.test:1:2",
            "bad host",
            "-alpha.test",
            "[2001:db8::10",
            "[]:443",
        ] {
            assert!(parse_target(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn single_host_health_thresholds_and_tile() {
        let host = "alpha.test";
        let src = cert_source(host);
        let w = widget(&[host]);

        let st = w.fetch_at(&src, at(CERT_UNIX - 30 * DAY));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "30 days");
        assert_eq!(st.detail, "expires 2027-03-01");
        assert_eq!(st.lines.len(), 1);
        assert_eq!(st.lines[0].health, Health::Ok);
        assert!(st.lines[0].text.contains(host));
        assert!(st.lines[0].text.contains("30 days"));
        assert!(st.lines[0].text.contains(DATE));

        // Exactly 21 days: Ok boundary.
        let st = w.fetch_at(&src, at(CERT_UNIX - 21 * DAY));
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "21 days");

        // 20 days 23 h 59 min left: Warn.
        let st = w.fetch_at(&src, at(CERT_UNIX - (20 * DAY + 23 * 3600 + 59 * 60)));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "20 days");
        assert_eq!(st.lines[0].health, Health::Warn);

        // Exactly 7 days: still Warn (Down is strictly under down_days).
        let st = w.fetch_at(&src, at(CERT_UNIX - 7 * DAY));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "7 days");

        // 6 days 23 h left: Down.
        let st = w.fetch_at(&src, at(CERT_UNIX - (6 * DAY + 23 * 3600)));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "6 days");
        assert_eq!(st.lines[0].health, Health::Down);

        // 1 second before expiry: 0 whole days and Down.
        let st = w.fetch_at(&src, at(CERT_UNIX - 1));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "0 days");

        // At the exact expiry time and after: expired.
        for now in [CERT_UNIX, CERT_UNIX + 5 * DAY] {
            let st = w.fetch_at(&src, at(now));
            assert_eq!(st.health, Health::Down);
            assert_eq!(st.main, "expired");
            assert_eq!(st.detail, "expires 2027-03-01");
            assert_eq!(st.lines[0].health, Health::Down);
            assert!(st.lines[0].text.contains("expired"));
        }
        assert_eq!(src.seen(), vec![(host.to_string(), 443); 8]);
    }

    #[test]
    fn custom_thresholds_are_respected() {
        let src = cert_source("alpha.test");
        let w = TlsCert { warn_days: 10, down_days: 3, ..widget(&["alpha.test"]) };
        let st = w.fetch_at(&src, at(CERT_UNIX - 10 * DAY));
        assert_eq!((st.health, st.main.as_str()), (Health::Ok, "10 days"));
        let st = w.fetch_at(&src, at(CERT_UNIX - 9 * DAY));
        assert_eq!((st.health, st.main.as_str()), (Health::Warn, "9 days"));
        let st = w.fetch_at(&src, at(CERT_UNIX - 3 * DAY));
        assert_eq!((st.health, st.main.as_str()), (Health::Warn, "3 days"));
        let st = w.fetch_at(&src, at(CERT_UNIX - 2 * DAY));
        assert_eq!((st.health, st.main.as_str()), (Health::Down, "2 days"));
        let defaults = TlsCert::default();
        assert_eq!((defaults.warn_days, defaults.down_days), (21, 7));
    }

    #[test]
    fn constructor_sets_defaults() {
        let w = TlsCert::new("certs", ["alpha.test", "beta.test"]);
        assert_eq!(w.name, "certs");
        assert_eq!(w.hosts.iter().map(String::as_str).collect::<Vec<_>>(), ["alpha.test", "beta.test"]);
        assert_eq!((w.warn_days, w.down_days), (21, 7));
    }

    #[test]
    fn multiple_hosts_one_line_each_and_tile_is_the_earliest_expiry() {
        let later = "later.test";
        let sooner = "sooner.test";
        let far = "far.test";
        let src = FakeSource::new(vec![
            ((later, 443), Ok("notAfter=Jun  1 12:00:00 2027 GMT")),
            ((sooner, 8443), Ok("notAfter=Mar  8 12:00:00 2027 GMT")),
            ((far, 443), Ok("notAfter=Sep  1 12:00:00 2027 GMT")),
        ]);
        let w = widget(&["https://later.test/status", "https://sooner.test:8443/path", "far.test"]);
        let st = w.fetch_at(&src, at(CERT_UNIX));
        // 2027-03-08 12:00 UTC is exactly 7 days after the injected clock: Warn, the others are far.
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "7 days");
        assert_eq!(st.detail, "expires 2027-03-08");
        assert_eq!(st.lines.len(), 3);
        assert_eq!(st.lines[0].health, Health::Ok);
        assert!(st.lines[0].text.starts_with("later.test"));
        assert_eq!(st.lines[1].health, Health::Warn);
        assert!(st.lines[1].text.starts_with("sooner.test:8443"));
        assert!(st.lines[1].text.contains("7 days"));
        assert_eq!(st.lines[2].health, Health::Ok);
        assert!(st.lines[2].text.starts_with("far.test"));
        let seen = src.seen();
        assert_eq!(seen, vec![(later.to_string(), 443), (sooner.to_string(), 8443), (far.to_string(), 443)]);
    }

    #[test]
    fn worst_host_wins_even_when_listed_last() {
        let a = "a.test";
        let b = "b.test";
        let c = "c.test";
        let src = FakeSource::new(vec![
            ((a, 443), Ok("notAfter=Jun  1 12:00:00 2027 GMT")),
            ((b, 443), Ok("notAfter=Mar  5 12:00:00 2027 GMT")),
            ((c, 443), Ok("notAfter=Mar 10 12:00:00 2027 GMT")),
        ]);
        let w = widget(&[a, b, c]);
        let st = w.fetch_at(&src, at(CERT_UNIX));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "4 days");
        assert_eq!(st.detail, "expires 2027-03-05");
        assert_eq!(st.lines.len(), 3);
        assert_eq!(st.lines[0].health, Health::Ok);
        assert_eq!(st.lines[1].health, Health::Down);
        assert_eq!(st.lines[2].health, Health::Warn);
    }

    #[test]
    fn expired_host_is_down_and_is_the_worst() {
        let src = FakeSource::new(vec![
            (("future.test", 443), Ok("notAfter=Jun  1 12:00:00 2027 GMT")),
            (("old.test", 443), Ok("notAfter=Jan  1 12:00:00 2027 GMT")),
        ]);
        let w = widget(&["future.test", "old.test"]);
        let st = w.fetch_at(&src, at(CERT_UNIX));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "expired");
        assert_eq!(st.detail, "expires 2027-01-01");
        assert_eq!(st.lines.len(), 2);
        assert_eq!(st.lines[0].health, Health::Ok);
        assert_eq!(st.lines[1].health, Health::Down);
        assert!(st.lines[1].text.contains("expired"));
    }

    #[test]
    fn unreachable_or_garbled_answers_are_down() {
        let down = "down.test";
        let bad = "garbled.test";
        let ok = "ok.test";
        let src = FakeSource::new(vec![
            ((down, 443), Err("connect: Connection refused")),
            ((bad, 443), Ok("whatever")),
            ((ok, 443), Ok("notAfter=Jun  1 12:00:00 2027 GMT")),
        ]);

        let w = widget(&[ok, down]);
        let st = w.fetch_at(&src, at(CERT_UNIX));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert!(st.detail.starts_with(&format!("{down}: ")), "{}", st.detail);
        assert!(st.detail.contains("unreachable") && st.detail.contains("Connection refused"), "{}", st.detail);
        assert_eq!(st.lines.len(), 2);
        assert_eq!(st.lines[0].health, Health::Ok);
        assert_eq!(st.lines[1].health, Health::Down);
        assert!(st.lines[1].text.starts_with(down) && st.lines[1].text.contains("Connection refused"));

        let w = widget(&[bad]);
        let st = w.fetch_at(&src, at(CERT_UNIX));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert!(st.detail.contains("bad certificate"), "{}", st.detail);
        assert!(st.lines[0].text.contains("bad certificate"));

        // A malformed host entry never reaches the source.
        let before = src.seen().len();
        let w = widget(&["alpha.test:0"]);
        let st = w.fetch_at(&src, at(CERT_UNIX));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert!(st.detail.starts_with("alpha.test:0: "), "{}", st.detail);
        assert!(st.detail.contains("bad port 0"), "{}", st.detail);
        assert_eq!(src.seen().len(), before);
    }

    #[test]
    fn empty_hosts_is_down_without_calling_source_or_http() {
        let src = FakeSource::default();
        let w = widget(&[]);
        let st = w.fetch_at(&src, at(CERT_UNIX));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert_eq!(st.detail, "no hosts");
        assert!(st.lines.is_empty());
        assert!(src.seen().is_empty());

        // Widget::fetch ignores the HTTP client and never touches it (nor openssl when there is no host).
        let mut w = TlsCert { name: "certs".into(), ..Default::default() };
        let st = w.fetch(&Fake(vec![("/anything", 200, "should not be read")]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
        assert_eq!(st.detail, "no hosts");
        assert_eq!(w.name(), "certs");
    }
}
