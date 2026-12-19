//! Configuration: a JSON file that may contain `//` and `/* */` comments, read from
//! `$ZEROLAB_CONFIG`, `~/.config/zerolab/config.json` or `/etc/zerolab/config.json`, then
//! completed by a sibling `services.json`. A bad widget becomes an error tile, not a failed load.
use crate::widget::{Widget, WidgetState};
use crate::widgets::adguard::AdGuard;
use crate::widgets::docker::Docker;
use crate::widgets::homeassistant::HomeAssistant;
use crate::widgets::pihole::PiHole;
use crate::widgets::proxmox::Proxmox;
use crate::widgets::qbittorrent::Qbittorrent;
use crate::widgets::requests::{RequestKind, Requests};
use crate::widgets::servarr::{Prowlarr, Servarr, ServarrKind};
use crate::widgets::speedtest::Speedtest;
use crate::widgets::tcp::TcpCheck;
use crate::widgets::tcp_http::HttpCheck;
use crate::widgets::tls_cert::TlsCert;
use crate::widgets::truenas::TrueNas;
use crate::widgets::uptime_kuma::UptimeKuma;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const DEFAULT_LANGUAGE: &str = "en";
const DEFAULT_THEME: &str = "dark";
const DEFAULT_LAYOUT: &str = "grid";
const DEFAULT_INTERVAL_S: u64 = 15;

fn default_language() -> String {
    DEFAULT_LANGUAGE.to_string()
}

fn default_theme() -> String {
    DEFAULT_THEME.to_string()
}

fn default_layout() -> String {
    DEFAULT_LAYOUT.to_string()
}

fn default_true() -> bool {
    true
}

fn default_interval() -> u64 {
    DEFAULT_INTERVAL_S
}

/// Top-level dashboard configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub widgets: Vec<WidgetConfig>,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_layout")]
    pub layout: String,
}

impl Default for Config {
    fn default() -> Self {
        Self { widgets: Vec::new(), language: default_language(), theme: default_theme(), layout: default_layout() }
    }
}

/// One service described in `config.json` or `services.json`. Unknown fields are kept in `extra`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetConfig {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
    /// Accept self-signed certificates by default (`curl -k`).
    #[serde(default = "default_true")]
    pub insecure: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<String>,
    #[serde(default = "default_interval")]
    pub interval_s: u64,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for WidgetConfig {
    fn default() -> Self {
        Self {
            kind: String::new(),
            name: String::new(),
            url: None,
            user: None,
            password: None,
            token: None,
            api_key: None,
            api_version: None,
            insecure: true,
            entities: Vec::new(),
            interval_s: DEFAULT_INTERVAL_S,
            extra: serde_json::Map::new(),
        }
    }
}

/// A configured widget: either ready to poll, or a ready-made error tile (`config error: ...`).
pub struct WidgetSlot {
    pub name: String,
    pub kind: String,
    pub interval_s: u64,
    pub outcome: Result<Box<dyn Widget>, WidgetState>,
}

impl WidgetSlot {
    /// The error tile when this widget could not be built.
    pub fn error(&self) -> Option<&WidgetState> {
        self.outcome.as_ref().err()
    }
}

/// Why a configuration file could not be loaded.
#[derive(Debug)]
pub enum ConfigError {
    NotFound(Vec<PathBuf>),
    Io { path: PathBuf, source: io::Error },
    Json { path: PathBuf, message: String },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(paths) => {
                let tried = paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
                write!(f, "no config file found (tried: {tried})")
            }
            Self::Io { path, source } => {
                let path = path.display();
                write!(f, "{path}: {source}")
            }
            Self::Json { path, message } => {
                let path = path.display();
                write!(f, "{path}: {message}")
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Remove `//` and `/* */` comments while leaving string literals untouched.
pub fn strip_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut start = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
        } else if b == b'"' {
            in_string = true;
            i += 1;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            out.push_str(&input[start..i]);
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            start = i;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            out.push_str(&input[start..i]);
            i += 2;
            let mut newlines = 0usize;
            while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                if bytes[i] == b'\n' {
                    newlines += 1;
                }
                i += 1;
            }
            if i < bytes.len() {
                i += 2;
            }
            for _ in 0..newlines {
                out.push('\n');
            }
            start = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&input[start..]);
    out
}

/// Fields that may be omitted in `services.json` (and in `config.json`).
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialConfig {
    widgets: Option<Vec<WidgetConfig>>,
    language: Option<String>,
    theme: Option<String>,
    layout: Option<String>,
}

impl PartialConfig {
    fn apply(self, config: &mut Config) {
        if let Some(widgets) = self.widgets {
            config.widgets.extend(widgets);
        }
        if let Some(language) = self.language {
            config.language = language;
        }
        if let Some(theme) = self.theme {
            config.theme = theme;
        }
        if let Some(layout) = self.layout {
            config.layout = layout;
        }
    }
}

fn parse_partial(text: &str) -> Result<PartialConfig, serde_json::Error> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let cleaned = strip_comments(text);
    serde_json::from_str(&cleaned)
}

/// Parse a configuration string (comments allowed).
pub fn parse_config(text: &str) -> Result<Config, serde_json::Error> {
    let partial = parse_partial(text)?;
    let mut config = Config::default();
    partial.apply(&mut config);
    Ok(config)
}

fn read_partial(path: &Path) -> Result<PartialConfig, ConfigError> {
    let text = fs::read_to_string(path).map_err(|source| ConfigError::Io { path: path.to_path_buf(), source })?;
    parse_partial(&text).map_err(|e| ConfigError::Json { path: path.to_path_buf(), message: e.to_string() })
}

fn build_search_paths(env_config: Option<&OsStr>, home: Option<&OsStr>) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(3);
    if let Some(value) = env_config.filter(|v| !v.is_empty()) {
        paths.push(PathBuf::from(value));
    }
    if let Some(home) = home.filter(|v| !v.is_empty()) {
        paths.push(PathBuf::from(home).join(".config/zerolab/config.json"));
    }
    paths.push(PathBuf::from("/etc/zerolab/config.json"));
    paths
}

/// Search order: `$ZEROLAB_CONFIG`, `~/.config/zerolab/config.json`, `/etc/zerolab/config.json`.
pub fn search_paths() -> Vec<PathBuf> {
    build_search_paths(std::env::var_os("ZEROLAB_CONFIG").as_deref(), std::env::var_os("HOME").as_deref())
}

fn first_existing(paths: &[PathBuf]) -> Option<PathBuf> {
    paths.iter().find(|p| p.is_file()).cloned()
}

/// Directory holding `services.json` for a given config file (the same directory).
pub fn services_path(config_path: &Path) -> PathBuf {
    config_path.with_file_name("services.json")
}

/// Load the first existing configuration file and merge its sibling `services.json` after it.
pub fn load_config() -> Result<Config, ConfigError> {
    let paths = search_paths();
    let path = first_existing(&paths).ok_or(ConfigError::NotFound(paths))?;
    load_from(&path)
}

/// Load `path`, then append the sibling `services.json` when present (it may also override
/// `language`, `theme` and `layout`).
pub fn load_from(path: &Path) -> Result<Config, ConfigError> {
    let partial = read_partial(path)?;
    let mut config = Config::default();
    partial.apply(&mut config);

    let services = services_path(path);
    if services != path && services.is_file() {
        let extra = read_partial(&services)?;
        extra.apply(&mut config);
    }
    Ok(config)
}

fn config_error(name: &str, reason: &str) -> WidgetState {
    WidgetState::down(format!("config error: {name}: {reason}"))
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// `None`/empty selects the v6 API; `5` and `6` accept an optional leading `v`.
fn parse_pihole_version(value: Option<&str>) -> Result<u8, String> {
    let Some(raw) = non_empty(value) else {
        return Ok(6);
    };
    let cleaned = raw.strip_prefix('v').or_else(|| raw.strip_prefix('V')).unwrap_or(raw);
    match cleaned {
        "5" => Ok(5),
        "6" => Ok(6),
        _ => Err(format!("bad api_version \"{raw}\" (expected 5 or 6)")),
    }
}

fn parse_port(text: &str) -> Option<u16> {
    let port: u16 = text.trim().parse().ok()?;
    (port != 0).then_some(port)
}

fn port_from_json(value: &serde_json::Value) -> Option<u16> {
    match value {
        serde_json::Value::Number(n) => n.as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p != 0),
        serde_json::Value::String(s) => parse_port(s),
        _ => None,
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

/// `host:port`, `[::1]:port` or `tcp://host:port` -> `(host, port)`.
fn parse_host_port(raw: &str) -> Option<(String, u16)> {
    let s = strip_tcp_scheme(raw);
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        (host, after.strip_prefix(':')?)
    } else {
        s.rsplit_once(':')?
    };
    let host = host.trim();
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return None;
    }
    Some((host.to_string(), parse_port(port)?))
}

/// A pasted public status page URL (`http://kuma:3001/status/home`) -> (base, slug).
fn split_kuma_status_url(raw: &str) -> Option<(&str, &str)> {
    let raw = raw.trim();
    let scheme_end = raw.find("://")? + 3;
    let host_end = raw[scheme_end..].find('/')? + scheme_end;
    let path = raw[host_end..].trim_end_matches('/');
    let slug = path.strip_prefix("/status/").or_else(|| path.strip_prefix("/status-page/"))?.trim_matches('/');
    if slug.is_empty() || slug.contains('/') {
        return None;
    }
    Some((&raw[..host_end], slug))
}

impl WidgetConfig {
    fn effective_name(&self) -> &str {
        if !self.name.trim().is_empty() {
            return self.name.trim();
        }
        let kind = self.kind.trim();
        if kind.is_empty() {
            "widget"
        } else {
            kind
        }
    }

    fn required_url(&self, name: &str) -> Result<&str, WidgetState> {
        non_empty(self.url.as_deref()).ok_or_else(|| config_error(name, "missing url"))
    }

    fn required_password(&self, name: &str) -> Result<&str, WidgetState> {
        non_empty(self.password.as_deref()).ok_or_else(|| config_error(name, "missing password"))
    }

    /// Optional named page (`"page": "Réseau"`): a trimmed, non-empty string. Absent, blank or non-string values mean
    /// the widget takes part in automatic pagination; unknown extra fields are kept untouched for serialization.
    pub fn page_name(&self) -> Option<&str> {
        self.extra_text("page")
    }

    fn extra_text(&self, key: &str) -> Option<&str> {
        self.extra.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty())
    }

    /// `actions: true` opts a widget into its actions; absent and `false` keep them disabled.
    fn allow_actions(&self, name: &str) -> Result<bool, WidgetState> {
        match self.extra.get("actions") {
            None | Some(serde_json::Value::Null) => Ok(false),
            Some(serde_json::Value::Bool(enabled)) => Ok(*enabled),
            Some(_) => Err(config_error(name, "bad actions (expected true or false)")),
        }
    }

    fn build(&self, name: &str, kind: &str) -> Result<Box<dyn Widget>, WidgetState> {
        match kind.to_ascii_lowercase().as_str() {
            "http" => {
                let url = self.required_url(name)?;

                fn text_field(
                    extra: &serde_json::Map<String, serde_json::Value>,
                    key: &str,
                    name: &str,
                ) -> Result<Option<String>, WidgetState> {
                    match extra.get(key) {
                        None | Some(serde_json::Value::Null) => Ok(None),
                        Some(serde_json::Value::String(s)) => Ok(Some(s.clone())),
                        Some(_) => Err(config_error(name, &format!("bad {key} (expected string)"))),
                    }
                }

                fn number_field(
                    extra: &serde_json::Map<String, serde_json::Value>,
                    key: &str,
                    name: &str,
                ) -> Result<Option<f64>, WidgetState> {
                    match extra.get(key) {
                        None | Some(serde_json::Value::Null) => Ok(None),
                        Some(serde_json::Value::Number(n)) => match n.as_f64() {
                            Some(value) if value.is_finite() => Ok(Some(value)),
                            _ => Err(config_error(name, &format!("bad {key} (expected a finite number)"))),
                        },
                        Some(_) => Err(config_error(name, &format!("bad {key} (expected number)"))),
                    }
                }

                let json_path = match text_field(&self.extra, "json_path", name)? {
                    Some(raw) => {
                        let path = raw.trim();
                        if path.is_empty() {
                            return Err(config_error(name, "bad json_path (empty)"));
                        }
                        crate::widgets::tcp_http::parse_json_path(path)
                            .map_err(|why| config_error(name, &format!("bad json_path \"{path}\": {why}")))?;
                        Some(path.to_string())
                    }
                    None => None,
                };
                let label = match text_field(&self.extra, "label", name)? {
                    Some(raw) => {
                        let label = raw.trim();
                        if label.is_empty() {
                            None
                        } else {
                            Some(label.to_string())
                        }
                    }
                    None => None,
                };
                let unit = match text_field(&self.extra, "unit", name)? {
                    Some(unit) if !unit.is_empty() => Some(unit),
                    _ => None,
                };
                let body = text_field(&self.extra, "body", name)?;
                let contains = text_field(&self.extra, "contains", name)?;
                let match_json = self.extra.get("match_json").cloned();

                let expect_status = match self.extra.get("expect_status") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(serde_json::Value::Number(n)) => match n.as_u64() {
                        Some(code) if (100..=599).contains(&code) => Some(code as u16),
                        _ => return Err(config_error(name, "bad expect_status (expected an HTTP code 100-599)")),
                    },
                    Some(_) => return Err(config_error(name, "bad expect_status (expected an HTTP code 100-599)")),
                };

                let method: &'static str = match self.extra.get("method") {
                    None | Some(serde_json::Value::Null) => "GET",
                    Some(serde_json::Value::String(s)) => match s.trim().to_ascii_uppercase().as_str() {
                        "GET" => "GET",
                        "POST" => "POST",
                        "HEAD" => "HEAD",
                        _ => {
                            return Err(config_error(name, &format!("bad method \"{}\" (expected GET, POST or HEAD)", s.trim())));
                        }
                    },
                    Some(_) => return Err(config_error(name, "bad method (expected GET, POST or HEAD)")),
                };

                let headers = match self.extra.get("headers") {
                    None | Some(serde_json::Value::Null) => Vec::new(),
                    Some(serde_json::Value::Object(map)) => {
                        let mut headers = Vec::with_capacity(map.len());
                        for (raw_name, value) in map {
                            let header_name = raw_name.trim();
                            if header_name.is_empty() {
                                return Err(config_error(name, "bad headers: empty header name"));
                            }
                            if header_name.chars().any(char::is_control) {
                                return Err(config_error(name, "bad headers: control character in header name"));
                            }
                            match value {
                                serde_json::Value::String(value) => {
                                    if value.chars().any(char::is_control) {
                                        return Err(config_error(
                                            name,
                                            &format!("bad headers: control character in value for \"{header_name}\""),
                                        ));
                                    }
                                    headers.push((header_name.to_string(), value.clone()));
                                }
                                _ => {
                                    return Err(config_error(name, &format!("bad headers: value for \"{header_name}\" must be a string")));
                                }
                            }
                        }
                        headers
                    }
                    Some(_) => return Err(config_error(name, "bad headers (expected object of name->string)")),
                };

                let warn_above = number_field(&self.extra, "warn_above", name)?;
                let warn_below = number_field(&self.extra, "warn_below", name)?;
                let down_above = number_field(&self.extra, "down_above", name)?;
                let down_below = number_field(&self.extra, "down_below", name)?;
                if json_path.is_none() {
                    for (key, value) in
                        [("warn_above", warn_above), ("warn_below", warn_below), ("down_above", down_above), ("down_below", down_below)]
                    {
                        if value.is_some() {
                            return Err(config_error(name, &format!("{key} requires json_path")));
                        }
                    }
                }

                Ok(Box::new(HttpCheck {
                    name: name.to_string(),
                    url: url.to_string(),
                    json_path,
                    label,
                    unit,
                    expect_status,
                    method,
                    headers,
                    body,
                    warn_above,
                    warn_below,
                    down_above,
                    down_below,
                    contains,
                    match_json,
                }))
            }
            "pihole" => {
                let url = self.required_url(name)?;
                // v5 holds the API token in `password`; accept `token` as a fallback.
                let password = non_empty(self.password.as_deref())
                    .or_else(|| non_empty(self.token.as_deref()))
                    .ok_or_else(|| config_error(name, "missing password"))?;
                let api_version = parse_pihole_version(self.api_version.as_deref()).map_err(|why| config_error(name, &why))?;
                let allow_actions = self.allow_actions(name)?;
                Ok(Box::new(PiHole {
                    name: name.to_string(),
                    url: url.to_string(),
                    password: password.to_string(),
                    api_version,
                    insecure: self.insecure,
                    allow_actions,
                }))
            }
            "adguard" => {
                let url = self.required_url(name)?;
                let password = self.required_password(name)?;
                let allow_actions = self.allow_actions(name)?;
                Ok(Box::new(AdGuard {
                    name: name.to_string(),
                    url: url.to_string(),
                    username: self.user.as_deref().unwrap_or("").trim().to_string(),
                    password: password.to_string(),
                    insecure: self.insecure,
                    allow_actions,
                }))
            }
            "docker" => {
                let url = self.required_url(name)?;
                Ok(Box::new(Docker { name: name.to_string(), url: url.to_string() }))
            }
            "uptime_kuma" | "uptime-kuma" => {
                let raw_url = self.required_url(name)?;
                let (url, slug) = match self.extra_text("slug") {
                    Some(slug) => (raw_url, slug.to_string()),
                    None => match split_kuma_status_url(raw_url) {
                        Some((base, slug)) => (base, slug.to_string()),
                        None => return Err(config_error(name, "missing slug")),
                    },
                };
                Ok(Box::new(UptimeKuma { name: name.to_string(), url: url.to_string(), slug }))
            }
            "tcp" => {
                let (host, port) = if let Some(raw) = non_empty(self.url.as_deref()) {
                    if let Some(parsed) = parse_host_port(raw) {
                        parsed
                    } else if let Some(port) = self.extra.get("port").and_then(port_from_json) {
                        let host = strip_tcp_scheme(raw);
                        if host.is_empty() || host.contains(':') || host.contains('/') || host.chars().any(char::is_whitespace) {
                            return Err(config_error(name, "bad tcp url (expected host:port)"));
                        }
                        (host.to_string(), port)
                    } else {
                        return Err(config_error(name, "bad tcp url (expected host:port)"));
                    }
                } else {
                    let host = self.extra_text("host").ok_or_else(|| config_error(name, "missing url"))?.to_string();
                    let port = self.extra.get("port").and_then(port_from_json).ok_or_else(|| config_error(name, "missing or bad port"))?;
                    (host, port)
                };
                Ok(Box::new(TcpCheck { name: name.to_string(), host, port }))
            }
            "proxmox" => {
                let url = self.required_url(name)?;
                let user = non_empty(self.user.as_deref()).ok_or_else(|| config_error(name, "missing user (USER@REALM)"))?;
                let token_name = self.extra_text("token_name").ok_or_else(|| config_error(name, "missing token_name"))?;
                let secret = non_empty(self.token.as_deref()).ok_or_else(|| config_error(name, "missing token (the secret)"))?;
                let mut w = Proxmox::new(name, url, user, token_name, secret);
                w.insecure = self.insecure;
                Ok(Box::new(w))
            }
            "homeassistant" => {
                let url = self.required_url(name)?;
                let token = non_empty(self.token.as_deref()).ok_or_else(|| config_error(name, "missing token"))?;
                Ok(Box::new(HomeAssistant {
                    name: name.to_string(),
                    url: url.to_string(),
                    token: token.to_string(),
                    entities: self.entities.clone(),
                    insecure: self.insecure,
                }))
            }
            "speedtest" => {
                let url = self.required_url(name)?;
                let token = non_empty(self.token.as_deref()).ok_or_else(|| config_error(name, "missing token"))?;
                let min_down_mbps = self.extra.get("min_down_mbps").and_then(|v| v.as_f64());
                Ok(Box::new(Speedtest {
                    name: name.to_string(),
                    url: url.to_string(),
                    token: token.to_string(),
                    insecure: self.insecure,
                    min_down_mbps,
                }))
            }
            "tls_cert" => {
                let mut hosts: Vec<String> = self
                    .extra
                    .get("hosts")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|h| h.as_str()).map(str::trim).filter(|h| !h.is_empty()).map(String::from).collect())
                    .unwrap_or_default();
                if let Some(u) = non_empty(self.url.as_deref()) {
                    hosts.push(u.to_string());
                }
                if hosts.is_empty() {
                    return Err(config_error(name, "missing url or hosts"));
                }
                let days = |k: &str, d: u32| self.extra.get(k).and_then(|v| v.as_u64()).map_or(d, |n| n as u32);
                Ok(Box::new(TlsCert { name: name.to_string(), hosts, warn_days: days("warn_days", 21), down_days: days("down_days", 7) }))
            }
            "truenas" => {
                let url = self.required_url(name)?;
                let key = non_empty(self.api_key.as_deref()).ok_or_else(|| config_error(name, "missing api_key"))?;
                let mut w = TrueNas::new(name, url, key);
                w.insecure = self.insecure;
                Ok(Box::new(w))
            }
            "sonarr" | "radarr" | "lidarr" | "readarr" => {
                let url = self.required_url(name)?;
                let api_key = non_empty(self.api_key.as_deref()).ok_or_else(|| config_error(name, "missing api_key"))?;
                let kind = ServarrKind::parse(kind).ok_or_else(|| config_error(name, &format!("unknown type \"{kind}\"")))?;
                Ok(Box::new(Servarr {
                    kind,
                    name: name.to_string(),
                    url: url.to_string(),
                    api_key: api_key.to_string(),
                    insecure: self.insecure,
                }))
            }
            "prowlarr" => {
                let url = self.required_url(name)?;
                let api_key = non_empty(self.api_key.as_deref()).ok_or_else(|| config_error(name, "missing api_key"))?;
                Ok(Box::new(Prowlarr {
                    name: name.to_string(),
                    url: url.to_string(),
                    api_key: api_key.to_string(),
                    insecure: self.insecure,
                }))
            }
            "qbittorrent" => {
                let url = self.required_url(name)?;
                let password = self.required_password(name)?;
                let allow_actions = self.allow_actions(name)?;
                Ok(Box::new(Qbittorrent {
                    name: name.to_string(),
                    url: url.to_string(),
                    username: non_empty(self.user.as_deref()).unwrap_or("admin").to_string(),
                    password: password.to_string(),
                    insecure: self.insecure,
                    allow_actions,
                }))
            }
            "jellyseerr" | "overseerr" => {
                let url = self.required_url(name)?;
                let api_key = non_empty(self.api_key.as_deref()).ok_or_else(|| config_error(name, "missing api_key"))?;
                let kind = RequestKind::parse(kind).ok_or_else(|| config_error(name, &format!("unknown type \"{kind}\"")))?;
                Ok(Box::new(Requests {
                    kind,
                    name: name.to_string(),
                    url: url.to_string(),
                    api_key: api_key.to_string(),
                    insecure: self.insecure,
                }))
            }
            _ => Err(config_error(name, &format!("unknown type \"{kind}\""))),
        }
    }

    fn resolve(&self) -> WidgetSlot {
        let name = self.effective_name().to_string();
        let kind = self.kind.trim().to_string();
        let outcome: Result<Box<dyn Widget>, WidgetState> =
            if kind.is_empty() { Err(config_error(&name, "missing type")) } else { self.build(&name, &kind) };
        WidgetSlot { name, kind, interval_s: self.interval_s, outcome }
    }
}

/// Turn every configured widget into a pollable widget or an error tile (`config error: ...`).
pub fn resolve_widgets(config: &Config) -> Vec<WidgetSlot> {
    config.widgets.iter().map(WidgetConfig::resolve).collect()
}

#[derive(Serialize)]
struct ServicesFile<'a> {
    widgets: &'a [WidgetConfig],
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn create_temp(dir: &Path, file_name: &OsStr) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    for _ in 0..100 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut name = OsString::from(".");
        name.push(file_name);
        name.push(format!(".tmp.{pid}.{seq}"));
        let path = dir.join(name);
        match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not create a temporary file"))
}

/// Write `widgets` to a `services.json`-shaped file atomically (temporary file in the same
/// directory, mode 0600, then rename). Missing parent directories are created in mode 0700.
pub fn write_services(path: &Path, widgets: &[WidgetConfig]) -> io::Result<()> {
    let file_name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    if !dir.exists() {
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
    }

    let mut bytes = serde_json::to_vec_pretty(&ServicesFile { widgets }).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    bytes.push(b'\n');

    let (tmp, mut file) = create_temp(dir, file_name)?;
    let written = file.write_all(&bytes).and_then(|()| file.set_permissions(Permissions::from_mode(0o600))).and_then(|()| file.sync_all());
    drop(file);

    let result = match written {
        Ok(()) => fs::rename(&tmp, path),
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Ok(parent) = File::open(dir) {
        let _ = parent.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Fake, Http, Request, Response};
    use crate::widget::Health;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicU64;
    use std::sync::Mutex;

    static TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("zerolab-config-{}-{id}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn sample_widget(kind: &str, name: &str, url: Option<&str>) -> WidgetConfig {
        WidgetConfig { kind: kind.into(), name: name.into(), url: url.map(str::to_string), ..WidgetConfig::default() }
    }

    /// Answers like `Fake` and records every request.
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

    #[test]
    fn strip_comments_keeps_strings_and_markers() {
        let input = r#"{
            // full line comment
            "url": "http://router.test/a//b/*c*/", // trailing comment
            /* block
               comment */
            "name": "quote \"// still inside\" /* too */",
            "n": 1
        }"#;
        let stripped = strip_comments(input);
        assert!(stripped.contains(r#""url": "http://router.test/a//b/*c*/""#));
        assert!(stripped.contains(r#""name": "quote \"// still inside\" /* too */""#));
        assert!(!stripped.contains("full line comment"));
        assert!(!stripped.contains("trailing comment"));
        assert!(!stripped.contains("block"));
        assert!(stripped.contains("\"n\": 1"));

        let parsed: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(parsed["url"], "http://router.test/a//b/*c*/");

        let no_newline = strip_comments("{\"a\":1}// tail");
        assert_eq!(no_newline, "{\"a\":1}");
        let unclosed = strip_comments("{\"a\":1}/* never closed");
        assert_eq!(unclosed, "{\"a\":1}");
    }

    #[test]
    fn parse_config_with_comments_defaults_and_extra_fields() {
        let text = r#"{
            // dashboard settings
            "language": "fr",
            "theme": "dark",
            /* layout chosen on the device */
            "layout": "list",
            "widgets": [
                {
                    "type": "http",
                    "name": "Router",
                    "url": "http://router.test/status?next=http://other.test//x",
                    "user": "admin",
                    "password": "example-password",
                    "token": "example-token",
                    "api_key": "example-key",
                    "api_version": "v6",
                    "entities": ["sensor.one", "sensor.two"],
                    "interval_s": 30,
                    "insecure": false,
                    "note": "kept when re-serialized"
                },
                {
                    "type": "http",
                    "name": "NAS // /* literal */",
                    "url": "http://nas.test/health"
                }
            ]
        }"#;
        let config = parse_config(text).unwrap();
        assert_eq!(config.language, "fr");
        assert_eq!(config.theme, "dark");
        assert_eq!(config.layout, "list");
        assert_eq!(config.widgets.len(), 2);

        let first = &config.widgets[0];
        assert_eq!(first.kind, "http");
        assert_eq!(first.name, "Router");
        assert_eq!(first.url.as_deref(), Some("http://router.test/status?next=http://other.test//x"));
        assert_eq!(first.user.as_deref(), Some("admin"));
        assert_eq!(first.password.as_deref(), Some("example-password"));
        assert_eq!(first.token.as_deref(), Some("example-token"));
        assert_eq!(first.api_key.as_deref(), Some("example-key"));
        assert_eq!(first.api_version.as_deref(), Some("v6"));
        assert_eq!(first.entities, vec!["sensor.one", "sensor.two"]);
        assert_eq!(first.interval_s, 30);
        assert!(!first.insecure);
        assert_eq!(first.extra.get("note").and_then(|v| v.as_str()), Some("kept when re-serialized"));

        let second = &config.widgets[1];
        assert_eq!(second.name, "NAS // /* literal */");
        assert!(second.insecure, "insecure defaults to true");
        assert_eq!(second.interval_s, 15, "interval_s defaults to 15");
        assert!(second.entities.is_empty());
    }

    #[test]
    fn parse_config_defaults_and_errors() {
        let config = parse_config("\u{feff}{}").unwrap();
        assert!(config.widgets.is_empty());
        assert_eq!(config.language, "en");
        assert_eq!(config.theme, "dark");
        assert_eq!(config.layout, "grid");

        assert!(parse_config("{ \"widgets\": [ ").is_err());
        assert!(parse_config("{\"widgets\": \"nope\"}").is_err());
    }

    #[test]
    fn resolve_widgets_valid_and_error_tiles() {
        let config = Config {
            widgets: vec![
                sample_widget("http", "Router", Some("http://host.test/up")),
                sample_widget("carrier_pigeon", "Bird", Some("http://host.test/x")),
                sample_widget("http", "No URL", None),
                sample_widget("http", "", Some("   ")),
                WidgetConfig { kind: "http".into(), url: Some("http://host.test/again".into()), ..WidgetConfig::default() },
                WidgetConfig::default(),
            ],
            ..Config::default()
        };
        let mut slots = resolve_widgets(&config);
        assert_eq!(slots.len(), 6);

        let ok = &mut slots[0];
        assert_eq!(ok.name, "Router");
        let fake = Fake(vec![("/up", 200, "ok")]);
        let widget = ok.outcome.as_mut().expect("http widget is valid");
        assert_eq!(widget.name(), "Router");
        assert_eq!(widget.fetch(&fake).health, Health::Ok);

        for (index, expected) in [(1, "unknown type"), (2, "missing url"), (3, "missing url"), (5, "missing type")] {
            let err = slots[index].error().expect("invalid widget becomes an error tile");
            assert_eq!(err.health, Health::Down);
            assert!(err.detail.starts_with("config error: "), "detail was {:?}", err.detail);
            assert!(err.detail.contains(expected), "detail {:?} should contain {expected:?}", err.detail);
        }
        assert!(slots[1].error().unwrap().detail.contains("Bird"));
        assert_eq!(slots[1].error().unwrap().detail, "config error: Bird: unknown type \"carrier_pigeon\"");

        // Missing name falls back to kind, and empty url with no name still names kind.
        let unnamed = slots[4].outcome.as_ref().expect("valid unnamed http widget");
        assert_eq!(unnamed.name(), "http");
        assert_eq!(slots[3].name, "http");
        assert_eq!(slots[3].error().unwrap().detail, "config error: http: missing url");
        assert_eq!(slots[5].name, "widget");
    }

    #[test]
    fn search_paths_order_and_first_existing() {
        let temp = TempDir::new("search");
        let env_path = temp.path().join("custom.json");
        let home_dir = temp.path().join("home");
        let paths = build_search_paths(Some(env_path.as_os_str()), Some(home_dir.as_os_str()));
        assert_eq!(paths.len(), 3);
        assert_eq!(paths[0], env_path);
        assert_eq!(paths[1], home_dir.join(".config/zerolab/config.json"));
        assert_eq!(paths[2], PathBuf::from("/etc/zerolab/config.json"));

        let no_env = build_search_paths(Some(OsStr::new("")), Some(OsStr::new("")));
        assert_eq!(no_env, vec![PathBuf::from("/etc/zerolab/config.json")]);

        assert_eq!(first_existing(&paths), None);
        fs::create_dir_all(home_dir.join(".config/zerolab")).unwrap();
        let home_config = home_dir.join(".config/zerolab/config.json");
        fs::write(&home_config, "{}").unwrap();
        assert_eq!(first_existing(&paths), Some(home_config.clone()));
        fs::write(&env_path, "{}").unwrap();
        assert_eq!(first_existing(&paths), Some(env_path));
    }

    #[test]
    fn load_from_merges_services_after_config() {
        let temp = TempDir::new("merge");
        let config_path = temp.path().join("config.json");
        fs::write(
            &config_path,
            r#"{
                // base settings
                "language": "fr",
                "theme": "light",
                "layout": "grid",
                "widgets": [
                    { "type": "http", "name": "Router", "url": "http://router.test/status" }
                ]
            }"#,
        )
        .unwrap();
        fs::write(
            temp.path().join("services.json"),
            r#"{
                "theme": "dark",
                /* wizard-added services */
                "widgets": [
                    { "type": "http", "name": "NAS", "url": "http://nas.test/health" },
                    { "type": "unknown", "name": "Mystery", "url": "http://mystery.test", "password": "example" }
                ]
            }"#,
        )
        .unwrap();

        let config = load_from(&config_path).unwrap();
        assert_eq!(config.language, "fr");
        assert_eq!(config.theme, "dark", "services.json overrides theme when set");
        assert_eq!(config.layout, "grid");
        assert_eq!(config.widgets.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(), ["Router", "NAS", "Mystery"]);

        let slots = resolve_widgets(&config);
        assert_eq!(slots[0].name, "Router");
        assert!(slots[0].outcome.is_ok());
        assert_eq!(slots[1].name, "NAS");
        assert!(slots[1].outcome.is_ok());
        assert!(slots[2].error().unwrap().detail.starts_with("config error: Mystery: unknown type"));
    }

    #[test]
    fn load_from_without_services_and_same_path() {
        let temp = TempDir::new("alone");
        let config_path = temp.path().join("config.json");
        fs::write(&config_path, r#"{"widgets":[]}"#).unwrap();
        let config = load_from(&config_path).unwrap();
        assert_eq!(config.language, "en");
        assert!(config.widgets.is_empty());

        // Pointing directly at services.json must not load the same widgets twice.
        let services = temp.path().join("services.json");
        fs::write(&services, r#"{"widgets":[{"type":"http","name":"One","url":"http://one.test"}]}"#).unwrap();
        let config = load_from(&services).unwrap();
        assert_eq!(config.widgets.len(), 1);
        assert_eq!(services_path(&services), services);
        assert_eq!(services_path(&config_path), services);

        let err = load_from(&temp.path().join("missing.json")).unwrap_err();
        assert!(matches!(err, ConfigError::Io { .. }));
        assert!(err.to_string().contains("missing.json"));

        fs::write(&config_path, "{ not json").unwrap();
        let err = load_from(&config_path).unwrap_err();
        assert!(matches!(err, ConfigError::Json { .. }));
        assert!(err.to_string().contains("config.json"));
    }

    #[test]
    fn write_services_is_private_and_atomic() {
        let temp = TempDir::new("write");
        let nested = temp.path().join("fresh/config");
        let path = nested.join("services.json");
        let widgets = vec![
            WidgetConfig {
                kind: "http".into(),
                name: "NAS".into(),
                url: Some("http://nas.test/health".into()),
                password: Some("example-password".into()),
                interval_s: 20,
                ..WidgetConfig::default()
            },
            sample_widget("unknown", "Broken", None),
        ];

        write_services(&path, &widgets).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = fs::metadata(&nested).unwrap().permissions().mode() & 0o077;
        assert_eq!(dir_mode, 0, "created directory grants nothing to group or others");

        let text = fs::read_to_string(&path).unwrap();
        assert!(text.ends_with('\n'));
        let partial: PartialConfig = serde_json::from_str(&text).unwrap();
        let parsed = partial.widgets.unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].kind, "http");
        assert_eq!(parsed[0].password.as_deref(), Some("example-password"));
        assert_eq!(parsed[0].interval_s, 20);
        assert!(parsed[1].url.is_none());

        let entries: Vec<_> = fs::read_dir(&nested).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(entries.len(), 1, "temporary file was renamed away: {entries:?}");

        // Overwriting tightens an existing looser file back to 0600.
        let loose = temp.path().join("services.json");
        fs::write(&loose, "old content").unwrap();
        fs::set_permissions(&loose, Permissions::from_mode(0o644)).unwrap();
        write_services(&loose, &widgets[..1]).unwrap();
        assert_eq!(fs::metadata(&loose).unwrap().permissions().mode() & 0o777, 0o600);
        let text = fs::read_to_string(&loose).unwrap();
        assert!(!text.contains("old content"));
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["widgets"].as_array().map(Vec::len), Some(1));

        // A failed rename leaves no temporary file behind.
        let blocked = temp.path().join("blocked");
        fs::create_dir(&blocked).unwrap();
        let target = blocked.join("services.json");
        fs::create_dir(&target).unwrap();
        assert!(write_services(&target, &widgets).is_err());
        let leftovers: Vec<_> =
            fs::read_dir(&blocked).unwrap().map(|e| e.unwrap().file_name()).filter(|n| n.to_string_lossy().contains(".tmp.")).collect();
        assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
    }

    #[test]
    fn resolve_pihole_v5_v6_and_errors() {
        const V5_SUMMARY: &str = r#"{"domains_being_blocked":900,"dns_queries_today":200,"ads_blocked_today":50,"ads_percentage_today":25,"unique_domains":10,"queries_forwarded":100,"queries_cached":50,"unique_clients":2,"clients_ever_seen":3,"status":"enabled"}"#;
        const V6_AUTH: &str = r#"{"session":{"valid":true,"totp":false,"sid":"demo-sid"}}"#;
        const V6_SUMMARY: &str = r#"{"queries":{"total":200,"blocked":50},"clients":{"active":2},"gravity":{"domains_being_blocked":900}}"#;
        const V6_BLOCKING: &str = r#"{"blocking":"enabled","timer":null}"#;

        let config = parse_config(
            r#"{"widgets":[
                {"type":"pihole","name":"Legacy","url":"http://pihole.test/","password":"example-pass","api_version":"5","insecure":false},
                {"type":"pihole","name":"Modern","url":"http://pihole.test/","token":"example-token","api_version":"v6"},
                {"type":"pihole","name":"Default","url":"http://pihole.test/","password":"example-pass"}
            ]}"#,
        )
        .unwrap();
        let mut slots = resolve_widgets(&config);
        assert_eq!(slots.len(), 3);

        let rec5 = Recording::new(vec![("/admin/api.php?summaryRaw&auth=example-pass", 200, V5_SUMMARY)]);
        let st = slots[0].outcome.as_mut().expect("v5 widget").fetch(&rec5);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "25 % blocked");
        let reqs = rec5.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].url, "http://pihole.test/admin/api.php?summaryRaw&auth=example-pass");
        assert!(!reqs[0].insecure);

        let rec6 = Recording::new(vec![
            ("/api/auth", 200, V6_AUTH),
            ("/api/stats/summary", 200, V6_SUMMARY),
            ("/api/dns/blocking", 200, V6_BLOCKING),
        ]);
        let st = slots[1].outcome.as_mut().expect("v6 widget").fetch(&rec6);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "25 % blocked");
        let reqs = rec6.requests();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].method, "POST");
        assert!(reqs[0].body.as_deref().unwrap_or("").contains("example-token"));
        assert!(reqs.iter().all(|r| r.insecure), "insecure defaults to true");

        let rec_default = Recording::new(vec![
            ("/api/auth", 200, V6_AUTH),
            ("/api/stats/summary", 200, V6_SUMMARY),
            ("/api/dns/blocking", 200, V6_BLOCKING),
        ]);
        let st = slots[2].outcome.as_mut().expect("default version widget").fetch(&rec_default);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(rec_default.requests().len(), 4, "api_version omitted selects v6");

        let bad = parse_config(
            r#"{"widgets":[
                {"type":"pihole","name":"BadVersion","url":"http://pihole.test","password":"x","api_version":"4"},
                {"type":"pihole","name":"NoPass","url":"http://pihole.test"},
                {"type":"pihole","name":"NoUrl","password":"x"}
            ]}"#,
        )
        .unwrap();
        let slots = resolve_widgets(&bad);
        assert!(slots[0].error().unwrap().detail.contains("bad api_version"));
        assert!(slots[1].error().unwrap().detail.contains("missing password"));
        assert!(slots[2].error().unwrap().detail.contains("missing url"));
        assert_eq!(parse_pihole_version(Some("5")), Ok(5));
        assert_eq!(parse_pihole_version(Some(" v6 ")), Ok(6));
        assert!(parse_pihole_version(Some("7")).is_err());
    }

    #[test]
    fn resolve_adguard_uses_user_password_and_insecure() {
        const STATS: &str = r#"{"num_dns_queries":200,"num_blocked_filtering":100,"avg_processing_time":0.0125}"#;
        const STATUS: &str = r#"{"protection_enabled":true,"running":true,"version":"v0.107.69"}"#;

        let config = parse_config(
            r#"{"widgets":[
                {"type":"adguard","name":"DNS guard","url":"http://adguard.test/","password":"test-pw","insecure":false},
                {"type":"adguard","name":"NoPass","url":"http://adguard.test"}
            ]}"#,
        )
        .unwrap();
        let mut slots = resolve_widgets(&config);
        let rec = Recording::new(vec![("/control/stats", 200, STATS), ("/control/status", 200, STATUS)]);
        let st = slots[0].outcome.as_mut().expect("adguard widget").fetch(&rec);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "50 % blocked");
        assert_eq!(st.detail, "200 queries · 12.5 ms · v0.107.69");
        let reqs = rec.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].url, "http://adguard.test/control/stats");
        assert_eq!(reqs[1].url, "http://adguard.test/control/status");
        for req in &reqs {
            assert_eq!(
                req.headers.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.as_str()),
                Some("Basic YWRtaW46dGVzdC1wdw=="),
                "missing user falls back to admin"
            );
            assert!(!req.insecure);
        }
        assert!(slots[1].error().unwrap().detail.contains("missing password"));
    }

    #[test]
    fn resolve_docker_passes_http_and_unix_urls() {
        let config = parse_config(
            r#"{"widgets":[
                {"type":"docker","name":"Socket","url":"unix:///var/run/docker.sock"},
                {"type":"docker","name":"Tcp","url":"http://docker.test:2375/"},
                {"type":"docker","name":"NoUrl"}
            ]}"#,
        )
        .unwrap();
        let mut slots = resolve_widgets(&config);
        let rec = Recording::new(vec![("/containers/json?all=1", 200, "[]")]);

        let st = slots[0].outcome.as_mut().expect("unix docker widget").fetch(&rec);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "0/0 running");

        let st = slots[1].outcome.as_mut().expect("http docker widget").fetch(&rec);
        assert_eq!(st.health, Health::Ok);

        let reqs = rec.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].unix_socket.as_deref(), Some("/var/run/docker.sock"));
        assert_eq!(reqs[0].url, "http://localhost/containers/json?all=1");
        assert_eq!(reqs[1].unix_socket, None);
        assert_eq!(reqs[1].url, "http://docker.test:2375/containers/json?all=1");

        assert!(slots[2].error().unwrap().detail.contains("missing url"));
    }

    #[test]
    fn resolve_uptime_kuma_slug_and_pasted_status_url() {
        const PAGE: &str = r#"{"publicGroupList":[{"monitorList":[{"id":1,"name":"Router"}]}]}"#;
        const HEARTBEATS: &str = r#"{"heartbeatList":{"1":[{"status":1,"ping":5}]},"uptimeList":{"1_24":1}}"#;

        let config = parse_config(
            r#"{"widgets":[
                {"type":"uptime_kuma","name":"Kuma","url":"http://kuma.test:3001/","slug":"home"},
                {"type":"uptime_kuma","name":"Pasted","url":"http://kuma.test:3001/status/home/"}
            ]}"#,
        )
        .unwrap();
        let mut slots = resolve_widgets(&config);
        let rec = Recording::new(vec![("/api/status-page/home", 200, PAGE), ("/api/status-page/heartbeat/home", 200, HEARTBEATS)]);
        for slot in &mut slots {
            let st = slot.outcome.as_mut().expect("uptime kuma widget").fetch(&rec);
            assert_eq!(st.health, Health::Ok, "{}: {}", slot.name, st.detail);
            assert_eq!(st.main, "1/1 up");
        }
        let reqs = rec.requests();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].url, "http://kuma.test:3001/api/status-page/home");
        assert_eq!(reqs[2].url, "http://kuma.test:3001/api/status-page/home", "status URL trimmed to base");

        let missing = parse_config(r#"{"widgets":[{"type":"uptime_kuma","name":"NoSlug","url":"http://kuma.test:3001"}]}"#).unwrap();
        let slots = resolve_widgets(&missing);
        assert!(slots[0].error().unwrap().detail.contains("missing slug"));
    }

    #[test]
    fn resolve_tcp_url_scheme_and_extra_fields() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let text = format!(
            r#"{{"widgets":[
                {{"type":"tcp","name":"Plain","url":"127.0.0.1:{port}"}},
                {{"type":"tcp","name":"Scheme","url":"tcp://127.0.0.1:{port}"}},
                {{"type":"tcp","name":"Extra","host":"127.0.0.1","port":{port}}},
                {{"type":"tcp","name":"Mixed","url":"127.0.0.1","port":{port}}}
            ]}}"#
        );
        let config = parse_config(&text).unwrap();
        let mut slots = resolve_widgets(&config);
        assert_eq!(slots.len(), 4);
        for slot in &mut slots {
            let st = slot.outcome.as_mut().expect("valid tcp widget").fetch(&Fake(vec![]));
            assert_eq!(st.health, Health::Ok, "{}: {}", slot.name, st.detail);
            assert_eq!(st.detail, format!("127.0.0.1:{port} open"));
        }
        drop(listener);

        let bad = parse_config(
            r#"{"widgets":[
                {"type":"tcp","name":"NoPort","url":"ssh.test"},
                {"type":"tcp","name":"NoUrl"},
                {"type":"tcp","name":"BadPort","host":"ssh.test","port":0}
            ]}"#,
        )
        .unwrap();
        let slots = resolve_widgets(&bad);
        assert!(slots[0].error().unwrap().detail.contains("bad tcp url"));
        assert!(slots[1].error().unwrap().detail.contains("missing url"));
        assert!(slots[2].error().unwrap().detail.contains("port"));
    }

    #[test]
    fn proxmox_homeassistant_truenas_need_their_credentials() {
        for kind in ["proxmox", "homeassistant", "truenas"] {
            let config = Config { widgets: vec![sample_widget(kind, "S", Some("http://s.test"))], ..Config::default() };
            let slots = resolve_widgets(&config);
            let err = slots[0].error().expect("missing credentials is an error tile");
            assert!(err.detail.contains("missing"), "{}", err.detail);
            assert!(!err.detail.contains("unknown type"));
        }
        let mut w = sample_widget("truenas", "S", Some("http://s.test"));
        w.api_key = Some("k".into());
        assert!(resolve_widgets(&Config { widgets: vec![w], ..Config::default() })[0].error().is_none());
    }

    #[test]
    fn speedtest_and_tls_cert_resolve() {
        let mut s = sample_widget("speedtest", "S", Some("http://s.test"));
        assert!(resolve_widgets(&Config { widgets: vec![s.clone()], ..Config::default() })[0].error().unwrap().detail.contains("token"));
        s.token = Some("t".into());
        assert!(resolve_widgets(&Config { widgets: vec![s], ..Config::default() })[0].error().is_none());
        let t = sample_widget("tls_cert", "T", Some("example.test:443"));
        assert!(resolve_widgets(&Config { widgets: vec![t], ..Config::default() })[0].error().is_none());
        let none = sample_widget("tls_cert", "T", None);
        assert!(resolve_widgets(&Config { widgets: vec![none], ..Config::default() })[0].error().is_some());
    }

    #[test]
    fn resolve_servarr_prowlarr_qbittorrent_and_requests() {
        const QUEUE: &str = r#"{"totalRecords":1,"records":[{"title":"Show.S01E01","status":"downloading","trackedDownloadStatus":"ok","size":1000,"sizeleft":250,"timeleft":"00:05:00"}]}"#;
        const HEALTH: &str = r#"[{"source":"DiskCheck","type":"warning","message":"Disk space low"}]"#;
        const COUNT: &str = r#"{"total":4,"pending":1,"approved":2,"available":1,"processing":0,"declined":0}"#;
        const STATUS: &str = r#"{"version":"1.33.0","updateAvailable":false}"#;

        let config = parse_config(
            r#"{"widgets":[
                {"type":"sonarr","name":"Sonarr","url":"http://servarr.test/","api_key":"example-key","insecure":false},
                {"type":"radarr","name":"Radarr","url":"http://servarr.test","api_key":"example-key"},
                {"type":"lidarr","name":"Lidarr","url":"http://lidarr.test","api_key":"example-key"},
                {"type":"readarr","name":"Readarr","url":"http://readarr.test","api_key":"example-key"},
                {"type":"prowlarr","name":"Prowlarr","url":"http://prowlarr.test","api_key":"example-key"},
                {"type":"qbittorrent","name":"qBit","url":"http://qbit.test:8080","password":"example-pass"},
                {"type":"jellyseerr","name":"Jellyseerr","url":"http://requests.test","api_key":"example-key"},
                {"type":"overseerr","name":"Overseerr","url":"http://requests.test","api_key":"example-key"}
            ]}"#,
        )
        .unwrap();
        let mut slots = resolve_widgets(&config);
        assert_eq!(slots.len(), 8);
        assert!(slots.iter().all(|s| s.error().is_none()), "all eight types resolve");

        let rec = Recording::new(vec![
            ("/api/v3/queue", 200, QUEUE),
            ("/api/v3/health", 200, HEALTH),
            ("/api/v1/queue", 200, "{}"),
            ("/api/v1/health", 200, HEALTH),
            ("/api/v1/indexerstatus", 200, "[]"),
            ("/api/v1/indexer", 200, r#"[{"id":1,"name":"NZBgeek","enable":true}]"#),
            ("/api/v2/auth/login", 401, ""),
            ("/api/v1/request/count", 200, COUNT),
            ("/api/v1/status", 200, STATUS),
        ]);

        // Sonarr: v3 paths, trailing slash trimmed, queue line then the health warning.
        let st = slots[0].outcome.as_mut().expect("sonarr").fetch(&rec);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "1 in queue");
        assert_eq!(st.detail, "Show.S01E01 · 75 % · 5 min");
        assert_eq!(st.lines.len(), 2);
        assert_eq!(st.lines[1].text, "warning: Disk space low");

        // Radarr: same v3 paths.
        let st = slots[1].outcome.as_mut().expect("radarr").fetch(&rec);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "1 in queue");

        // Lidarr and Readarr answer on v1.
        for index in [2, 3] {
            let st = slots[index].outcome.as_mut().expect("lidarr/readarr").fetch(&rec);
            assert_eq!(st.health, Health::Warn, "{}", slots[index].name);
            assert_eq!(st.main, "0 in queue");
            assert_eq!(st.detail, "queue empty");
            assert_eq!(st.lines.len(), 1);
        }

        // Prowlarr: one functional indexer, the health warning still shows.
        let st = slots[4].outcome.as_mut().expect("prowlarr").fetch(&rec);
        assert_eq!(st.health, Health::Warn);
        assert_eq!(st.main, "1/1");
        assert_eq!(st.lines.len(), 1);
        assert_eq!(st.lines[0].text, "warning: Disk space low");

        // qBittorrent: a refused login is an authentication failure, the body is the form.
        let st = slots[5].outcome.as_mut().expect("qbittorrent").fetch(&rec);
        assert_eq!(st.health, Health::Down);
        assert_eq!(st.detail, "authentication failed");

        // Jellyseerr and Overseerr.
        for (index, label) in [(6, "Jellyseerr"), (7, "Overseerr")] {
            let st = slots[index].outcome.as_mut().expect("requests").fetch(&rec);
            assert_eq!(st.health, Health::Ok, "{label}");
            assert_eq!(st.main, "1 pending");
            assert_eq!(st.detail, "4 total · 2 approved · 1 available");
            assert_eq!(st.lines[3].text, format!("Version: 1.33.0 ({label})"));
        }

        let reqs = rec.requests();
        let urls: Vec<&str> = reqs.iter().map(|r| r.url.as_str()).collect();
        assert!(urls.contains(&"http://servarr.test/api/v3/queue"), "{urls:?}");
        assert!(urls.contains(&"http://lidarr.test/api/v1/queue"), "{urls:?}");
        assert!(urls.contains(&"http://readarr.test/api/v1/queue"), "{urls:?}");
        assert!(urls.contains(&"http://prowlarr.test/api/v1/indexer"), "{urls:?}");
        assert!(urls.contains(&"http://qbit.test:8080/api/v2/auth/login"), "{urls:?}");
        assert!(urls.contains(&"http://requests.test/api/v1/request/count"), "{urls:?}");

        let sonarr_queue = reqs.iter().find(|r| r.url == "http://servarr.test/api/v3/queue").expect("sonarr queue request");
        assert_eq!(sonarr_queue.headers.iter().find(|(k, _)| k == "X-Api-Key").map(|(_, v)| v.as_str()), Some("example-key"));
        assert!(!sonarr_queue.insecure, "insecure:false is honoured");
        let radarr_queue =
            reqs.iter().find(|r| r.url == "http://servarr.test/api/v3/queue" && r.insecure).expect("radarr defaults to insecure");
        assert_eq!(radarr_queue.method, "GET");
        let login = reqs.iter().find(|r| r.url == "http://qbit.test:8080/api/v2/auth/login").expect("login request");
        assert_eq!(login.method, "POST");
        assert_eq!(login.body.as_deref(), Some("username=admin&password=example-pass"));
        assert!(login.insecure);

        let bad = parse_config(
            r#"{"widgets":[
                {"type":"sonarr","name":"NoKey","url":"http://servarr.test"},
                {"type":"radarr","name":"NoUrl","api_key":"k"},
                {"type":"prowlarr","name":"NoKey","url":"http://prowlarr.test"},
                {"type":"qbittorrent","name":"NoPass","url":"http://qbit.test"},
                {"type":"qbittorrent","name":"NoUrl","password":"p"},
                {"type":"jellyseerr","name":"NoKey","url":"http://requests.test"},
                {"type":"overseerr","name":"NoUrl","api_key":"k"}
            ]}"#,
        )
        .unwrap();
        let slots = resolve_widgets(&bad);
        let details: Vec<String> = slots.iter().map(|s| s.error().expect("error tile").detail.clone()).collect();
        assert!(details[0].contains("missing api_key"), "{}", details[0]);
        assert!(details[1].contains("missing url"), "{}", details[1]);
        assert!(details[2].contains("missing api_key"), "{}", details[2]);
        assert!(details[3].contains("missing password"), "{}", details[3]);
        assert!(details[4].contains("missing url"), "{}", details[4]);
        assert!(details[5].contains("missing api_key"), "{}", details[5]);
        assert!(details[6].contains("missing url"), "{}", details[6]);
    }

    #[test]
    fn widget_actions_are_opt_in_per_widget_and_validate_the_flag() {
        let config = parse_config(
            r#"{"widgets":[
                {"type":"pihole","name":"P1","url":"http://pihole.test","password":"pw","actions":true},
                {"type":"pihole","name":"P2","url":"http://pihole.test","password":"pw"},
                {"type":"pihole","name":"P3","url":"http://pihole.test","password":"pw","actions":false},
                {"type":"adguard","name":"A1","url":"http://adguard.test","password":"pw","actions":true},
                {"type":"adguard","name":"A2","url":"http://adguard.test","password":"pw"},
                {"type":"qbittorrent","name":"Q1","url":"http://qbit.test","password":"pw","actions":true},
                {"type":"qbittorrent","name":"Q2","url":"http://qbit.test","password":"pw"},
                {"type":"pihole","name":"Bad","url":"http://pihole.test","password":"pw","actions":"yes"},
                {"type":"adguard","name":"BadA","url":"http://adguard.test","password":"pw","actions":1},
                {"type":"qbittorrent","name":"BadQ","url":"http://qbit.test","password":"pw","actions":[]}
            ]}"#,
        )
        .unwrap();
        let mut slots = resolve_widgets(&config);
        assert_eq!(slots.len(), 10);

        let ids = |widgets: &mut [WidgetSlot]| -> Vec<(String, char, bool)> {
            widgets[0]
                .outcome
                .as_mut()
                .expect("pihole widget")
                .actions()
                .into_iter()
                .map(|a| (a.id.to_string(), a.key, a.confirm))
                .collect()
        };
        assert_eq!(
            ids(&mut slots),
            vec![("pause5".into(), 'P', true), ("pause60".into(), 'O', true), ("enable".into(), 'E', false)],
            "actions:true exposes the Pi-hole actions"
        );
        assert!(slots[1].outcome.as_mut().expect("pihole default").actions().is_empty(), "absent actions stay disabled");
        assert!(slots[2].outcome.as_mut().expect("pihole false").actions().is_empty(), "actions:false stays disabled");

        let adguard: Vec<String> =
            slots[3].outcome.as_mut().expect("adguard").actions().into_iter().map(|a| format!("{}:{}", a.id, a.label)).collect();
        assert_eq!(
            adguard,
            ["pause5:pause 5 min", "pause60:pause 1 h", "enable:enable protection"].into_iter().map(String::from).collect::<Vec<_>>()
        );
        assert!(slots[4].outcome.as_mut().expect("adguard default").actions().is_empty());

        let qbit: Vec<String> =
            slots[5].outcome.as_mut().expect("qbittorrent").actions().into_iter().map(|a| format!("{}:{}", a.id, a.key)).collect();
        assert_eq!(qbit, vec!["toggle_alt_speed:A".to_string()]);
        assert!(slots[6].outcome.as_mut().expect("qbittorrent default").actions().is_empty());

        for slot in &slots[7..] {
            let err = slot.error().expect("non-boolean actions is an error tile");
            assert!(err.detail.contains("bad actions (expected true or false)"), "detail was {:?}", err.detail);
        }
    }

    #[test]
    fn resolve_http_json_extraction_options_and_auth_headers() {
        const BODY: &str = r#"{"data":{"items":[{"temp":21.5,"status":"hot"}]}}"#;
        let config = parse_config(
            r#"{"widgets":[
                {"type":"http","name":"Temp","url":"http://host.test/api",
                 "json_path":"data.items.0.temp","label":"Temp","unit":" °C",
                 "expect_status":201,"method":"post",
                 "headers":{"Authorization":"Bearer example-secret-token","X-Test":"yes"},
                 "body":"{\"q\":1}","warn_above":30,"warn_below":-5,
                 "down_above":50,"down_below":-20,"contains":"temp","match_json":21.5},
                {"type":"http","name":"Plain","url":"http://host.test/up"},
                {"type":"http","name":"String","url":"http://host.test/api",
                 "json_path":"data.items[0].status","label":"","unit":"","method":"HEAD","headers":null,"match_json":null}
            ]}"#,
        )
        .unwrap();
        let mut slots = resolve_widgets(&config);
        assert_eq!(slots.len(), 3);
        assert!(slots.iter().all(|slot| slot.error().is_none()), "all three http widgets resolve");

        let rec = Recording::new(vec![("/api", 201, BODY), ("/up", 200, "ok")]);
        let st = slots[0].outcome.as_mut().expect("json http widget").fetch(&rec);
        assert_eq!(st.health, Health::Ok);
        assert_eq!(st.main, "Temp 21.5 °C");
        assert!(st.detail.contains(" ms · HTTP 201"), "detail was {:?}", st.detail);
        assert!(st.lines.is_empty());
        for text in [st.main.as_str(), st.detail.as_str()].into_iter().chain(st.lines.iter().map(|line| line.text.as_str())) {
            assert!(!text.contains("example-secret-token"), "state leaked the Authorization value: {text}");
        }

        {
            let reqs = rec.requests();
            let request = reqs.first().expect("one request");
            assert_eq!(request.method, "POST", "method is case-insensitive");
            assert_eq!(request.url, "http://host.test/api");
            assert_eq!(request.body.as_deref(), Some("{\"q\":1}"));
            assert_eq!(
                request.headers.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.as_str()),
                Some("Bearer example-secret-token")
            );
            assert_eq!(request.headers.iter().find(|(k, _)| k == "X-Test").map(|(_, v)| v.as_str()), Some("yes"));
        }

        // Existing configurations are untouched: response time and HTTP code.
        let st = slots[1].outcome.as_mut().expect("plain http widget").fetch(&rec);
        assert_eq!(st.health, Health::Ok);
        assert!(st.main.ends_with(" ms"), "main was {:?}", st.main);
        assert_eq!(st.detail, "HTTP 200");
        assert!(st.lines.is_empty());

        // Empty label/unit and null match_json: the value stands alone, HEAD is passed through.
        let st = slots[2].outcome.as_mut().expect("string http widget").fetch(&rec);
        assert_eq!(st.health, Health::Warn, "match_json null does not match the string \"hot\"");
        assert_eq!(st.main, "hot");
        let reqs = rec.requests();
        assert_eq!(reqs.len(), 3);
        let head = &reqs[2];
        assert_eq!(head.method, "HEAD");
        assert!(head.headers.is_empty());
    }

    #[test]
    fn http_config_rejects_invalid_extra_fields_with_precise_errors() {
        let config = parse_config(
            r#"{"widgets":[
                {"type":"http","name":"BadPath","url":"http://host.test","json_path":"a..b"},
                {"type":"http","name":"EmptyPath","url":"http://host.test","json_path":"  "},
                {"type":"http","name":"StatusText","url":"http://host.test","expect_status":"200"},
                {"type":"http","name":"StatusRange","url":"http://host.test","expect_status":600},
                {"type":"http","name":"MethodText","url":"http://host.test","method":"PUT"},
                {"type":"http","name":"MethodNumber","url":"http://host.test","method":1},
                {"type":"http","name":"HeadersArray","url":"http://host.test","headers":[]},
                {"type":"http","name":"HeaderValue","url":"http://host.test","headers":{"Authorization":{"secret":"example-secret-token"}}},
                {"type":"http","name":"HeaderNewline","url":"http://host.test","headers":{"X-Test":"a\nb"}},
                {"type":"http","name":"BodyNumber","url":"http://host.test","body":12},
                {"type":"http","name":"LabelNumber","url":"http://host.test","label":12},
                {"type":"http","name":"UnitArray","url":"http://host.test","unit":[]},
                {"type":"http","name":"WarnText","url":"http://host.test","json_path":"v","warn_above":"50"},
                {"type":"http","name":"DownBool","url":"http://host.test","json_path":"v","down_below":true},
                {"type":"http","name":"NoPath","url":"http://host.test","warn_above":50},
                {"type":"http","name":"ContainsNumber","url":"http://host.test","contains":12}
            ]}"#,
        )
        .unwrap();
        let slots = resolve_widgets(&config);
        assert_eq!(slots.len(), 16);
        let expected = [
            ("BadPath", "json_path"),
            ("EmptyPath", "json_path"),
            ("StatusText", "expect_status"),
            ("StatusRange", "expect_status"),
            ("MethodText", "method"),
            ("MethodNumber", "method"),
            ("HeadersArray", "headers"),
            ("HeaderValue", "headers"),
            ("HeaderNewline", "headers"),
            ("BodyNumber", "body"),
            ("LabelNumber", "label"),
            ("UnitArray", "unit"),
            ("WarnText", "warn_above"),
            ("DownBool", "down_below"),
            ("NoPath", "requires json_path"),
            ("ContainsNumber", "contains"),
        ];
        for (slot, (name, key)) in slots.iter().zip(expected) {
            let err = slot.error().expect("invalid http field is an error tile");
            assert_eq!(err.health, Health::Down);
            assert!(err.detail.starts_with(&format!("config error: {name}: ")), "detail was {:?}", err.detail);
            assert!(err.detail.contains(key), "detail {:?} should mention {key:?}", err.detail);
            assert!(!err.detail.contains("example-secret-token"), "header values are never echoed: {}", err.detail);
        }
    }

    #[test]
    fn page_field_is_optional_trimmed_and_preserved_in_extra() {
        let config = parse_config(
            r#"{"widgets":[
                {"type":"http","name":"NAS","url":"http://nas.test","page":"  Maison  "},
                {"type":"http","name":"Routeur","url":"http://router.test","page":""},
                {"type":"http","name":"Imprimante","url":"http://printer.test","page":3},
                {"type":"http","name":"Autre","url":"http://other.test"}
            ]}"#,
        )
        .unwrap();
        let pages: Vec<Option<&str>> = config.widgets.iter().map(WidgetConfig::page_name).collect();
        assert_eq!(pages, [Some("Maison"), None, None, None]);
        // the raw value stays in the flattened unknown fields, so a later serialization keeps it
        assert_eq!(config.widgets[0].extra.get("page").and_then(|v| v.as_str()), Some("  Maison  "));
        assert_eq!(config.widgets[1].extra.get("page").and_then(|v| v.as_str()), Some(""));
        let json = serde_json::to_string(&config.widgets[0]).unwrap();
        assert!(json.contains("\"page\":\"  Maison  \""), "{json}");
    }
}
