//! Sign-in flows for the Services wizard: exchange a user name and password (or an API token) for a
//! long-lived widget credential. A password is used once and never stored in the produced
//! [`WidgetConfig`]; only a freshly created API token / key ends up in the configuration.
use crate::config::WidgetConfig;
use crate::diagnose::{classify_error, Advice};
use crate::http::{Http, Request, Response};
use serde_json::Value;
use std::cmp::Reverse;
use std::fmt;

/// Services that the on-device wizard can sign in to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceKind {
    Proxmox,
    HomeAssistant,
    TrueNas,
}

impl ServiceKind {
    /// Configuration identifier (`type` in `config.json`).
    pub fn id(self) -> &'static str {
        match self {
            Self::Proxmox => "proxmox",
            Self::HomeAssistant => "homeassistant",
            Self::TrueNas => "truenas",
        }
    }

    /// Reverse of [`ServiceKind::id`] (case-insensitive).
    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "proxmox" => Some(Self::Proxmox),
            "homeassistant" => Some(Self::HomeAssistant),
            "truenas" => Some(Self::TrueNas),
            _ => None,
        }
    }
}

/// How the user authenticates for the sign-in itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    Password,
    Token,
}

/// What the user typed in the wizard. `secret` is the password, or the API token / key when
/// `mode` is [`AuthMode::Token`].
#[derive(Clone)]
pub struct Credentials {
    pub kind: ServiceKind,
    pub name: String,
    pub address: String,
    pub user: String,
    pub secret: String,
    pub mode: AuthMode,
    pub otp: Option<String>,
    pub insecure: bool,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("address", &self.address)
            .field("user", &self.user)
            .field("secret", &"***")
            .field("mode", &self.mode)
            .field("otp", &self.otp.as_ref().map(|_| "***"))
            .field("insecure", &self.insecure)
            .finish()
    }
}

/// Outcome of [`sign_in`].
#[allow(clippy::large_enum_variant)] // the public shape is fixed: `config` is not boxed
#[derive(Debug, Clone)]
pub enum SignIn {
    Done { config: WidgetConfig, note: String },
    NeedOtp,
    Failed(String),
}

/// Complete a bare address with the service scheme and default port. An input that already has a
/// scheme (`https://...`) is returned untouched.
pub fn normalize_address(kind: ServiceKind, input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.contains("://") {
        return trimmed.to_string();
    }
    let trimmed = trimmed.trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let (authority, path) = match trimmed.find(['/', '?', '#']) {
        Some(index) => (&trimmed[..index], &trimmed[index..]),
        None => (trimmed, ""),
    };
    let (scheme, default_port) = match kind {
        ServiceKind::Proxmox => ("https", Some(8006)),
        ServiceKind::HomeAssistant => ("http", Some(8123)),
        ServiceKind::TrueNas => ("https", None),
    };
    format!("{scheme}://{}{path}", format_authority(authority, default_port))
}

/// Add brackets around a bare IPv6 address and the default port when the authority has none.
fn format_authority(authority: &str, default_port: Option<u16>) -> String {
    let mut host = authority.to_string();
    let mut port: Option<String> = None;
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((inside, tail)) = rest.split_once(']') {
            host = format!("[{inside}]");
            if let Some(p) = tail.strip_prefix(':').filter(|p| !p.is_empty()) {
                port = Some(p.to_string());
            }
        }
    } else if authority.matches(':').count() > 1 {
        host = format!("[{authority}]");
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if !h.is_empty() && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) {
            host = h.to_string();
            port = Some(p.to_string());
        }
    }
    match port.or_else(|| default_port.map(|p| p.to_string())) {
        Some(p) => format!("{host}:{p}"),
        None => host,
    }
}

/// Sign in to `c.kind` and return a ready-to-save widget configuration.
pub fn sign_in(c: &Credentials, http: &dyn Http, device: &str) -> SignIn {
    let address = normalize_address(c.kind, &c.address);
    if address.is_empty() {
        return SignIn::Failed("missing address".to_string());
    }
    let base = address.trim_end_matches('/');
    match c.kind {
        ServiceKind::Proxmox => match c.mode {
            AuthMode::Password => proxmox_password(c, http, device, base, &address),
            AuthMode::Token => proxmox_token(c, http, base, &address),
        },
        ServiceKind::HomeAssistant => match c.mode {
            AuthMode::Token => homeassistant_token(c, http, base, &address),
            AuthMode::Password => homeassistant_password(c, http, base, &address, device),
        },
        ServiceKind::TrueNas => {
            if base.get(..7).is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://")) {
                return SignIn::Failed("TrueNAS refuses http://: it revokes API keys used over plain HTTP, use https://".to_string());
            }
            match c.mode {
                AuthMode::Password => truenas_password(c, http, device, base, &address),
                AuthMode::Token => truenas_token(c, http, base, &address),
            }
        }
    }
}

const TRUENAS_HTTP_NOTE: &str = "TrueNAS revokes API keys used over plain HTTP; use https://.";

fn name_for(c: &Credentials) -> String {
    let name = c.name.trim();
    if name.is_empty() {
        c.kind.id().to_string()
    } else {
        name.to_string()
    }
}

fn token_name_for(device: &str) -> String {
    let device = device.trim();
    if device.is_empty() {
        "zerolab".to_string()
    } else {
        format!("zerolab-{device}")
    }
}

/// Standard base64 (RFC 4648) with padding, as used by the adguard widget.
fn base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = (u32::from(chunk[0]) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// `application/x-www-form-urlencoded` value encoding. Common URL characters (`/`, `@`, `!`, `:`)
/// are kept readable; delimiters (`&`, `=`, `%`, `+`, ...) and non-ASCII bytes are escaped.
fn form_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b'@' | b'!' | b':' | b',' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

/// Replace the secret and OTP wherever a message might have echoed them.
fn redact(c: &Credentials, text: &str) -> String {
    let mut secrets: Vec<&str> = Vec::new();
    if !c.secret.is_empty() {
        secrets.push(c.secret.as_str());
    }
    if let Some(otp) = c.otp.as_deref() {
        let trimmed = otp.trim();
        if !trimmed.is_empty() {
            secrets.push(trimmed);
        }
    }
    secrets.sort_by_key(|s| Reverse(s.len()));
    let mut out = text.to_string();
    for secret in secrets {
        if out.contains(secret) {
            out = out.replace(secret, "***");
        }
    }
    out
}

/// Short, translatable-friendly wording built from [`classify_error`].
fn explain(raw: &str) -> String {
    match classify_error(raw) {
        Advice::Dns => "cannot resolve the address (check the host name)".to_string(),
        Advice::Refused => "connection refused (check the address and port)".to_string(),
        Advice::Timeout => "connection timed out".to_string(),
        Advice::Tls => "TLS error (certificate or handshake)".to_string(),
        Advice::Auth => "authentication failed".to_string(),
        Advice::NotFound => "not found (HTTP 404)".to_string(),
        Advice::Other(message) => message,
    }
}

fn error_message(c: &Credentials, raw: &str) -> String {
    redact(c, &explain(raw))
}

/// Sends `req`, maps transport and non-2xx statuses to a classified, secret-free failure message.
fn send_checked(c: &Credentials, http: &dyn Http, req: &Request, what: &str) -> Result<Response, String> {
    let reply = match http.send(req) {
        Ok(reply) => reply,
        Err(error) => return Err(error_message(c, &error)),
    };
    if (200..300).contains(&reply.status) {
        Ok(reply)
    } else {
        Err(error_message(c, &format!("{what}: HTTP {}", reply.status)))
    }
}

fn parse_json(body: &str) -> Option<Value> {
    serde_json::from_str::<Value>(body).ok()
}

fn value_text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64().is_some_and(|n| n != 0),
        Value::String(s) => !s.is_empty() && s != "0" && !s.eq_ignore_ascii_case("false"),
        _ => false,
    }
}

fn proxmox_needs_tfa(value: &Value) -> bool {
    ["/data/NeedTFA", "/NeedTFA"].iter().filter_map(|pointer| value.pointer(pointer)).any(truthy)
}

fn proxmox_password(c: &Credentials, http: &dyn Http, device: &str, base: &str, address: &str) -> SignIn {
    let user = c.user.trim();
    if user.is_empty() {
        return SignIn::Failed("missing user name (USER@REALM)".to_string());
    }
    if c.secret.is_empty() {
        return SignIn::Failed("missing password".to_string());
    }
    let otp = c.otp.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let mut body = format!("username={}&password={}", form_encode(user), form_encode(&c.secret));
    if let Some(code) = otp {
        body.push_str("&otp=");
        body.push_str(&form_encode(code));
    }
    let ticket_req = Request {
        method: "POST",
        url: format!("{base}/api2/json/access/ticket"),
        headers: vec![("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string())],
        body: Some(body),
        insecure: c.insecure,
        ..Default::default()
    };
    let reply = match send_checked(c, http, &ticket_req, "ticket") {
        Ok(reply) => reply,
        Err(msg) => return SignIn::Failed(msg),
    };
    let Some(value) = parse_json(&reply.body) else {
        return SignIn::Failed("Proxmox sent an unexpected answer to the sign-in request".to_string());
    };
    if proxmox_needs_tfa(&value) || (otp.is_none() && value.pointer("/data").is_none_or(Value::is_null)) {
        return SignIn::NeedOtp;
    }
    let (Some(ticket), Some(csrf)) = (value_text(&value, "/data/ticket"), value_text(&value, "/data/CSRFPreventionToken")) else {
        return SignIn::Failed("Proxmox did not return a ticket (check the user name and password)".to_string());
    };

    // Privilege-separated token named after this device, created with the short-lived ticket.
    let token_name = token_name_for(device);
    let token_req = Request {
        method: "POST",
        url: format!("{base}/api2/json/access/users/{user}/token/{token_name}"),
        headers: vec![
            ("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string()),
            ("CSRFPreventionToken".to_string(), csrf.to_string()),
        ],
        body: Some("privsep=1".to_string()),
        insecure: c.insecure,
        cookie: Some(format!("PVEAuthCookie={ticket}")),
        ..Default::default()
    };
    let reply = match send_checked(c, http, &token_req, "token") {
        Ok(reply) => reply,
        Err(msg) => return SignIn::Failed(msg),
    };
    let Some(value) = parse_json(&reply.body) else {
        return SignIn::Failed("Proxmox sent an unexpected answer to the token request".to_string());
    };
    let Some(secret) = value_text(&value, "/data/value").or_else(|| value_text(&value, "/data/secret")) else {
        return SignIn::Failed("Proxmox did not return the new token secret".to_string());
    };

    // Least privilege: PVEAuditor on `/`. A refused ACL still yields a usable (user-level) token.
    let acl_body = format!("path={}&roles=PVEAuditor&tokens={}", form_encode("/"), form_encode(&format!("{user}!{token_name}")));
    let acl_req = Request {
        method: "PUT",
        url: format!("{base}/api2/json/access/acl"),
        headers: vec![
            ("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string()),
            ("CSRFPreventionToken".to_string(), csrf.to_string()),
        ],
        body: Some(acl_body),
        insecure: c.insecure,
        cookie: Some(format!("PVEAuthCookie={ticket}")),
        ..Default::default()
    };
    let acl_ok = send_checked(c, http, &acl_req, "acl").is_ok();

    let mut config = WidgetConfig {
        kind: "proxmox".to_string(),
        name: name_for(c),
        url: Some(address.to_string()),
        user: Some(user.to_string()),
        token: Some(secret.to_string()),
        insecure: c.insecure,
        ..WidgetConfig::default()
    };
    config.extra.insert("token_name".to_string(), Value::String(token_name));
    let note =
        if acl_ok { String::new() } else { "The token was created without the PVEAuditor role, so it has the user's rights.".to_string() };
    SignIn::Done { config, note }
}

struct ParsedToken {
    user: String,
    token_name: String,
    secret: String,
    header: String,
}

/// Accepts `USER@REALM!TOKENID=SECRET` (in the secret field) as well as `USER@REALM!TOKENID`
/// with the secret in the secret field, or `USER@REALM` with `TOKENID=SECRET` in the secret field.
fn parse_proxmox_token(user_field: &str, secret_field: &str) -> Option<ParsedToken> {
    let mut user_field = user_field.trim();
    let mut secret_field = secret_field.trim();
    if let Some(rest) = user_field.strip_prefix("PVEAPIToken=") {
        user_field = rest.trim();
    }
    if let Some(rest) = secret_field.strip_prefix("PVEAPIToken=") {
        secret_field = rest.trim();
    }

    let from_id = |id: &str, key: &str| -> Option<ParsedToken> {
        let (user, token_name) = id.split_once('!')?;
        let (user, token_name, key) = (user.trim(), token_name.trim(), key.trim());
        if user.is_empty() || token_name.is_empty() || key.is_empty() {
            return None;
        }
        Some(ParsedToken {
            user: user.to_string(),
            token_name: token_name.to_string(),
            secret: key.to_string(),
            header: format!("PVEAPIToken={user}!{token_name}={key}"),
        })
    };

    if let Some((id, key)) = user_field.split_once('=') {
        if id.contains('!') {
            if let Some(parsed) = from_id(id, key) {
                return Some(parsed);
            }
        }
    }
    if let Some((id, key)) = secret_field.split_once('=') {
        if id.contains('!') {
            if let Some(parsed) = from_id(id, key) {
                return Some(parsed);
            }
        }
    }
    if user_field.contains('!') {
        return from_id(user_field, secret_field);
    }
    if let Some((token_name, key)) = secret_field.split_once('=') {
        let user = user_field.trim();
        let token_name = token_name.trim();
        let key = key.trim();
        if !user.is_empty() && !token_name.is_empty() && !key.is_empty() && !token_name.contains('!') {
            return Some(ParsedToken {
                user: user.to_string(),
                token_name: token_name.to_string(),
                secret: key.to_string(),
                header: format!("PVEAPIToken={user}!{token_name}={key}"),
            });
        }
    }
    None
}

fn proxmox_token(c: &Credentials, http: &dyn Http, base: &str, address: &str) -> SignIn {
    let Some(parsed) = parse_proxmox_token(&c.user, &c.secret) else {
        return SignIn::Failed("Proxmox API token must be USER@REALM!TOKENID=SECRET (or USER@REALM!TOKENID with its secret)".to_string());
    };
    let req = Request {
        method: "GET",
        url: format!("{base}/api2/json/version"),
        headers: vec![("Authorization".to_string(), parsed.header.clone())],
        insecure: c.insecure,
        ..Default::default()
    };
    if let Err(msg) = send_checked(c, http, &req, "version") {
        return SignIn::Failed(msg);
    }
    let mut config = WidgetConfig {
        kind: "proxmox".to_string(),
        name: name_for(c),
        url: Some(address.to_string()),
        user: Some(parsed.user),
        token: Some(parsed.secret),
        insecure: c.insecure,
        ..WidgetConfig::default()
    };
    config.extra.insert("token_name".to_string(), Value::String(parsed.token_name));
    SignIn::Done { config, note: String::new() }
}

fn truenas_password(c: &Credentials, http: &dyn Http, device: &str, base: &str, address: &str) -> SignIn {
    let user = c.user.trim();
    if user.is_empty() {
        return SignIn::Failed("missing user name".to_string());
    }
    if c.secret.is_empty() {
        return SignIn::Failed("missing password".to_string());
    }
    let device = device.trim();
    let key_name = if device.is_empty() { "ZeroLab".to_string() } else { format!("ZeroLab {device}") };
    let auth = base64(format!("{user}:{}", c.secret).as_bytes());
    let body = serde_json::json!({ "name": key_name, "username": user }).to_string();
    let req = Request {
        method: "POST",
        url: format!("{base}/api/v2.0/api_key"),
        headers: vec![("Authorization".to_string(), format!("Basic {auth}")), ("Content-Type".to_string(), "application/json".to_string())],
        body: Some(body),
        insecure: c.insecure,
        ..Default::default()
    };
    let reply = match send_checked(c, http, &req, "api_key") {
        Ok(reply) => reply,
        Err(msg) => return SignIn::Failed(msg),
    };
    let Some(value) = parse_json(&reply.body) else {
        return SignIn::Failed("TrueNAS sent an unexpected answer to the key request".to_string());
    };
    let Some(key) = value_text(&value, "/key") else {
        return SignIn::Failed("TrueNAS did not return an API key".to_string());
    };
    let config = WidgetConfig {
        kind: "truenas".to_string(),
        name: name_for(c),
        url: Some(address.to_string()),
        api_key: Some(key.to_string()),
        insecure: c.insecure,
        ..WidgetConfig::default()
    };
    SignIn::Done { config, note: TRUENAS_HTTP_NOTE.to_string() }
}

fn truenas_token(c: &Credentials, http: &dyn Http, base: &str, address: &str) -> SignIn {
    let key = c.secret.trim();
    if key.is_empty() {
        return SignIn::Failed("missing API key".to_string());
    }
    let req = Request {
        method: "GET",
        url: format!("{base}/api/v2.0/system/info"),
        headers: vec![("Authorization".to_string(), format!("Bearer {key}"))],
        insecure: c.insecure,
        ..Default::default()
    };
    if let Err(msg) = send_checked(c, http, &req, "system info") {
        return SignIn::Failed(msg);
    }
    let config = WidgetConfig {
        kind: "truenas".to_string(),
        name: name_for(c),
        url: Some(address.to_string()),
        api_key: Some(key.to_string()),
        insecure: c.insecure,
        ..WidgetConfig::default()
    };
    SignIn::Done { config, note: TRUENAS_HTTP_NOTE.to_string() }
}

/// Home Assistant with a password: the login flow, then a long-lived token created over its websocket. The password is
/// used once; only the token is kept.
fn homeassistant_password(c: &Credentials, http: &dyn Http, base: &str, address: &str, device: &str) -> SignIn {
    let otp = c.otp.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let client = format!("ZeroLab {device}");
    match crate::ha_token::create_long_lived_token(base, c.user.trim(), &c.secret, otp, &client, c.insecure, http) {
        crate::ha_token::HaToken::NeedOtp => SignIn::NeedOtp,
        crate::ha_token::HaToken::Failed(msg) => SignIn::Failed(msg),
        crate::ha_token::HaToken::Done(token) => {
            let config = WidgetConfig {
                kind: "homeassistant".to_string(),
                name: name_for(c),
                url: Some(address.to_string()),
                token: Some(token),
                insecure: c.insecure,
                ..WidgetConfig::default()
            };
            SignIn::Done { config, note: format!("token \"{client}\" created (Profile > Security lists it)") }
        }
    }
}

fn homeassistant_token(c: &Credentials, http: &dyn Http, base: &str, address: &str) -> SignIn {
    let token = c.secret.trim();
    if token.is_empty() {
        return SignIn::Failed("missing long-lived token".to_string());
    }
    let req = Request {
        method: "GET",
        url: format!("{base}/api/"),
        headers: vec![("Authorization".to_string(), format!("Bearer {token}"))],
        insecure: c.insecure,
        ..Default::default()
    };
    if let Err(msg) = send_checked(c, http, &req, "API") {
        return SignIn::Failed(msg);
    }
    let config = WidgetConfig {
        kind: "homeassistant".to_string(),
        name: name_for(c),
        url: Some(address.to_string()),
        token: Some(token.to_string()),
        insecure: c.insecure,
        ..WidgetConfig::default()
    };
    SignIn::Done { config, note: String::new() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const TICKET: &str = r#"{"data":{"ticket":"PVE-TEST-TICKET","CSRFPreventionToken":"csrf-test-token","username":"root@pam"}}"#;
    const NEW_TOKEN: &str = r#"{"data":{"full-tokenid":"root@pam!zerolab-cardputer","info":{"privsep":"1"},"value":"token-secret-value"}}"#;
    const TICKET_URL: &str = "/api2/json/access/ticket";
    const TOKEN_URL: &str = "/api2/json/access/users/root@pam/token/zerolab-cardputer";
    const ACL_URL: &str = "/api2/json/access/acl";

    struct Recording {
        answers: Vec<(&'static str, u16, String)>,
        log: Mutex<Vec<Request>>,
    }

    impl Recording {
        fn new(answers: Vec<(&'static str, u16, &str)>) -> Self {
            Self {
                answers: answers.into_iter().map(|(suffix, status, body)| (suffix, status, body.to_string())).collect(),
                log: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<Request> {
            self.log.lock().expect("recording log").clone()
        }
    }

    impl Http for Recording {
        fn send(&self, req: &Request) -> Result<Response, String> {
            self.log.lock().expect("recording log").push(req.clone());
            self.answers
                .iter()
                .find(|(suffix, _, _)| req.url.ends_with(suffix))
                .map(|(_, status, body)| Response { status: *status, body: body.clone(), headers: Vec::new() })
                .ok_or_else(|| "unreachable".to_string())
        }
    }

    struct Failing(&'static str);

    impl Http for Failing {
        fn send(&self, _req: &Request) -> Result<Response, String> {
            Err(self.0.to_string())
        }
    }

    fn creds(kind: ServiceKind, mode: AuthMode) -> Credentials {
        Credentials {
            kind,
            name: "Lab".to_string(),
            address: "pve.test".to_string(),
            user: "root@pam".to_string(),
            secret: "test-password".to_string(),
            mode,
            otp: None,
            insecure: true,
        }
    }

    fn header<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
        req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    fn done(sign: SignIn) -> (WidgetConfig, String) {
        match sign {
            SignIn::Done { config, note } => (config, note),
            other => panic!("expected Done, got {other:?}"),
        }
    }

    #[test]
    fn service_kind_ids_round_trip() {
        for kind in [ServiceKind::Proxmox, ServiceKind::HomeAssistant, ServiceKind::TrueNas] {
            assert_eq!(ServiceKind::from_id(kind.id()), Some(kind));
        }
        assert_eq!(ServiceKind::Proxmox.id(), "proxmox");
        assert_eq!(ServiceKind::HomeAssistant.id(), "homeassistant");
        assert_eq!(ServiceKind::TrueNas.id(), "truenas");
        assert_eq!(ServiceKind::from_id("  ProxMox "), Some(ServiceKind::Proxmox));
        assert_eq!(ServiceKind::from_id("unknown"), None);
    }

    #[test]
    fn normalize_address_adds_scheme_and_default_port() {
        assert_eq!(normalize_address(ServiceKind::Proxmox, "192.168.1.10"), "https://192.168.1.10:8006");
        assert_eq!(normalize_address(ServiceKind::Proxmox, " pve.test "), "https://pve.test:8006");
        assert_eq!(normalize_address(ServiceKind::HomeAssistant, "homeassistant.local"), "http://homeassistant.local:8123");
        assert_eq!(normalize_address(ServiceKind::TrueNas, "nas.local"), "https://nas.local");

        // An explicit port is kept, the default is not appended twice.
        assert_eq!(normalize_address(ServiceKind::Proxmox, "pve.test:8443"), "https://pve.test:8443");
        assert_eq!(normalize_address(ServiceKind::HomeAssistant, "ha.test:80"), "http://ha.test:80");
        assert_eq!(normalize_address(ServiceKind::TrueNas, "nas.test:443"), "https://nas.test:443");

        // IPv6 and paths.
        assert_eq!(normalize_address(ServiceKind::Proxmox, "[::1]"), "https://[::1]:8006");
        assert_eq!(normalize_address(ServiceKind::HomeAssistant, "::1"), "http://[::1]:8123");
        assert_eq!(normalize_address(ServiceKind::HomeAssistant, "ha.test/profil"), "http://ha.test:8123/profil");

        // Anything with a scheme is left untouched (trailing slash included).
        for raw in ["https://pve.test:8006", "http://192.168.1.10:8006/", "HTTPS://nas.local/ui", "http://homeassistant.local:8123/"] {
            assert_eq!(normalize_address(ServiceKind::Proxmox, raw), raw);
            assert_eq!(normalize_address(ServiceKind::HomeAssistant, raw), raw);
            assert_eq!(normalize_address(ServiceKind::TrueNas, raw), raw);
        }
        assert_eq!(normalize_address(ServiceKind::Proxmox, "   "), "");
    }

    #[test]
    fn proxmox_password_creates_token_grants_auditor_and_stores_no_password() {
        let rec = Recording::new(vec![(TICKET_URL, 200, TICKET), (TOKEN_URL, 200, NEW_TOKEN), (ACL_URL, 200, r#"{"data":null}"#)]);
        let c = creds(ServiceKind::Proxmox, AuthMode::Password);
        let sign = sign_in(&c, &rec, "cardputer");
        let (config, note) = done(sign);
        assert_eq!(note, "");

        assert_eq!(config.kind, "proxmox");
        assert_eq!(config.name, "Lab");
        assert_eq!(config.url.as_deref(), Some("https://pve.test:8006"));
        assert_eq!(config.user.as_deref(), Some("root@pam"));
        assert_eq!(config.token.as_deref(), Some("token-secret-value"));
        assert_eq!(config.extra.get("token_name").and_then(Value::as_str), Some("zerolab-cardputer"));
        assert!(config.password.is_none());
        assert!(config.api_key.is_none());
        assert!(config.insecure);
        let json = serde_json::to_string(&config).unwrap();
        assert!(!json.contains("test-password"), "password leaked into config: {json}");
        assert!(!json.contains("PVE-TEST-TICKET"));

        let reqs = rec.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].url, "https://pve.test:8006/api2/json/access/ticket");
        let body = reqs[0].body.as_deref().unwrap();
        assert!(body.contains("username=root@pam"), "{body}");
        assert!(body.contains("password=test-password"), "{body}");
        assert!(!body.contains("otp="), "{body}");
        assert!(header(&reqs[0], "Content-Type").is_some_and(|v| v.starts_with("application/x-www-form-urlencoded")));
        assert!(reqs[0].cookie.is_none());
        assert!(reqs[0].insecure);

        assert_eq!(reqs[1].method, "POST");
        assert_eq!(reqs[1].url, "https://pve.test:8006/api2/json/access/users/root@pam/token/zerolab-cardputer");
        assert_eq!(reqs[1].cookie.as_deref(), Some("PVEAuthCookie=PVE-TEST-TICKET"));
        assert_eq!(header(&reqs[1], "CSRFPreventionToken"), Some("csrf-test-token"));
        assert_eq!(reqs[1].body.as_deref(), Some("privsep=1"));
        assert!(header(&reqs[1], "Authorization").is_none());

        assert_eq!(reqs[2].method, "PUT");
        assert_eq!(reqs[2].url, "https://pve.test:8006/api2/json/access/acl");
        assert_eq!(reqs[2].cookie.as_deref(), Some("PVEAuthCookie=PVE-TEST-TICKET"));
        assert_eq!(header(&reqs[2], "CSRFPreventionToken"), Some("csrf-test-token"));
        let acl = reqs[2].body.as_deref().unwrap();
        assert!(acl.contains("path=/"), "{acl}");
        assert!(acl.contains("roles=PVEAuditor"), "{acl}");
        assert!(acl.contains("tokens=root@pam!zerolab-cardputer"), "{acl}");
    }

    #[test]
    fn proxmox_tfa_asks_for_otp_then_sends_it() {
        let need = r#"{"data":{"NeedTFA":1}}"#;
        for answer in [need, r#"{"data":null}"#, r#"{"NeedTFA":true}"#] {
            let rec = Recording::new(vec![(TICKET_URL, 200, answer)]);
            let c = creds(ServiceKind::Proxmox, AuthMode::Password);
            assert!(matches!(sign_in(&c, &rec, "cardputer"), SignIn::NeedOtp), "answer {answer}");
            assert_eq!(rec.requests().len(), 1, "stops after the ticket request");
        }

        // With the OTP filled in, it is sent and the flow completes.
        let rec = Recording::new(vec![(TICKET_URL, 200, TICKET), (TOKEN_URL, 200, NEW_TOKEN), (ACL_URL, 200, r#"{"data":null}"#)]);
        let mut c = creds(ServiceKind::Proxmox, AuthMode::Password);
        c.otp = Some("123456".to_string());
        let (config, _) = done(sign_in(&c, &rec, "cardputer"));
        assert_eq!(config.token.as_deref(), Some("token-secret-value"));
        let reqs = rec.requests();
        assert!(reqs[0].body.as_deref().unwrap().contains("&otp=123456"));
    }

    #[test]
    fn proxmox_password_wrong_credentials_and_acl_refusal() {
        let rec = Recording::new(vec![(TICKET_URL, 401, r#"{"data":null}"#)]);
        let c = creds(ServiceKind::Proxmox, AuthMode::Password);
        match sign_in(&c, &rec, "cardputer") {
            SignIn::Failed(msg) => {
                assert!(msg.contains("authentication failed"), "{msg}");
                assert!(!msg.contains("test-password"), "{msg}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(rec.requests().len(), 1);

        // ACL refused: the token still works with the user's own rights and a note says so.
        let rec = Recording::new(vec![(TICKET_URL, 200, TICKET), (TOKEN_URL, 200, NEW_TOKEN), (ACL_URL, 403, "")]);
        let (config, note) = done(sign_in(&c, &rec, "cardputer"));
        assert_eq!(config.token.as_deref(), Some("token-secret-value"));
        assert_eq!(config.extra.get("token_name").and_then(Value::as_str), Some("zerolab-cardputer"));
        assert!(note.to_ascii_lowercase().contains("user"), "{note}");
        assert!(note.to_ascii_lowercase().contains("rights") || note.to_ascii_lowercase().contains("privileges"), "{note}");
        assert!(note.contains("PVEAuditor"), "{note}");
        assert_eq!(rec.requests().len(), 3);
    }

    #[test]
    fn proxmox_token_mode_validates_with_version() {
        let rec = Recording::new(vec![("/api2/json/version", 200, r#"{"data":{"version":"8.2.0"}}"#)]);
        let mut c = creds(ServiceKind::Proxmox, AuthMode::Token);
        c.user = "root@pam!zerolab-cardputer".to_string();
        c.secret = "stored-token-secret".to_string();
        let (config, note) = done(sign_in(&c, &rec, "cardputer"));
        assert_eq!(note, "");
        assert_eq!(config.kind, "proxmox");
        assert_eq!(config.url.as_deref(), Some("https://pve.test:8006"));
        assert_eq!(config.user.as_deref(), Some("root@pam"));
        assert_eq!(config.token.as_deref(), Some("stored-token-secret"));
        assert_eq!(config.extra.get("token_name").and_then(Value::as_str), Some("zerolab-cardputer"));
        let reqs = rec.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].url, "https://pve.test:8006/api2/json/version");
        assert_eq!(header(&reqs[0], "Authorization"), Some("PVEAPIToken=root@pam!zerolab-cardputer=stored-token-secret"));

        // Full token pasted in the secret field (user field empty).
        let rec = Recording::new(vec![("/api2/json/version", 200, r#"{"data":{"version":"8.2.0"}}"#)]);
        let mut c = creds(ServiceKind::Proxmox, AuthMode::Token);
        c.user = String::new();
        c.secret = "root@pam!pasted=full-token-secret".to_string();
        let (config, _) = done(sign_in(&c, &rec, "cardputer"));
        assert_eq!(config.user.as_deref(), Some("root@pam"));
        assert_eq!(config.extra.get("token_name").and_then(Value::as_str), Some("pasted"));
        assert_eq!(config.token.as_deref(), Some("full-token-secret"));
        assert_eq!(header(&rec.requests()[0], "Authorization"), Some("PVEAPIToken=root@pam!pasted=full-token-secret"));

        // A refused token and a malformed token.
        let rec = Recording::new(vec![("/api2/json/version", 401, "")]);
        let mut c = creds(ServiceKind::Proxmox, AuthMode::Token);
        c.user = "root@pam!zerolab-cardputer".to_string();
        c.secret = "stored-token-secret".to_string();
        match sign_in(&c, &rec, "cardputer") {
            SignIn::Failed(msg) => {
                assert!(msg.contains("authentication failed"), "{msg}");
                assert!(!msg.contains("stored-token-secret"), "{msg}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        let rec = Recording::new(vec![]);
        let mut c = creds(ServiceKind::Proxmox, AuthMode::Token);
        c.user = "root@pam".to_string();
        c.secret = "no-token-name".to_string();
        assert!(matches!(sign_in(&c, &rec, "cardputer"), SignIn::Failed(_)));
        assert!(rec.requests().is_empty());
    }

    #[test]
    fn truenas_password_creates_api_key_and_warns_about_plain_http() {
        let rec = Recording::new(vec![("/api/v2.0/api_key", 200, r#"{"id":1,"key":"1-test-api-key"}"#)]);
        let mut c = creds(ServiceKind::TrueNas, AuthMode::Password);
        c.address = "nas.test".to_string();
        c.user = "root".to_string();
        let (config, note) = done(sign_in(&c, &rec, "cardputer"));

        assert_eq!(config.kind, "truenas");
        assert_eq!(config.name, "Lab");
        assert_eq!(config.url.as_deref(), Some("https://nas.test"));
        assert_eq!(config.api_key.as_deref(), Some("1-test-api-key"));
        assert!(config.password.is_none());
        assert!(config.token.is_none());
        assert!(config.insecure);
        assert!(note.to_ascii_lowercase().contains("revoke"), "{note}");
        assert!(note.to_ascii_lowercase().contains("http"), "{note}");
        let json = serde_json::to_string(&config).unwrap();
        assert!(!json.contains("test-password"), "password leaked into config: {json}");

        let reqs = rec.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].url, "https://nas.test/api/v2.0/api_key");
        let expected_auth = format!("Basic {}", base64(b"root:test-password"));
        assert_eq!(header(&reqs[0], "Authorization"), Some(expected_auth.as_str()));
        assert!(header(&reqs[0], "Content-Type").is_some_and(|v| v.starts_with("application/json")));
        let body: Value = serde_json::from_str(reqs[0].body.as_deref().unwrap()).unwrap();
        assert_eq!(body["name"], "ZeroLab cardputer");
        assert_eq!(body["username"], "root");
        assert!(reqs[0].insecure);
    }

    #[test]
    fn truenas_token_mode_refuses_and_warns() {
        let rec = Recording::new(vec![("/api/v2.0/system/info", 200, r#"{"hostname":"nas"}"#)]);
        let mut c = creds(ServiceKind::TrueNas, AuthMode::Token);
        c.address = "nas.test".to_string();
        c.user = String::new();
        c.secret = "1-existing-key".to_string();
        let (config, note) = done(sign_in(&c, &rec, "cardputer"));
        assert_eq!(config.kind, "truenas");
        assert_eq!(config.api_key.as_deref(), Some("1-existing-key"));
        assert!(config.password.is_none());
        assert!(note.to_ascii_lowercase().contains("revoke"), "{note}");
        assert!(note.to_ascii_lowercase().contains("http"), "{note}");
        let reqs = rec.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].url, "https://nas.test/api/v2.0/system/info");
        assert_eq!(header(&reqs[0], "Authorization"), Some("Bearer 1-existing-key"));

        let rec = Recording::new(vec![("/api/v2.0/system/info", 403, "")]);
        match sign_in(&c, &rec, "cardputer") {
            SignIn::Failed(msg) => {
                assert!(msg.contains("authentication failed"), "{msg}");
                assert!(!msg.contains("1-existing-key"), "{msg}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }

        let rec = Recording::new(vec![]);
        c.secret = "  ".to_string();
        assert!(matches!(sign_in(&c, &rec, "cardputer"), SignIn::Failed(_)));
        assert!(rec.requests().is_empty());
    }

    #[test]
    fn truenas_refuses_plain_http_in_both_modes() {
        for mode in [AuthMode::Password, AuthMode::Token] {
            let rec = Recording::new(vec![]);
            let mut c = creds(ServiceKind::TrueNas, mode);
            c.address = "http://nas.test".to_string();
            match sign_in(&c, &rec, "cardputer") {
                SignIn::Failed(msg) => {
                    assert!(msg.contains("http://"), "{msg}");
                    assert!(msg.to_ascii_lowercase().contains("https"), "{msg}");
                }
                other => panic!("expected Failed, got {other:?}"),
            }
            assert!(rec.requests().is_empty(), "no request over plain http");
        }
    }

    #[test]
    fn homeassistant_requires_token_and_validates_it() {
        // password mode runs the login flow: with nothing answering it fails, and the password is not echoed
        let rec = Recording::new(vec![]);
        let mut c = creds(ServiceKind::HomeAssistant, AuthMode::Password);
        c.address = "homeassistant.local".to_string();
        c.secret = "pw-secret".to_string();
        match sign_in(&c, &rec, "cardputer") {
            SignIn::Failed(msg) => assert!(!msg.contains("pw-secret"), "{msg}"),
            other => panic!("expected Failed, got {other:?}"),
        }
        let c = creds(ServiceKind::HomeAssistant, AuthMode::Token);
        let _ = c;

        let rec = Recording::new(vec![("/api/", 200, r#"{"message":"API running."}"#)]);
        let mut c = creds(ServiceKind::HomeAssistant, AuthMode::Token);
        c.address = "homeassistant.local".to_string();
        c.user = String::new();
        c.secret = "long-lived-token".to_string();
        let (config, note) = done(sign_in(&c, &rec, "cardputer"));
        assert_eq!(note, "");
        assert_eq!(config.kind, "homeassistant");
        assert_eq!(config.name, "Lab");
        assert_eq!(config.url.as_deref(), Some("http://homeassistant.local:8123"));
        assert_eq!(config.token.as_deref(), Some("long-lived-token"));
        assert!(config.password.is_none());
        let reqs = rec.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].url, "http://homeassistant.local:8123/api/");
        assert_eq!(header(&reqs[0], "Authorization"), Some("Bearer long-lived-token"));

        let rec = Recording::new(vec![("/api/", 401, "")]);
        match sign_in(&c, &rec, "cardputer") {
            SignIn::Failed(msg) => {
                assert!(msg.contains("authentication failed"), "{msg}");
                assert!(!msg.contains("long-lived-token"), "{msg}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }

        let rec = Recording::new(vec![]);
        c.secret = "  ".to_string();
        assert!(matches!(sign_in(&c, &rec, "cardputer"), SignIn::Failed(_)));
        assert!(rec.requests().is_empty());
    }

    #[test]
    fn transport_errors_are_classified_and_secrets_redacted() {
        let mut c = creds(ServiceKind::Proxmox, AuthMode::Password);
        c.secret = "super-secret-password".to_string();
        c.otp = Some("654321".to_string());
        for (raw, expected) in [
            ("curl: (6) Could not resolve host: pve.test", "resolve"),
            ("curl: (7) Failed to connect to pve.test port 8006: Connection refused", "refused"),
            ("curl: (28) Operation timed out after 6000 milliseconds", "timed out"),
            ("curl: (60) SSL certificate problem: self-signed certificate", "TLS"),
        ] {
            match sign_in(&c, &Failing(raw), "cardputer") {
                SignIn::Failed(msg) => assert!(msg.contains(expected), "{raw} -> {msg}"),
                other => panic!("expected Failed for {raw}, got {other:?}"),
            }
        }

        // A transport error echoing the secrets must not leak them, whether it is kept verbatim
        // or replaced by a classified message.
        let leak = "weird proxy error for super-secret-password and 654321";
        match sign_in(&c, &Failing(leak), "cardputer") {
            SignIn::Failed(msg) => {
                assert!(!msg.contains("super-secret-password"), "{msg}");
                assert!(!msg.contains("654321"), "{msg}");
                assert!(msg.contains("***"), "{msg}");
                assert!(msg.contains("weird proxy error"), "{msg}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        for leak in ["curl: (7) refused super-secret-password", "curl: (28) timeout super-secret-password 654321"] {
            match sign_in(&c, &Failing(leak), "cardputer") {
                SignIn::Failed(msg) => {
                    assert!(!msg.contains("super-secret-password"), "{msg}");
                    assert!(!msg.contains("654321"), "{msg}");
                }
                other => panic!("expected Failed, got {other:?}"),
            }
        }

        // Credentials debug output hides both secrets.
        let debug = format!("{c:?}");
        assert!(!debug.contains("super-secret-password"), "{debug}");
        assert!(!debug.contains("654321"), "{debug}");

        // HTTP statuses keep useful wording and never echo a body containing the secret.
        let rec = Recording::new(vec![(TICKET_URL, 500, r#"{"echo":"super-secret-password"}"#)]);
        match sign_in(&c, &rec, "cardputer") {
            SignIn::Failed(msg) => {
                assert!(msg.contains("500"), "{msg}");
                assert!(!msg.contains("super-secret-password"), "{msg}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        let rec = Recording::new(vec![(TICKET_URL, 404, "")]);
        match sign_in(&c, &rec, "cardputer") {
            SignIn::Failed(msg) => assert!(msg.contains("not found"), "{msg}"),
            other => panic!("expected Failed, got {other:?}"),
        }
        let rec = Recording::new(vec![(TICKET_URL, 200, r#"not JSON with super-secret-password"#)]);
        match sign_in(&c, &rec, "cardputer") {
            SignIn::Failed(msg) => {
                assert!(!msg.contains("super-secret-password"), "{msg}");
                assert!(!msg.is_empty(), "{msg}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn missing_fields_and_name_fallbacks() {
        let rec = Recording::new(vec![]);
        let mut c = creds(ServiceKind::Proxmox, AuthMode::Password);
        c.user = "  ".to_string();
        assert!(matches!(sign_in(&c, &rec, "cardputer"), SignIn::Failed(_)));
        let mut c = creds(ServiceKind::Proxmox, AuthMode::Password);
        c.secret = String::new();
        assert!(matches!(sign_in(&c, &rec, "cardputer"), SignIn::Failed(_)));
        let mut c = creds(ServiceKind::TrueNas, AuthMode::Password);
        c.user = String::new();
        assert!(matches!(sign_in(&c, &rec, "cardputer"), SignIn::Failed(_)));
        let mut c = creds(ServiceKind::Proxmox, AuthMode::Password);
        c.address = "  ".to_string();
        assert!(matches!(sign_in(&c, &rec, "cardputer"), SignIn::Failed(_)));
        assert!(rec.requests().is_empty());

        // Empty name falls back to the kind id; empty device shortens the token name.
        let rec = Recording::new(vec![
            (TICKET_URL, 200, TICKET),
            ("/api2/json/access/users/root@pam/token/zerolab", 200, NEW_TOKEN),
            (ACL_URL, 200, r#"{"data":null}"#),
        ]);
        let mut c = creds(ServiceKind::Proxmox, AuthMode::Password);
        c.name = "  ".to_string();
        let (config, _) = done(sign_in(&c, &rec, "  "));
        assert_eq!(config.name, "proxmox");
        assert_eq!(config.extra.get("token_name").and_then(Value::as_str), Some("zerolab"));
    }

    #[test]
    fn base64_and_form_encoding_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(b"root:test-password"), "cm9vdDp0ZXN0LXBhc3N3b3Jk");
        assert_eq!(base64(&[0xff, 0x00, 0xab]), "/wCr");

        assert_eq!(form_encode("root@pam"), "root@pam");
        assert_eq!(form_encode("p@ss word&x=1%+é"), "p@ss+word%26x%3D1%25%2B%C3%A9");
        assert_eq!(form_encode("root@pam!zerolab-cardputer"), "root@pam!zerolab-cardputer");
        assert_eq!(form_encode("/"), "/");
    }
}
