//! `http` widget: response time and status of any URL, or one extracted JSON value
//! (`json_path`), with optional status check, body checks and numeric thresholds.
use crate::http::{Http, Request, Response};
use crate::widget::{Health, Line, Widget, WidgetState};
use serde_json::Value;
use std::time::Instant;

const MAIN_VALUE_MAX: usize = 24;
const JSON_CLIP_MAX: usize = 60;

/// One step of a `json_path` (`data.items.0.temp` or `a.b[2].c`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSeg {
    Key(String),
    Index(usize),
}

/// Parse a `json_path`: dot-separated keys, numeric segments address array elements as
/// well (`items.0`), and bracketed indices (`b[2]`). Empty keys, empty indices, a trailing
/// dot or an unclosed bracket are rejected with a short reason.
pub fn parse_json_path(raw: &str) -> Result<Vec<PathSeg>, String> {
    let path = raw.trim();
    if path.is_empty() {
        return Err("empty path".into());
    }
    let chars: Vec<char> = path.chars().collect();
    let mut segs = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '.' => {
                if segs.is_empty() {
                    return Err("empty key before '.'".into());
                }
                i += 1;
                if i >= chars.len() {
                    return Err("trailing '.'".into());
                }
                if chars[i] == '.' || chars[i] == '[' || chars[i] == ']' {
                    return Err("empty key".into());
                }
                let start = i;
                while i < chars.len() && chars[i] != '.' && chars[i] != '[' && chars[i] != ']' {
                    i += 1;
                }
                let key: String = chars[start..i].iter().collect();
                if key.trim().is_empty() {
                    return Err("empty key".into());
                }
                segs.push(PathSeg::Key(key));
            }
            '[' => {
                i += 1;
                let start = i;
                while i < chars.len() && chars[i] != ']' {
                    i += 1;
                }
                if i >= chars.len() {
                    return Err("unclosed '['".into());
                }
                let inside: String = chars[start..i].iter().collect();
                if inside.is_empty() || !inside.chars().all(|c| c.is_ascii_digit()) {
                    return Err(format!("bad array index \"{inside}\" (expected digits)"));
                }
                let index: usize = inside.parse().map_err(|_| format!("bad array index \"{inside}\""))?;
                segs.push(PathSeg::Index(index));
                i += 1;
                if i < chars.len() && chars[i] != '.' && chars[i] != '[' {
                    return Err("expected '.' or '[' after ']'".into());
                }
            }
            ']' => return Err("unexpected ']'".into()),
            _ => {
                if !segs.is_empty() {
                    return Err("expected '.' or '[' between segments".into());
                }
                let start = i;
                while i < chars.len() && chars[i] != '.' && chars[i] != '[' && chars[i] != ']' {
                    i += 1;
                }
                if i < chars.len() && chars[i] == ']' {
                    return Err("unexpected ']'".into());
                }
                let key: String = chars[start..i].iter().collect();
                if key.trim().is_empty() {
                    return Err("empty key".into());
                }
                segs.push(PathSeg::Key(key));
            }
        }
    }
    if segs.is_empty() {
        return Err("empty path".into());
    }
    Ok(segs)
}

fn resolve_path<'a>(root: &'a Value, segs: &[PathSeg], raw: &str) -> Result<&'a Value, String> {
    let mut current = root;
    for seg in segs {
        match seg {
            PathSeg::Key(key) => match current {
                Value::Object(map) => {
                    current = map.get(key).ok_or_else(|| format!("path \"{raw}\": key \"{key}\" not found"))?;
                }
                Value::Array(items) => {
                    let index: usize = key.parse().map_err(|_| format!("path \"{raw}\": expected object before \"{key}\", found array"))?;
                    current = items.get(index).ok_or_else(|| format!("path \"{raw}\": index {index} out of range"))?;
                }
                _ => return Err(format!("path \"{raw}\": cannot read key \"{key}\" on a scalar value")),
            },
            PathSeg::Index(index) => match current {
                Value::Array(items) => {
                    current = items.get(*index).ok_or_else(|| format!("path \"{raw}\": index {index} out of range"))?;
                }
                _ => return Err(format!("path \"{raw}\": expected array at [{index}]")),
            },
        }
    }
    Ok(current)
}

fn format_f64(value: f64) -> String {
    if value == 0.0 {
        "0".to_string()
    } else {
        format!("{value}")
    }
}

fn format_number(number: &serde_json::Number) -> String {
    if let Some(i) = number.as_i64() {
        return i.to_string();
    }
    if let Some(u) = number.as_u64() {
        return u.to_string();
    }
    match number.as_f64() {
        Some(f) => format_f64(f),
        None => number.to_string(),
    }
}

fn clip_text(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn clip_json(value: &Value) -> String {
    clip_text(&value.to_string(), JSON_CLIP_MAX)
}

fn format_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => format_number(n),
        Value::String(s) => clip_text(s, MAIN_VALUE_MAX),
        _ => clip_text(&value.to_string(), MAIN_VALUE_MAX),
    }
}

fn worst(a: Health, b: Health) -> Health {
    match (a, b) {
        (Health::Down, _) | (_, Health::Down) => Health::Down,
        (Health::Warn, _) | (_, Health::Warn) => Health::Warn,
        _ => Health::Ok,
    }
}

/// `http` widget. Without `json_path` it reports the response time and HTTP code; with
/// `json_path` it extracts one JSON value for the tile and reports time/code in the detail.
pub struct HttpCheck {
    pub name: String,
    pub url: String,
    pub json_path: Option<String>,
    pub label: Option<String>,
    pub unit: Option<String>,
    pub expect_status: Option<u16>,
    pub method: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    pub warn_above: Option<f64>,
    pub warn_below: Option<f64>,
    pub down_above: Option<f64>,
    pub down_below: Option<f64>,
    pub contains: Option<String>,
    pub match_json: Option<Value>,
}

impl Default for HttpCheck {
    fn default() -> Self {
        Self {
            name: String::new(),
            url: String::new(),
            json_path: None,
            label: None,
            unit: None,
            expect_status: None,
            method: "GET",
            headers: Vec::new(),
            body: None,
            warn_above: None,
            warn_below: None,
            down_above: None,
            down_below: None,
            contains: None,
            match_json: None,
        }
    }
}

impl HttpCheck {
    fn fetch_plain(&self, response: &Response, ms: u128) -> WidgetState {
        let mut lines = Vec::new();
        if let Some(needle) = &self.contains {
            if !response.body.contains(needle.as_str()) {
                lines.push(Line { text: format!("contains: \"{needle}\" not found in body"), health: Health::Warn });
            }
        }
        if let Some(expected) = &self.match_json {
            match serde_json::from_str::<Value>(&response.body) {
                Ok(actual) => {
                    if &actual != expected {
                        lines.push(Line {
                            text: format!("match_json: expected {}, got {}", clip_json(expected), clip_json(&actual)),
                            health: Health::Warn,
                        });
                    }
                }
                Err(e) => lines.push(Line { text: format!("match_json: invalid JSON: {e}"), health: Health::Warn }),
            }
        }
        let health = lines.iter().fold(Health::Ok, |acc, line| worst(acc, line.health));
        WidgetState { health, main: format!("{ms} ms"), detail: format!("HTTP {}", response.status), lines }
    }

    fn fetch_json(&self, path: &str, response: &Response, ms: u128) -> WidgetState {
        let root: Value = match serde_json::from_str(&response.body) {
            Ok(value) => value,
            Err(e) => {
                return WidgetState {
                    health: Health::Warn,
                    main: "bad JSON".into(),
                    detail: format!("invalid JSON: {e}"),
                    lines: Vec::new(),
                };
            }
        };
        let segs = match parse_json_path(path) {
            Ok(segs) => segs,
            Err(why) => {
                return WidgetState {
                    health: Health::Warn,
                    main: "bad path".into(),
                    detail: format!("bad json_path \"{path}\": {why}"),
                    lines: Vec::new(),
                };
            }
        };
        let value = match resolve_path(&root, &segs, path) {
            Ok(value) => value,
            Err(why) => {
                return WidgetState { health: Health::Warn, main: "path error".into(), detail: why, lines: Vec::new() };
            }
        };

        let shown = format_value(value);
        let unit = self.unit.as_deref().unwrap_or("");
        let main = match self.label.as_deref() {
            Some(label) if !label.is_empty() => format!("{label} {shown}{unit}"),
            _ => format!("{shown}{unit}"),
        };

        let mut lines = Vec::new();
        if let Some(needle) = &self.contains {
            if !response.body.contains(needle.as_str()) {
                lines.push(Line { text: format!("contains: \"{needle}\" not found in body"), health: Health::Warn });
            }
        }
        if let Some(expected) = &self.match_json {
            if expected != value {
                lines.push(Line {
                    text: format!("match_json: expected {}, got {}", clip_json(expected), clip_json(value)),
                    health: Health::Warn,
                });
            }
        }

        let has_thresholds =
            self.warn_above.is_some() || self.warn_below.is_some() || self.down_above.is_some() || self.down_below.is_some();
        if has_thresholds {
            match value.as_f64() {
                Some(number) => {
                    if let Some(limit) = self.warn_above {
                        if number > limit {
                            lines.push(Line { text: format!("warn_above: {shown} > {}", format_f64(limit)), health: Health::Warn });
                        }
                    }
                    if let Some(limit) = self.warn_below {
                        if number < limit {
                            lines.push(Line { text: format!("warn_below: {shown} < {}", format_f64(limit)), health: Health::Warn });
                        }
                    }
                    if let Some(limit) = self.down_above {
                        if number > limit {
                            lines.push(Line { text: format!("down_above: {shown} > {}", format_f64(limit)), health: Health::Down });
                        }
                    }
                    if let Some(limit) = self.down_below {
                        if number < limit {
                            lines.push(Line { text: format!("down_below: {shown} < {}", format_f64(limit)), health: Health::Down });
                        }
                    }
                }
                None => lines.push(Line { text: "thresholds: value is not a number".into(), health: Health::Warn }),
            }
        }

        let health = lines.iter().fold(Health::Ok, |acc, line| worst(acc, line.health));
        WidgetState { health, main, detail: format!("{ms} ms · HTTP {}", response.status), lines }
    }
}

impl Widget for HttpCheck {
    fn name(&self) -> &str {
        &self.name
    }

    fn fetch(&mut self, http: &dyn Http) -> WidgetState {
        let request = Request {
            method: self.method,
            url: self.url.clone(),
            headers: self.headers.clone(),
            body: self.body.clone(),
            ..Default::default()
        };
        let started = Instant::now();
        let response = match http.send(&request) {
            Ok(response) => response,
            Err(e) => return WidgetState::down(e),
        };
        let ms = started.elapsed().as_millis();

        let status_ok = match self.expect_status {
            Some(code) => response.status == code,
            None => response.status < 400,
        };
        if !status_ok {
            let detail = match self.expect_status {
                Some(code) => format!("expected HTTP {code}"),
                None => String::new(),
            };
            return WidgetState { health: Health::Warn, main: format!("HTTP {}", response.status), detail, lines: Vec::new() };
        }

        match &self.json_path {
            Some(path) => self.fetch_json(path, &response, ms),
            None => self.fetch_plain(&response, ms),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Fake;
    use serde_json::json;
    use std::sync::Mutex;

    /// Fake that records every request (to check method, headers, body and leaks).
    struct Recording {
        fake: Fake,
        log: Mutex<Vec<Request>>,
    }

    impl Recording {
        fn new(answers: Vec<(&'static str, u16, &'static str)>) -> Self {
            Self { fake: Fake(answers), log: Mutex::new(Vec::new()) }
        }

        fn requests(&self) -> Vec<Request> {
            self.log.lock().expect("recording log").clone()
        }
    }

    impl Http for Recording {
        fn send(&self, req: &Request) -> Result<Response, String> {
            self.log.lock().expect("recording log").push(req.clone());
            self.fake.send(req)
        }
    }

    fn base(name: &str, url: &str) -> HttpCheck {
        HttpCheck { name: name.into(), url: url.into(), ..HttpCheck::default() }
    }

    fn json_widget(path: &str) -> HttpCheck {
        HttpCheck { json_path: Some(path.into()), ..base("x", "http://h/api") }
    }

    fn assert_clean(state: &WidgetState, secret: &str) {
        assert!(!state.main.contains(secret), "main leaked secret: {}", state.main);
        assert!(!state.detail.contains(secret), "detail leaked secret: {}", state.detail);
        for line in &state.lines {
            assert!(!line.text.contains(secret), "line leaked secret: {}", line.text);
        }
    }

    #[test]
    fn ok_and_down() {
        let mut w = base("x", "http://h/up");
        let st = w.fetch(&Fake(vec![("/up", 200, "")]));
        assert_eq!(st.health, Health::Ok);
        assert!(st.main.ends_with(" ms"), "main was {:?}", st.main);
        assert_eq!(st.detail, "HTTP 200");
        assert!(st.lines.is_empty());
        assert_eq!(w.name(), "x");

        assert_eq!(w.fetch(&Fake(vec![])).health, Health::Down);

        let st = w.fetch(&Fake(vec![("/up", 500, "")]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "HTTP 500");
        assert_eq!(st.detail, "");
    }

    #[test]
    fn parses_json_paths() {
        use PathSeg::{Index, Key};
        assert_eq!(
            parse_json_path("data.items.0.temp").unwrap(),
            vec![Key("data".into()), Key("items".into()), Key("0".into()), Key("temp".into())]
        );
        assert_eq!(parse_json_path("a.b[2].c").unwrap(), vec![Key("a".into()), Key("b".into()), Index(2), Key("c".into())]);
        assert_eq!(parse_json_path("[0].name").unwrap(), vec![Index(0), Key("name".into())]);
        assert_eq!(parse_json_path("m[1][2]").unwrap(), vec![Key("m".into()), Index(1), Index(2)]);
        for bad in ["", "   ", ".a", "a.", "a..b", "a[", "a[]", "a[x]", "a[-1]", "a[2]b", "a]", "a[2", "a.[0]"] {
            assert!(parse_json_path(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn extracts_numbers_strings_bools_arrays_and_root() {
        const BODY: &str = r#"{"data":{"items":[{"temp":21.50,"count":3,"ratio":1.0,"long":"abcdefghijklmnopqrstuvwxyz0123456789","ok":true,"none":null,"arr":[{"c":"x"},{"c":"y"}],"m":[[1,2],[3,4]]}]},"n":-2.50,"root":[10,20]}"#;
        let http = Fake(vec![("/api", 200, BODY)]);

        let mut w = HttpCheck {
            json_path: Some("data.items.0.temp".into()),
            label: Some("Temp".into()),
            unit: Some(" °C".into()),
            ..base("x", "http://h/api")
        };
        let st = w.fetch(&http);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "Temp 21.5 °C");
        assert!(st.detail.contains(" ms · HTTP 200"), "detail was {:?}", st.detail);
        assert!(st.lines.is_empty());

        // Trailing zeros are dropped: 3 and 1.0 -> "3" and "1".
        w.json_path = Some("data.items.0.count".into());
        assert_eq!(w.fetch(&http).main, "Temp 3 °C");
        w.json_path = Some("data.items.0.ratio".into());
        assert_eq!(w.fetch(&http).main, "Temp 1 °C");
        // Negative decimal and no unit / no label.
        w.json_path = Some("n".into());
        w.label = None;
        w.unit = None;
        assert_eq!(w.fetch(&http).main, "-2.5");
        // Bool.
        w.json_path = Some("data.items.0.ok".into());
        assert_eq!(w.fetch(&http).main, "true");
        // Null.
        w.json_path = Some("data.items.0.none".into());
        assert_eq!(w.fetch(&http).main, "null");
        // Short string kept as-is, long string truncated with "...".
        w.json_path = Some("data.items.0.arr[1].c".into());
        assert_eq!(w.fetch(&http).main, "y");
        let st = {
            w.json_path = Some("data.items.0.long".into());
            w.fetch(&http)
        };
        assert!(st.main.ends_with("..."), "main was {:?}", st.main);
        assert_eq!(st.main.chars().count(), MAIN_VALUE_MAX);
        // Nested arrays (bracket and dot index forms) and root array.
        w.json_path = Some("data.items.0.m[1][0]".into());
        assert_eq!(w.fetch(&http).main, "3");
        w.json_path = Some("data.items.0.arr.0.c".into());
        assert_eq!(w.fetch(&http).main, "x");
        w.json_path = Some("root[1]".into());
        assert_eq!(w.fetch(&http).main, "20");
        // Objects/arrays in the tile are compact JSON, clipped.
        w.json_path = Some("data.items.0.arr".into());
        let main = w.fetch(&http).main;
        assert!(main.starts_with("[{\"c\":\"x\"}"), "main was {main:?}");
    }

    #[test]
    fn missing_path_and_invalid_json_are_warn_with_clear_detail() {
        let mut w = json_widget("data.items.0.temp");
        let st = w.fetch(&Fake(vec![("/api", 200, r#"{"data":{"items":[]}}"#)]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "path error");
        assert!(st.detail.contains("path \"data.items.0.temp\""), "{}", st.detail);
        assert!(st.detail.contains("index 0 out of range"), "{}", st.detail);

        let st = w.fetch(&Fake(vec![("/api", 200, r#"{"data":{}}"#)]));
        assert_eq!(st.health, Health::Warn);
        assert!(st.detail.contains("key \"items\" not found"), "{}", st.detail);

        w.json_path = Some("a.b[0]".into());
        let st = w.fetch(&Fake(vec![("/api", 200, r#"{"a":1}"#)]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "path error");

        w.json_path = Some("data.items.0.temp".into());
        let st = w.fetch(&Fake(vec![("/api", 200, "<html>not json</html>")]));
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "bad JSON");
        assert!(st.detail.starts_with("invalid JSON: "), "{}", st.detail);

        // Invalid path constructed directly (bypassing config validation).
        w.json_path = Some("a..b".into());
        let st = w.fetch(&Fake(vec![("/api", 200, "{}")]));
        assert_eq!(st.health, Health::Warn);
        assert!(st.detail.contains("bad json_path \"a..b\""), "{}", st.detail);

        // Unreachable stays Down even with json_path.
        let st = w.fetch(&Fake(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.main, "down");
    }

    #[test]
    fn thresholds_warn_and_down_boundaries() {
        let http = Fake(vec![("/api", 200, r#"{"v":70}"#)]);
        let mut w = HttpCheck { json_path: Some("v".into()), warn_above: Some(60.0), ..base("x", "http://h/api") };
        let st = w.fetch(&http);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "70");
        assert_eq!(st.lines.len(), 1);
        assert_eq!(st.lines[0].health, Health::Warn);
        assert!(st.lines[0].text.contains("warn_above"), "{}", st.lines[0].text);
        assert!(st.lines[0].text.contains("70") && st.lines[0].text.contains("60"));

        // Strict comparison: equal to the limit is Ok.
        let at_limit = Fake(vec![("/api", 200, r#"{"v":60}"#)]);
        assert_eq!(w.fetch(&at_limit).health, Health::Ok);

        // Below warning threshold.
        let mut w = HttpCheck { json_path: Some("v".into()), warn_below: Some(10.0), ..base("x", "http://h/api") };
        let low = Fake(vec![("/api", 200, r#"{"v":5.5}"#)]);
        let st = w.fetch(&low);
        assert_eq!(st.health, Health::Warn);
        assert!(st.lines[0].text.contains("warn_below") && st.lines[0].text.contains("5.5"));

        // Down thresholds produce a Down line and overall Down.
        let mut w = HttpCheck { json_path: Some("v".into()), down_above: Some(90.0), ..base("x", "http://h/api") };
        let high = Fake(vec![("/api", 200, r#"{"v":95}"#)]);
        let st = w.fetch(&high);
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.lines.len(), 1);
        assert_eq!(st.lines[0].health, Health::Down);
        assert!(st.lines[0].text.contains("down_above") && st.lines[0].text.contains("95") && st.lines[0].text.contains("90"));
        let eq = Fake(vec![("/api", 200, r#"{"v":90}"#)]);
        assert_eq!(w.fetch(&eq).health, Health::Ok);

        let mut w = HttpCheck { json_path: Some("v".into()), down_below: Some(0.0), ..base("x", "http://h/api") };
        let neg = Fake(vec![("/api", 200, r#"{"v":-1}"#)]);
        let st = w.fetch(&neg);
        assert_eq!(st.health, Health::Down);
        assert!(st.lines[0].text.contains("down_below"));

        // Two crossed thresholds -> one line each, Down wins.
        let mut w = HttpCheck { json_path: Some("v".into()), warn_above: Some(50.0), down_above: Some(60.0), ..base("x", "http://h/api") };
        let st = w.fetch(&http);
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.lines.len(), 2);
        assert!(st.lines.iter().any(|l| l.health == Health::Warn));
        assert!(st.lines.iter().any(|l| l.health == Health::Down));

        // Non-numeric value with thresholds is a Warn with a clear line.
        let mut w = HttpCheck { json_path: Some("v".into()), warn_above: Some(1.0), ..base("x", "http://h/api") };
        let text = Fake(vec![("/api", 200, r#"{"v":"hot"}"#)]);
        let st = w.fetch(&text);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "hot");
        assert!(st.lines[0].text.contains("not a number"), "{}", st.lines[0].text);
    }

    #[test]
    fn contains_match_json_and_expect_status() {
        let body = r#"{"status":"ok","value":42}"#;
        let http = Fake(vec![("/api", 200, body)]);

        // contains passes/fails, with and without json_path.
        let mut w = HttpCheck { json_path: Some("value".into()), contains: Some("\"status\":\"ok\"".into()), ..base("x", "http://h/api") };
        let st = w.fetch(&http);
        assert_eq!(st.health, Health::Ok);
        assert!(st.lines.is_empty());
        w.contains = Some("missing-text".into());
        let st = w.fetch(&http);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "42");
        assert!(st.lines[0].text.contains("contains") && st.lines[0].text.contains("missing-text"));

        let mut plain = HttpCheck { contains: Some("missing-text".into()), ..base("x", "http://h/api") };
        let st = plain.fetch(&http);
        assert_eq!(st.health, Health::Warn);
        assert!(st.main.ends_with(" ms"));
        assert_eq!(st.detail, "HTTP 200");
        assert_eq!(st.lines.len(), 1);
        plain.contains = Some("value".into());
        assert_eq!(plain.fetch(&http).health, Health::Ok);

        // match_json on an extracted value.
        let mut w = HttpCheck { json_path: Some("value".into()), match_json: Some(json!(42)), ..base("x", "http://h/api") };
        assert_eq!(w.fetch(&http).health, Health::Ok);
        w.match_json = Some(json!(43));
        let st = w.fetch(&http);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "42");
        assert!(st.lines[0].text.contains("match_json") && st.lines[0].text.contains("43"));

        // match_json on the whole body without json_path.
        let mut plain = HttpCheck { match_json: Some(json!({"status": "ok", "value": 42})), ..base("x", "http://h/api") };
        assert_eq!(plain.fetch(&http).health, Health::Ok);
        plain.match_json = Some(json!({"status": "down"}));
        let st = plain.fetch(&http);
        assert_eq!(st.health, Health::Warn);
        assert!(st.lines[0].text.contains("match_json"));
        assert_eq!(st.detail, "HTTP 200");
        plain.match_json = Some(json!({"any": true}));
        let bad = Fake(vec![("/api", 200, "not json")]);
        let st = plain.fetch(&bad);
        assert_eq!(st.health, Health::Warn);
        assert!(st.lines[0].text.contains("invalid JSON"));

        // expect_status: exact code required, including non-2xx codes that are expected.
        let created = Fake(vec![("/api", 201, body)]);
        let mut w = HttpCheck { expect_status: Some(201), ..base("x", "http://h/api") };
        assert_eq!(w.fetch(&created).health, Health::Ok);
        let st = w.fetch(&http);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "HTTP 200");
        assert_eq!(st.detail, "expected HTTP 201");

        let missing = Fake(vec![("/api", 404, "")]);
        w.expect_status = Some(404);
        assert_eq!(w.fetch(&missing).health, Health::Ok);

        // Mismatch with json_path does not parse the body.
        let mut w = HttpCheck { json_path: Some("value".into()), expect_status: Some(201), ..base("x", "http://h/api") };
        let st = w.fetch(&http);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "HTTP 200");
        assert_eq!(st.detail, "expected HTTP 201");
        assert!(st.lines.is_empty());

        // Default (no expect_status) keeps the existing < 400 rule.
        let mut w = base("x", "http://h/api");
        assert_eq!(w.fetch(&Fake(vec![("/api", 300, "")])).health, Health::Ok);
        assert_eq!(w.fetch(&Fake(vec![("/api", 400, "")])).health, Health::Warn);
    }

    #[test]
    fn sends_method_headers_body_and_never_leaks_them() {
        let secret = "Bearer example-secret-token";
        let body = r#"{"v":1}"#;
        let rec = Recording::new(vec![("/api", 200, body)]);
        let mut w = HttpCheck {
            json_path: Some("v".into()),
            label: Some("Count".into()),
            method: "POST",
            headers: vec![("Authorization".into(), secret.into()), ("X-Custom".into(), "yes".into())],
            body: Some("{\"query\":\"x\"}".into()),
            ..base("x", "http://h/api")
        };
        let st = w.fetch(&rec);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "Count 1");
        assert_clean(&st, "example-secret-token");

        let reqs = rec.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].url, "http://h/api");
        assert_eq!(reqs[0].body.as_deref(), Some("{\"query\":\"x\"}"));
        assert_eq!(reqs[0].headers.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.as_str()), Some(secret));
        assert_eq!(reqs[0].headers.iter().find(|(k, _)| k == "X-Custom").map(|(_, v)| v.as_str()), Some("yes"));

        // Warning and error paths never echo headers either.
        let mut w = HttpCheck {
            json_path: Some("v".into()),
            headers: vec![("Authorization".into(), secret.into())],
            match_json: Some(json!(2)),
            ..base("x", "http://h/api")
        };
        let st = w.fetch(&Recording::new(vec![("/api", 200, body)]));
        assert_eq!(st.health, Health::Warn);
        assert_clean(&st, "example-secret-token");
        let st = w.fetch(&Recording::new(vec![]));
        assert_eq!(st.health, Health::Down);
        assert_clean(&st, "example-secret-token");

        // HEAD and default GET are passed through.
        let rec = Recording::new(vec![("/api", 200, "")]);
        let mut head = HttpCheck { method: "HEAD", ..base("x", "http://h/api") };
        assert_eq!(head.fetch(&rec).health, Health::Ok);
        let mut get = base("x", "http://h/api");
        assert_eq!(get.fetch(&rec).health, Health::Ok);
        let reqs = rec.requests();
        assert_eq!(reqs.iter().map(|r| r.method).collect::<Vec<_>>(), ["HEAD", "GET"]);
    }
}
