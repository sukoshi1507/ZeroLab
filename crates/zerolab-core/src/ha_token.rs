//! Home Assistant long-lived access token creation.
//!
//! Three stages: the login flow over REST (`/auth/login_flow`, with an optional MFA step), the authorization
//! code exchange (`/auth/token`), then one command over the websocket API
//! (`auth/long_lived_access_token`). The password, the short-lived code and the short-lived access token are
//! never written into an error message or a log.
use crate::http::{Http, Request};
use crate::ws::WsClient;
use serde::Deserialize;
use serde_json::Value;
use std::fmt;
use std::time::Duration;

/// Outcome of the token creation.
#[derive(Clone, PartialEq, Eq)]
pub enum HaToken {
    /// The long-lived token Home Assistant returned.
    Done(String),
    /// The account has a second factor: ask the user for the code and call again with `otp`.
    NeedOtp,
    /// Human-readable reason, free of secrets.
    Failed(String),
}

impl fmt::Debug for HaToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HaToken::Done(_) => f.write_str("Done(<redacted>)"),
            HaToken::NeedOtp => f.write_str("NeedOtp"),
            HaToken::Failed(reason) => write!(f, "Failed({reason:?})"),
        }
    }
}

/// Timeout of each websocket operation (same bound as the REST calls).
const WS_TIMEOUT: Duration = Duration::from_secs(crate::http::TIMEOUT_S as u64);

/// Login flow answers share one shape; unknown fields are ignored.
#[derive(Deserialize, Default)]
struct FlowAnswer {
    #[serde(default)]
    flow_id: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    step_id: Option<String>,
    #[serde(default)]
    errors: Value,
    #[serde(default)]
    data_schema: Value,
    #[serde(default)]
    result: Option<String>,
}

#[derive(Deserialize, Default)]
struct TokenAnswer {
    #[serde(default)]
    access_token: String,
}

/// Everything one attempt needs. `ws_url` is separate so tests can point the websocket stage at a local
/// fake server.
struct Params<'a> {
    /// Base URL without trailing slash (`http(s)://host:port`).
    address: &'a str,
    /// Home Assistant `client_id`, the origin of the address (`http(s)://host:port/`).
    origin: String,
    ws_url: String,
    user: &'a str,
    password: &'a str,
    otp: Option<&'a str>,
    client_name: &'a str,
    insecure: bool,
}

/// Create a long-lived token for `user` on the Home Assistant at `address`.
///
/// Returns [`HaToken::NeedOtp`] when the account asks for a second factor and `otp` is absent or empty;
/// call again with the code then.
pub fn create_long_lived_token(
    address: &str,
    user: &str,
    password: &str,
    otp: Option<&str>,
    client_name: &str,
    insecure: bool,
    http: &dyn Http,
) -> HaToken {
    let base = address.trim().trim_end_matches('/');
    let Some(origin) = origin_of(base) else {
        return HaToken::Failed("address must start with http:// or https://".to_string());
    };
    let Some(ws_url) = ws_endpoint(base) else {
        return HaToken::Failed("address must start with http:// or https://".to_string());
    };
    let params = Params { address: base, origin, ws_url, user, password, otp, client_name, insecure };
    create_with(&params, http)
}

/// `http(s)://host[:port]/`: the origin Home Assistant expects as `client_id`.
fn origin_of(base: &str) -> Option<String> {
    let (scheme, rest) = base.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{authority}/"))
}

/// `http(s)://host:port[/prefix]` -> `ws(s)://host:port[/prefix]/api/websocket`.
fn ws_endpoint(base: &str) -> Option<String> {
    let (scheme, rest) = base.split_once("://")?;
    let ws_scheme = match scheme.to_ascii_lowercase().as_str() {
        "http" => "ws",
        "https" => "wss",
        _ => return None,
    };
    if rest.is_empty() {
        return None;
    }
    Some(format!("{ws_scheme}://{rest}/api/websocket"))
}

/// Percent-encode a form value (everything but the unreserved set).
fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn post_json(http: &dyn Http, url: &str, body: &str, insecure: bool) -> Result<crate::http::Response, String> {
    let req = Request {
        method: "POST",
        url: url.to_string(),
        headers: vec![("Content-Type".to_string(), "application/json".to_string())],
        body: Some(body.to_string()),
        insecure,
        ..Default::default()
    };
    http.send(&req)
}

fn has_errors(errors: &Value) -> bool {
    match errors {
        Value::Null => false,
        Value::Object(map) => !map.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::String(text) => !text.is_empty(),
        Value::Bool(flag) => *flag,
        Value::Number(_) => true,
    }
}

fn schema_has_code(schema: &Value) -> bool {
    match schema {
        Value::Array(items) => items.iter().any(|item| match item {
            Value::Object(field) => field.get("name").and_then(Value::as_str) == Some("code"),
            Value::String(name) => name == "code",
            _ => false,
        }),
        _ => false,
    }
}

fn is_mfa(answer: &FlowAnswer) -> bool {
    answer.step_id.as_deref() == Some("mfa") || schema_has_code(&answer.data_schema)
}

/// Result of the login flow: an authorization code, a request for the OTP, or a failure.
enum Step {
    Code(String),
    NeedOtp,
    Failed(String),
}

fn create_with(params: &Params, http: &dyn Http) -> HaToken {
    let code = match sign_in(params, http) {
        Step::Code(code) => code,
        Step::NeedOtp => return HaToken::NeedOtp,
        Step::Failed(reason) => return HaToken::Failed(reason),
    };
    let access = match exchange_code(params, http, &code) {
        Ok(access) => access,
        Err(reason) => return HaToken::Failed(reason),
    };
    match mint_long_lived(params, &access) {
        Ok(token) => HaToken::Done(token),
        Err(reason) => HaToken::Failed(reason),
    }
}

/// POST one step of a login flow and parse its form answer.
fn submit_step(http: &dyn Http, url: &str, body: &str, insecure: bool) -> Result<FlowAnswer, String> {
    let reply = post_json(http, url, body, insecure).map_err(|e| format!("login: {e}"))?;
    if (200..300).contains(&reply.status) {
        return serde_json::from_str(&reply.body).map_err(|e| format!("login: bad JSON: {e}"));
    }
    // Some Home Assistant versions refuse a bad login with 400 and the form errors in the body.
    if matches!(reply.status, 400 | 401 | 403) {
        if let Ok(answer) = serde_json::from_str::<FlowAnswer>(&reply.body) {
            if has_errors(&answer.errors) {
                return Ok(answer);
            }
        }
        return Err("invalid credentials".to_string());
    }
    Err(format!("login: HTTP {}", reply.status))
}

fn authorization_code(result: Option<String>) -> Step {
    match result {
        Some(code) if !code.trim().is_empty() => Step::Code(code.trim().to_string()),
        _ => Step::Failed("login: missing authorization code".to_string()),
    }
}

/// A) Start the login flow and run it up to `create_entry` (or the MFA step).
fn sign_in(params: &Params, http: &dyn Http) -> Step {
    let start_url = format!("{}/auth/login_flow", params.address);
    let start_body = serde_json::json!({
        "client_id": params.origin,
        "handler": ["homeassistant", null],
        "redirect_uri": params.origin,
    })
    .to_string();
    let reply = match post_json(http, &start_url, &start_body, params.insecure) {
        Ok(reply) => reply,
        Err(e) => return Step::Failed(format!("login_flow: {e}")),
    };
    if !(200..300).contains(&reply.status) {
        return Step::Failed(format!("login_flow: HTTP {}", reply.status));
    }
    let started: FlowAnswer = match serde_json::from_str(&reply.body) {
        Ok(answer) => answer,
        Err(e) => return Step::Failed(format!("login_flow: bad JSON: {e}")),
    };
    if started.flow_id.trim().is_empty() || started.kind != "form" {
        return Step::Failed("login_flow: unexpected answer".to_string());
    }
    let step_url = format!("{}/auth/login_flow/{}", params.address, started.flow_id.trim());
    let login_body = serde_json::json!({
        "username": params.user,
        "password": params.password,
        "client_id": params.origin,
    })
    .to_string();
    let first = match submit_step(http, &step_url, &login_body, params.insecure) {
        Ok(answer) => answer,
        Err(reason) => return Step::Failed(reason),
    };
    if has_errors(&first.errors) {
        return Step::Failed("invalid credentials".to_string());
    }
    match first.kind.as_str() {
        "create_entry" => return authorization_code(first.result),
        "form" if is_mfa(&first) => {}
        _ => return Step::Failed("login: unexpected answer".to_string()),
    }
    let Some(otp) = params.otp.map(str::trim).filter(|code| !code.is_empty()) else {
        return Step::NeedOtp;
    };
    let mfa_body = serde_json::json!({ "code": otp }).to_string();
    let second = match submit_step(http, &step_url, &mfa_body, params.insecure) {
        Ok(answer) => answer,
        Err(reason) => return Step::Failed(reason),
    };
    if has_errors(&second.errors) {
        return Step::Failed("invalid credentials".to_string());
    }
    match second.kind.as_str() {
        "create_entry" => authorization_code(second.result),
        // The MFA step came back without a code: the submitted code was refused.
        "form" if is_mfa(&second) => Step::Failed("invalid credentials".to_string()),
        _ => Step::Failed("login: unexpected answer".to_string()),
    }
}

/// B) Exchange the authorization code for a short-lived access token.
fn exchange_code(params: &Params, http: &dyn Http, code: &str) -> Result<String, String> {
    let body = format!("grant_type=authorization_code&code={}&client_id={}", form_encode(code), form_encode(&params.origin));
    let req = Request {
        method: "POST",
        url: format!("{}/auth/token", params.address),
        headers: vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string())],
        body: Some(body),
        insecure: params.insecure,
        ..Default::default()
    };
    let reply = http.send(&req).map_err(|e| format!("token: {e}"))?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("token: HTTP {}", reply.status));
    }
    let answer: TokenAnswer = serde_json::from_str(&reply.body).map_err(|e| format!("token: bad JSON: {e}"))?;
    if answer.access_token.is_empty() {
        return Err("token: missing access_token".to_string());
    }
    Ok(answer.access_token)
}

/// C) Authenticate on the websocket API and ask for the long-lived token.
fn mint_long_lived(params: &Params, access_token: &str) -> Result<String, String> {
    let mut ws = WsClient::connect(&params.ws_url, params.insecure, WS_TIMEOUT).map_err(|e| format!("websocket: {e}"))?;
    let out = ws_mint(&mut ws, access_token, params.client_name);
    ws.close();
    out
}

fn read_json(ws: &mut WsClient) -> Result<Value, String> {
    let text = ws.recv_text().map_err(|e| format!("websocket: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("websocket: bad JSON: {e}"))
}

fn ws_mint(ws: &mut WsClient, access_token: &str, client_name: &str) -> Result<String, String> {
    let hello = read_json(ws)?;
    if hello.get("type").and_then(Value::as_str) != Some("auth_required") {
        return Err("websocket: unexpected greeting".to_string());
    }
    let auth = serde_json::json!({ "type": "auth", "access_token": access_token }).to_string();
    ws.send_text(&auth).map_err(|e| format!("websocket: {e}"))?;
    let reply = read_json(ws)?;
    match reply.get("type").and_then(Value::as_str) {
        Some("auth_ok") => {}
        Some("auth_invalid") => return Err("authentication failed".to_string()),
        _ => return Err("websocket: unexpected auth answer".to_string()),
    }
    let request = serde_json::json!({
        "id": 1,
        "type": "auth/long_lived_access_token",
        "client_name": client_name,
        "client_icon": "mdi:view-dashboard",
        "lifespan": 3650,
    })
    .to_string();
    ws.send_text(&request).map_err(|e| format!("websocket: {e}"))?;
    let answer = read_json(ws)?;
    if answer.get("id").and_then(Value::as_u64) != Some(1) || answer.get("type").and_then(Value::as_str) != Some("result") {
        return Err("websocket: unexpected answer".to_string());
    }
    if answer.get("success").and_then(Value::as_bool) != Some(true) {
        // HA's own error code and message (no secret in them); bounded.
        let err = answer.get("error");
        let field = |k: &str| err.and_then(|e| e.get(k)).and_then(Value::as_str).unwrap_or("?").chars().take(80).collect::<String>();
        return Err(format!("websocket: token creation failed ({}: {})", field("code"), field("message")));
    }
    match answer.get("result").and_then(Value::as_str) {
        Some(token) if !token.is_empty() => Ok(token.to_string()),
        _ => Err("websocket: empty token".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Response};
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::Mutex;
    use std::thread::{self, JoinHandle};

    const ADDRESS: &str = "http://ha.test:8123";
    const ORIGIN: &str = "http://ha.test:8123/";
    const USER: &str = "alice";
    const PASSWORD: &str = "test-password";
    const CODE: &str = "demo-short-code";
    const ACCESS: &str = "demo-short-access-token";
    const LONG: &str = "demo-long-lived-token";
    const CLIENT: &str = "ZeroLab";

    const START: &str = r#"{"flow_id":"flow-1","handler":"homeassistant","step_id":"init","type":"form"}"#;
    const CODE_OK: &str = r#"{"type":"create_entry","result":"demo-short-code"}"#;
    const TOKEN_OK: &str = r#"{"access_token":"demo-short-access-token","token_type":"bearer","expires_in":1800}"#;
    const MFA_STEP: &str = r#"{"flow_id":"flow-1","type":"form","step_id":"mfa","data_schema":[{"name":"code","type":"string"}]}"#;
    const MFA_SCHEMA_ONLY: &str =
        r#"{"flow_id":"flow-1","type":"form","step_id":"extra","data_schema":[{"name":"username"},{"name":"code"}]}"#;
    const FORM_ERRORS: &str = r#"{"flow_id":"flow-1","type":"form","step_id":"init","errors":{"base":"invalid_auth"}}"#;

    const SECRETS: [&str; 4] = [PASSWORD, CODE, ACCESS, LONG];

    /// Records requests and answers from a [`Fake`] (URL suffix matching).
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

    /// Answers in call order: needed when the same login-flow URL answers twice differently (MFA).
    struct Script {
        answers: Mutex<VecDeque<(u16, &'static str)>>,
        log: Mutex<Vec<Request>>,
    }

    impl Script {
        fn new(answers: Vec<(u16, &'static str)>) -> Self {
            Self { answers: Mutex::new(answers.into()), log: Mutex::new(Vec::new()) }
        }

        fn requests(&self) -> Vec<Request> {
            self.log.lock().expect("script log").clone()
        }
    }

    impl Http for Script {
        fn send(&self, req: &Request) -> Result<Response, String> {
            self.log.lock().expect("script log").push(req.clone());
            let (status, body) = self.answers.lock().expect("script answers").pop_front().ok_or("unexpected request")?;
            Ok(Response { status, body: body.to_string(), headers: Vec::new() })
        }
    }

    fn rest_fake() -> Vec<(&'static str, u16, &'static str)> {
        vec![("/auth/login_flow/flow-1", 200, CODE_OK), ("/auth/login_flow", 200, START), ("/auth/token", 200, TOKEN_OK)]
    }

    fn params(ws_url: String, otp: Option<&str>) -> Params<'_> {
        Params {
            address: ADDRESS,
            origin: ORIGIN.to_string(),
            ws_url,
            user: USER,
            password: PASSWORD,
            otp,
            client_name: CLIENT,
            insecure: true,
        }
    }

    // ---- fake websocket server (RFC 6455) -------------------------------------------------------

    fn read_head(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).expect("handshake read");
            buf.push(byte[0]);
            assert!(buf.len() < 16 * 1024);
        }
        String::from_utf8(buf).expect("utf8 handshake")
    }

    fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            if key.trim().eq_ignore_ascii_case(name) {
                Some(value.trim())
            } else {
                None
            }
        })
    }

    fn accept_upgrade(stream: &mut TcpStream) -> String {
        let head = read_head(stream);
        let key = header(&head, "sec-websocket-key").expect("Sec-WebSocket-Key").to_string();
        let accept = crate::ws::ws_accept(&key);
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        stream.write_all(response.as_bytes()).expect("handshake write");
        head
    }

    /// Reads a masked client frame: (opcode, payload).
    fn read_client(stream: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut first = [0u8; 2];
        stream.read_exact(&mut first).expect("frame head");
        assert!(first[0] & 0x80 != 0, "client frame must be final");
        let opcode = first[0] & 0x0F;
        assert!(first[1] & 0x80 != 0, "client frame must be masked");
        let len = match first[1] & 0x7F {
            126 => {
                let mut b = [0u8; 2];
                stream.read_exact(&mut b).expect("ext ended length");
                usize::from(u16::from_be_bytes(b))
            }
            127 => {
                let mut b = [0u8; 8];
                stream.read_exact(&mut b).expect("ext ended length");
                u64::from_be_bytes(b) as usize
            }
            short => usize::from(short),
        };
        let mut mask = [0u8; 4];
        stream.read_exact(&mut mask).expect("mask key");
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).expect("frame payload");
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[i % 4];
        }
        (opcode, payload)
    }

    /// Sends an unmasked server text frame.
    fn send_text(stream: &mut TcpStream, text: &str) {
        let payload = text.as_bytes();
        let mut frame = vec![0x81];
        if payload.len() < 126 {
            frame.push(payload.len() as u8);
        } else {
            frame.push(126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(payload);
        stream.write_all(&frame).expect("server text frame");
    }

    fn ws_server<F: FnOnce(&mut TcpStream) + Send + 'static>(handler: F) -> (SocketAddr, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake ws");
        let addr = listener.local_addr().expect("fake ws addr");
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept fake ws");
            handler(&mut stream);
        });
        (addr, handle)
    }

    fn ws_url(addr: SocketAddr) -> String {
        format!("ws://{addr}/api/websocket")
    }

    /// Happy path: auth_required -> auth -> auth_ok -> long-lived request -> result, checks every field.
    fn happy_server(expected_name: &'static str) -> (SocketAddr, JoinHandle<()>) {
        ws_server(move |stream| {
            let head = accept_upgrade(stream);
            assert!(head.starts_with("GET /api/websocket HTTP/1.1\r\n"), "{head}");
            send_text(stream, r#"{"type":"auth_required","ha_version":"2026.12.0"}"#);
            let (opcode, payload) = read_client(stream);
            assert_eq!(opcode, 0x1);
            let auth: Value = serde_json::from_slice(&payload).expect("auth JSON");
            assert_eq!(auth["type"], "auth");
            assert_eq!(auth["access_token"], ACCESS);
            assert_eq!(auth.as_object().expect("object").len(), 2);
            send_text(stream, r#"{"type":"auth_ok","ha_version":"2026.12.0"}"#);
            let (opcode, payload) = read_client(stream);
            assert_eq!(opcode, 0x1);
            let request: Value = serde_json::from_slice(&payload).expect("request JSON");
            assert_eq!(request["id"], 1);
            assert_eq!(request["type"], "auth/long_lived_access_token");
            assert_eq!(request["client_name"], expected_name);
            assert!(request["client_icon"].is_string(), "Home Assistant wants a string here");
            assert_eq!(request["lifespan"], 3650);
            assert_eq!(request.as_object().expect("object").len(), 5);
            send_text(stream, r#"{"id":1,"type":"result","success":true,"result":"demo-long-lived-token"}"#);
            // The client closes with a masked close frame.
            let (opcode, _) = read_client(stream);
            assert_eq!(opcode, 0x8);
        })
    }

    fn assert_no_secret(reason: &str) {
        for secret in SECRETS {
            assert!(!reason.contains(secret), "secret {secret:?} leaked in {reason:?}");
        }
        assert!(!reason.contains(USER), "user leaked in {reason:?}");
    }

    // ---- end to end ----------------------------------------------------------------------------

    #[test]
    fn full_flow_without_otp_rest_fake_then_websocket() {
        let (addr, server) = happy_server(CLIENT);
        let spy = Spy::new(rest_fake());
        let outcome = create_with(&params(ws_url(addr), None), &spy);
        assert_eq!(outcome, HaToken::Done(LONG.to_string()));
        server.join().expect("ws server");

        let reqs = spy.requests();
        assert_eq!(reqs.len(), 3, "start, login step, token exchange");

        assert_eq!((reqs[0].method, reqs[0].url.as_str()), ("POST", "http://ha.test:8123/auth/login_flow"));
        assert_eq!(reqs[0].headers, vec![("Content-Type".to_string(), "application/json".to_string())]);
        assert!(reqs[0].insecure);
        let start: Value = serde_json::from_str(reqs[0].body.as_deref().expect("start body")).expect("start JSON");
        assert_eq!(start["client_id"], ORIGIN);
        assert_eq!(start["redirect_uri"], ORIGIN);
        assert_eq!(start["handler"], serde_json::json!(["homeassistant", null]));

        assert_eq!((reqs[1].method, reqs[1].url.as_str()), ("POST", "http://ha.test:8123/auth/login_flow/flow-1"));
        assert_eq!(reqs[1].headers, vec![("Content-Type".to_string(), "application/json".to_string())]);
        assert!(reqs[1].insecure);
        let login: Value = serde_json::from_str(reqs[1].body.as_deref().expect("login body")).expect("login JSON");
        assert_eq!(login["username"], USER);
        assert_eq!(login["password"], PASSWORD);
        assert_eq!(login["client_id"], ORIGIN);

        assert_eq!((reqs[2].method, reqs[2].url.as_str()), ("POST", "http://ha.test:8123/auth/token"));
        assert_eq!(reqs[2].headers, vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string())]);
        assert!(reqs[2].insecure);
        assert_eq!(
            reqs[2].body.as_deref(),
            Some("grant_type=authorization_code&code=demo-short-code&client_id=http%3A%2F%2Fha.test%3A8123%2F")
        );
    }

    #[test]
    fn mfa_without_otp_asks_for_it_via_public_entry_point() {
        let fake = Fake(vec![("/auth/login_flow", 200, START), ("/auth/login_flow/flow-1", 200, MFA_STEP)]);
        let outcome = create_long_lived_token("http://ha.test:8123/", USER, PASSWORD, None, CLIENT, false, &fake);
        assert_eq!(outcome, HaToken::NeedOtp);
        // Same with an empty code.
        let fake = Fake(vec![("/auth/login_flow", 200, START), ("/auth/login_flow/flow-1", 200, MFA_STEP)]);
        let outcome = create_long_lived_token("http://ha.test:8123", USER, PASSWORD, Some("   "), CLIENT, false, &fake);
        assert_eq!(outcome, HaToken::NeedOtp);
    }

    #[test]
    fn mfa_detected_by_data_schema_then_otp_is_posted() {
        let (addr, server) = happy_server(CLIENT);
        let script = Script::new(vec![(200, START), (200, MFA_SCHEMA_ONLY), (200, CODE_OK), (200, TOKEN_OK)]);
        let outcome = create_with(&params(ws_url(addr), Some("654321")), &script);
        assert_eq!(outcome, HaToken::Done(LONG.to_string()));
        server.join().expect("ws server");

        let reqs = script.requests();
        assert_eq!(reqs.len(), 4, "start, password step, otp step, token exchange");
        assert_eq!(reqs[2].url, "http://ha.test:8123/auth/login_flow/flow-1");
        let otp_body: Value = serde_json::from_str(reqs[2].body.as_deref().expect("otp body")).expect("otp JSON");
        assert_eq!(otp_body, serde_json::json!({ "code": "654321" }));
        assert_eq!(reqs[3].url, "http://ha.test:8123/auth/token");
    }

    #[test]
    fn mfa_with_otp_creates_the_token() {
        let (addr, server) = happy_server("ZeroLab");
        let script = Script::new(vec![(200, START), (200, MFA_STEP), (200, CODE_OK), (200, TOKEN_OK)]);
        let outcome = create_with(&params(ws_url(addr), Some("654321")), &script);
        assert_eq!(outcome, HaToken::Done(LONG.to_string()));
        server.join().expect("ws server");
        assert_eq!(script.requests().len(), 4);
    }

    #[test]
    fn wrong_otp_or_bad_password_is_invalid_credentials() {
        for (answers, otp, expected_requests) in [
            (vec![(200, START), (200, FORM_ERRORS)], None, 2),
            (vec![(200, START), (200, FORM_ERRORS)], Some("123456"), 2),
            (vec![(200, START), (400, FORM_ERRORS)], None, 2),
            (vec![(200, START), (401, "Unauthorized")], None, 2),
            (vec![(200, START), (200, MFA_STEP), (200, FORM_ERRORS)], Some("000000"), 3),
            (vec![(200, START), (200, MFA_STEP), (200, MFA_STEP)], Some("000000"), 3),
        ] {
            let script = Script::new(answers);
            let outcome = create_with(&params("ws://127.0.0.1:1/api/websocket".to_string(), otp), &script);
            assert_eq!(outcome, HaToken::Failed("invalid credentials".to_string()));
            assert_eq!(script.requests().len(), expected_requests);
            if let HaToken::Failed(reason) = &outcome {
                assert_no_secret(reason);
            }
        }
    }

    #[test]
    fn rest_failures_are_reported_without_secrets() {
        type RestFake = Vec<(&'static str, u16, &'static str)>;
        let cases: Vec<(RestFake, &str)> = vec![
            (vec![], "login_flow: unreachable"),
            (vec![("/auth/login_flow", 500, "")], "login_flow: HTTP 500"),
            (vec![("/auth/login_flow", 200, "not json")], "login_flow: bad JSON"),
            (vec![("/auth/login_flow", 200, r#"{"type":"external_step"}"#)], "login_flow: unexpected answer"),
            (vec![("/auth/login_flow", 200, START)], "login: unreachable"),
            (vec![("/auth/login_flow", 200, START), ("/auth/login_flow/flow-1", 500, "")], "login: HTTP 500"),
            (vec![("/auth/login_flow", 200, START), ("/auth/login_flow/flow-1", 200, "not json")], "login: bad JSON"),
            (
                vec![("/auth/login_flow", 200, START), ("/auth/login_flow/flow-1", 200, r#"{"type":"create_entry"}"#)],
                "missing authorization code",
            ),
            (
                vec![("/auth/login_flow", 200, START), ("/auth/login_flow/flow-1", 200, r#"{"type":"abort","reason":"already_finished"}"#)],
                "unexpected answer",
            ),
            (vec![("/auth/login_flow", 200, START), ("/auth/login_flow/flow-1", 200, CODE_OK)], "token: unreachable"),
            (
                vec![
                    ("/auth/login_flow", 200, START),
                    ("/auth/login_flow/flow-1", 200, CODE_OK),
                    ("/auth/token", 400, r#"{"error":"invalid_grant"}"#),
                ],
                "token: HTTP 400",
            ),
            (
                vec![("/auth/login_flow", 200, START), ("/auth/login_flow/flow-1", 200, CODE_OK), ("/auth/token", 200, "not json")],
                "token: bad JSON",
            ),
            (
                vec![
                    ("/auth/login_flow", 200, START),
                    ("/auth/login_flow/flow-1", 200, CODE_OK),
                    ("/auth/token", 200, r#"{"token_type":"bearer"}"#),
                ],
                "missing access_token",
            ),
        ];
        for (answers, expected) in cases {
            let spy = Spy::new(answers);
            let outcome = create_with(&params("ws://127.0.0.1:1/api/websocket".to_string(), None), &spy);
            match &outcome {
                HaToken::Failed(reason) => {
                    assert!(reason.contains(expected), "expected {expected:?} in {reason:?}");
                    assert_no_secret(reason);
                }
                other => panic!("expected failure {expected:?}, got {other:?}"),
            }
            assert!(spy.requests().iter().all(|r| r.method == "POST"));
            // The password-bearing step and the token are never recorded in an error.
            let shown = format!("{outcome:?}");
            assert_no_secret(&shown);
        }
    }

    #[test]
    fn bad_address_is_refused_before_any_request() {
        let spy = Spy::new(vec![]);
        assert!(matches!(create_long_lived_token("ha.test:8123", USER, PASSWORD, None, CLIENT, false, &spy), HaToken::Failed(_)));
        assert!(matches!(create_long_lived_token("ftp://ha.test", USER, PASSWORD, None, CLIENT, false, &spy), HaToken::Failed(_)));
        assert!(
            create_long_lived_token("http://", USER, PASSWORD, None, CLIENT, false, &spy)
                == HaToken::Failed("address must start with http:// or https://".to_string())
        );
        assert!(spy.requests().is_empty());
    }

    fn failing_ws(handler: impl FnOnce(&mut TcpStream) + Send + 'static, expected: &str) {
        let (addr, server) = ws_server(handler);
        let spy = Spy::new(rest_fake());
        let outcome = create_with(&params(ws_url(addr), None), &spy);
        server.join().expect("ws server");
        match &outcome {
            HaToken::Failed(reason) => {
                assert!(reason.contains(expected), "expected {expected:?} in {reason:?}");
                assert_no_secret(reason);
            }
            other => panic!("expected failure {expected:?}, got {other:?}"),
        }
        assert_eq!(spy.requests().len(), 3, "REST stages still ran");
    }

    #[test]
    fn websocket_auth_invalid_is_authentication_failed() {
        failing_ws(
            |stream| {
                accept_upgrade(stream);
                send_text(stream, r#"{"type":"auth_required","ha_version":"2026.12.0"}"#);
                let (_, payload) = read_client(stream);
                let auth: Value = serde_json::from_slice(&payload).expect("auth JSON");
                assert_eq!(auth["access_token"], ACCESS);
                send_text(stream, r#"{"type":"auth_invalid","message":"Invalid access token"}"#);
                // Client closes with a close frame.
                let (opcode, _) = read_client(stream);
                assert_eq!(opcode, 0x8);
            },
            "authentication failed",
        );
    }

    #[test]
    fn websocket_refusals_are_failures() {
        failing_ws(
            |stream| {
                accept_upgrade(stream);
                send_text(stream, r#"{"type":"auth_required"}"#);
                let _ = read_client(stream);
                send_text(stream, r#"{"type":"auth_ok"}"#);
                let _ = read_client(stream);
                send_text(stream, r#"{"id":1,"type":"result","success":false,"error":{"code":"unauthorized","message":"no"}}"#);
                let (opcode, _) = read_client(stream);
                assert_eq!(opcode, 0x8);
            },
            "token creation failed",
        );
        failing_ws(
            |stream| {
                accept_upgrade(stream);
                send_text(stream, r#"{"type":"auth_ok"}"#);
            },
            "unexpected greeting",
        );
        failing_ws(
            |stream| {
                accept_upgrade(stream);
                send_text(stream, r#"{"type":"auth_required"}"#);
                let _ = read_client(stream);
                send_text(stream, r#"{"type":"auth_ok"}"#);
                let _ = read_client(stream);
                send_text(stream, r#"{"id":1,"type":"result","success":true,"result":""}"#);
                let (opcode, _) = read_client(stream);
                assert_eq!(opcode, 0x8);
            },
            "empty token",
        );
        failing_ws(
            |stream| {
                accept_upgrade(stream);
                send_text(stream, r#"{"type":"auth_required"}"#);
                let _ = read_client(stream);
                send_text(stream, r#"{"type":"auth_ok"}"#);
                let _ = read_client(stream);
                send_text(stream, r#"{"id":2,"type":"result","success":true,"result":"other"}"#);
                let (opcode, _) = read_client(stream);
                assert_eq!(opcode, 0x8);
            },
            "unexpected answer",
        );
        failing_ws(
            |stream| {
                accept_upgrade(stream);
                send_text(stream, "not json");
            },
            "bad JSON",
        );
        failing_ws(
            |stream| {
                accept_upgrade(stream);
                send_text(stream, r#"{"type":"auth_required"}"#);
                let _ = read_client(stream);
                let _ = stream.write_all(b"\xff\x00\x00");
            },
            "websocket",
        );
        failing_ws(|_stream| {}, "websocket");
    }

    #[test]
    fn unreachable_websocket_fails_without_secrets() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        drop(listener);
        let spy = Spy::new(rest_fake());
        let outcome = create_with(&params(format!("ws://{addr}/api/websocket"), None), &spy);
        match &outcome {
            HaToken::Failed(reason) => {
                assert!(reason.starts_with("websocket:"), "{reason:?}");
                assert_no_secret(reason);
            }
            other => panic!("expected failure, got {other:?}"),
        }
    }

    // ---- helpers -------------------------------------------------------------------------------

    #[test]
    fn helpers_derive_origin_ws_url_and_form_encoding() {
        assert_eq!(origin_of("http://ha.test:8123").as_deref(), Some("http://ha.test:8123/"));
        assert_eq!(origin_of("https://ha.test/ha").as_deref(), Some("https://ha.test/"));
        assert_eq!(origin_of("https://ha.test/").as_deref(), Some("https://ha.test/"));
        assert_eq!(origin_of("ftp://ha.test"), None);
        assert_eq!(origin_of("http://"), None);
        assert_eq!(ws_endpoint("http://ha.test:8123").as_deref(), Some("ws://ha.test:8123/api/websocket"));
        assert_eq!(ws_endpoint("https://ha.test").as_deref(), Some("wss://ha.test/api/websocket"));
        assert_eq!(ws_endpoint("HTTP://ha.test:8123").as_deref(), Some("ws://ha.test:8123/api/websocket"));
        assert_eq!(ws_endpoint("ws://ha.test"), None);

        assert_eq!(form_encode("abcXYZ019-_.~"), "abcXYZ019-_.~");
        assert_eq!(form_encode("http://ha.test:8123/"), "http%3A%2F%2Fha.test%3A8123%2F");
        assert_eq!(form_encode("a b+c/d"), "a%20b%2Bc%2Fd");

        assert!(is_mfa(&FlowAnswer { step_id: Some("mfa".into()), ..Default::default() }));
        assert!(schema_has_code(&serde_json::json!([{"name": "code", "type": "string"}])));
        assert!(schema_has_code(&serde_json::json!(["code"])));
        assert!(!schema_has_code(&serde_json::json!([{"name": "username"}])));
        assert!(!schema_has_code(&Value::Null));
        assert!(!has_errors(&Value::Null));
        assert!(!has_errors(&serde_json::json!({})));
        assert!(has_errors(&serde_json::json!({"base": "invalid_auth"})));
        assert!(has_errors(&serde_json::json!(["oops"])));
    }

    #[test]
    fn debug_output_redacts_the_token() {
        let done = HaToken::Done("super-secret-token".to_string());
        assert_eq!(format!("{done:?}"), "Done(<redacted>)");
        assert!(!format!("{done:?}").contains("super-secret-token"));
        assert_eq!(format!("{:?}", HaToken::NeedOtp), "NeedOtp");
        assert_eq!(format!("{:?}", HaToken::Failed("invalid credentials".to_string())), "Failed(\"invalid credentials\")");
    }
}
