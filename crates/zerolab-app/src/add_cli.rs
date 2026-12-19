// SPDX-License-Identifier: MIT
//! `zerolab --add <kind>`: the Services sign-in wizard over ssh, on the terminal.
//!
//! [`run`] asks for the address, the name, the user, the secret (typed without echo), the sign-in
//! mode and the certificate policy, calls [`zerolab_core::services::sign_in`] with the bounded
//! `curl` client and the device host name, asks once for a two-factor code when the server wants
//! one, then adds (or replaces by name) the resulting widget in `services.json` through
//! [`zerolab_core::config::write_services`] and prints the server's note. The secret is never
//! printed, saved or logged: only the fresh token/key lands in `services.json` (mode 0600).
//!
//! `args` are the options that follow the kind: `--config FILE` (the config file whose directory
//! holds `services.json`; default: beside the first config file found on the search path, as the
//! app resolves it) and `--lang fr|en` (default: `LANG`, English when unknown). Exit codes: 0
//! saved (or `--help`), 1 sign-in failed or input cancelled, 2 bad usage.
//!
//! The prompt logic takes any [`BufRead`]/[`Write`] and an injected sign-in function so that
//! every path is tested without a terminal or the network; only [`run`] touches stdin/stdout and
//! hides the echo through `stty` (no extra dependency, `libc` is not a dependency of this crate).

use std::ffi::OsStr;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use zerolab_core::config::{self, WidgetConfig};
use zerolab_core::http::Curl;
use zerolab_core::services::{normalize_address, sign_in, AuthMode, Credentials, ServiceKind, SignIn};

/// Languages of the terminal messages (`LANG`, or `--lang fr|en`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Fr,
    En,
}

impl Lang {
    fn from_code(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "fr" => Some(Self::Fr),
            "en" => Some(Self::En),
            _ => None,
        }
    }

    fn t(self, fr: &'static str, en: &'static str) -> &'static str {
        match self {
            Self::Fr => fr,
            Self::En => en,
        }
    }

    fn usage(self) -> &'static str {
        self.t(
            "usage : zerolab --add <proxmox|homeassistant|truenas> [--config FICHIER] [--lang fr|en]",
            "usage: zerolab --add <proxmox|homeassistant|truenas> [--config FILE] [--lang fr|en]",
        )
    }

    fn unknown_kind(self, kind: &str) -> String {
        match self {
            Self::Fr => format!("service inconnu « {kind} » (attendu : proxmox, homeassistant ou truenas)"),
            Self::En => format!("unknown service \"{kind}\" (expected proxmox, homeassistant or truenas)"),
        }
    }

    fn unknown_option(self, option: &str) -> String {
        match self {
            Self::Fr => format!("option inconnue « {option} »"),
            Self::En => format!("unknown option \"{option}\""),
        }
    }

    fn missing_value(self, option: &str) -> String {
        match self {
            Self::Fr => format!("{option} attend une valeur"),
            Self::En => format!("{option} wants a value"),
        }
    }

    fn bad_lang(self, value: &str) -> String {
        match self {
            Self::Fr => format!("--lang attend fr ou en (reçu « {value} »)"),
            Self::En => format!("--lang wants fr or en (got \"{value}\")"),
        }
    }

    fn prompt_address(self) -> &'static str {
        self.t("Adresse (h\u{f4}te[:port]) : ", "Address (host[:port]): ")
    }

    fn prompt_name(self, default: &str) -> String {
        match self {
            Self::Fr => format!("Nom [{default}] : "),
            Self::En => format!("Name [{default}]: "),
        }
    }

    fn prompt_user(self) -> &'static str {
        self.t("Utilisateur : ", "User name: ")
    }

    fn prompt_secret(self) -> &'static str {
        self.t("Mot de passe ou jeton (sans écho) : ", "Password or token (no echo): ")
    }

    fn prompt_mode(self, default: AuthMode) -> String {
        let default = match default {
            AuthMode::Password => "1",
            AuthMode::Token => "2",
        };
        match self {
            Self::Fr => format!("Mode de connexion — 1) mot de passe, 2) jeton [{default}] : "),
            Self::En => format!("Sign in with — 1) password, 2) token [{default}]: "),
        }
    }

    fn prompt_cert(self) -> &'static str {
        self.t(
            "Certificat — 1) auto-signé accepté, 2) valide uniquement [1] : ",
            "Certificate — 1) self-signed accepted, 2) valid only [1]: ",
        )
    }

    fn prompt_otp(self) -> &'static str {
        self.t("Code 2FA (sans écho) : ", "Two-factor code (no echo): ")
    }

    fn err_address(self) -> &'static str {
        self.t("adresse manquante", "missing address")
    }

    fn err_user(self) -> &'static str {
        self.t("utilisateur manquant (mode mot de passe)", "missing user name (password mode)")
    }

    fn err_secret(self) -> &'static str {
        self.t("mot de passe ou jeton manquant", "missing password or token")
    }

    fn err_mode(self) -> &'static str {
        self.t("choix de mode invalide (1 pour mot de passe, 2 pour jeton)", "invalid sign-in mode (1 for password, 2 for token)")
    }

    fn err_cert(self) -> &'static str {
        self.t(
            "choix de certificat invalide (1 pour auto-signé, 2 pour valide uniquement)",
            "invalid certificate choice (1 for self-signed, 2 for valid only)",
        )
    }

    fn err_otp_missing(self) -> &'static str {
        self.t("code 2FA manquant", "missing two-factor code")
    }

    fn err_otp_refused(self) -> &'static str {
        self.t("code 2FA refusé", "two-factor code refused")
    }

    fn cancelled(self) -> &'static str {
        self.t("entrée interrompue", "input cancelled")
    }

    fn read_error(self, error: &io::Error) -> String {
        match self {
            Self::Fr => format!("lecture du terminal : {error}"),
            Self::En => format!("reading the terminal: {error}"),
        }
    }

    fn write_error(self, error: &io::Error) -> String {
        match self {
            Self::Fr => format!("écriture sur le terminal : {error}"),
            Self::En => format!("writing to the terminal: {error}"),
        }
    }

    fn sign_in_failed(self, message: &str) -> String {
        match self {
            Self::Fr => format!("échec de la connexion : {message}"),
            Self::En => format!("sign-in failed: {message}"),
        }
    }

    fn services_read(self, path: &Path, error: &dyn std::fmt::Display) -> String {
        match self {
            Self::Fr => format!("lecture de {} : {error}", path.display()),
            Self::En => format!("reading {}: {error}", path.display()),
        }
    }

    fn services_write(self, path: &Path, error: &io::Error) -> String {
        match self {
            Self::Fr => format!("écriture de {} : {error}", path.display()),
            Self::En => format!("writing {}: {error}", path.display()),
        }
    }

    fn saved(self, name: &str, path: &Path, replaced: bool) -> String {
        match (self, replaced) {
            (Self::Fr, false) => format!("Service « {name} » ajouté à {}.", path.display()),
            (Self::Fr, true) => format!("Service « {name} » remplacé dans {}.", path.display()),
            (Self::En, false) => format!("Service \"{name}\" added to {}.", path.display()),
            (Self::En, true) => format!("Service \"{name}\" replaced in {}.", path.display()),
        }
    }

    fn note(self, text: &str) -> String {
        match self {
            Self::Fr => format!("note : {text}"),
            Self::En => format!("note: {text}"),
        }
    }
}

/// Language from `LANG` (`fr_*` → French, anything else or unset → English).
fn lang_from_env(value: Option<&OsStr>) -> Lang {
    match value.and_then(OsStr::to_str) {
        Some(text) if text.trim().to_ascii_lowercase().starts_with("fr") => Lang::Fr,
        _ => Lang::En,
    }
}

#[derive(Debug, Default)]
struct Options {
    config: Option<PathBuf>,
    help: bool,
}

fn next_value(args: &[String], i: &mut usize, option: &str, lang: Lang) -> Result<String, String> {
    let value = args.get(*i + 1).ok_or_else(|| lang.missing_value(option))?;
    *i += 1;
    Ok(value.clone())
}

/// Parses the options that follow the kind; also returns the language to use.
fn parse_args(args: &[String], env_lang: Lang) -> Result<(Options, Lang), String> {
    let mut options = Options::default();
    let mut lang = env_lang;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (arg, None),
        };
        match name {
            "--help" | "-h" => options.help = true,
            "--config" => {
                let value = match inline {
                    Some(value) => value,
                    None => next_value(args, &mut i, name, lang)?,
                };
                options.config = Some(PathBuf::from(value));
            }
            "--lang" => {
                let value = match inline {
                    Some(value) => value,
                    None => next_value(args, &mut i, name, lang)?,
                };
                lang = Lang::from_code(&value).ok_or_else(|| lang.bad_lang(&value))?;
            }
            other => return Err(lang.unknown_option(other)),
        }
        i += 1;
    }
    Ok((options, lang))
}

/// Reads one line without its line ending; `None` at end of input.
fn read_line<R: BufRead>(input: &mut R) -> io::Result<Option<String>> {
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    while line.ends_with('\n') || line.ends_with('\r') {
        line.pop();
    }
    Ok(Some(line))
}

fn prompt_write<W: Write>(out: &mut W, prompt: &str, lang: Lang) -> Result<(), String> {
    out.write_all(prompt.as_bytes()).and_then(|()| out.flush()).map_err(|e| lang.write_error(&e))
}

/// Prints `prompt`, reads one visible answer.
fn ask<R: BufRead, W: Write>(input: &mut R, out: &mut W, prompt: &str, lang: Lang) -> Result<String, String> {
    prompt_write(out, prompt, lang)?;
    match read_line(input).map_err(|e| lang.read_error(&e))? {
        Some(line) => Ok(line),
        None => {
            let _ = out.write_all(b"\n");
            let _ = out.flush();
            Err(lang.cancelled().to_string())
        }
    }
}

/// Terminal echo control for the secret prompts.
trait Echo {
    /// Turns the echo off; true when it actually did (so [`Echo::restore`] must be called).
    fn disable(&mut self) -> bool;
    fn restore(&mut self);
}

/// Prints `prompt`, hides the echo if the terminal allows it, reads one answer, restores the echo.
fn ask_secret<R: BufRead, W: Write>(input: &mut R, out: &mut W, echo: &mut dyn Echo, prompt: &str, lang: Lang) -> Result<String, String> {
    prompt_write(out, prompt, lang)?;
    let muted = echo.disable();
    let line = read_line(input);
    if muted {
        echo.restore();
    }
    // The typed characters were not echoed: end the prompt line for the next message.
    let _ = out.write_all(b"\n");
    let _ = out.flush();
    match line.map_err(|e| lang.read_error(&e))? {
        Some(line) => Ok(line),
        None => Err(lang.cancelled().to_string()),
    }
}

fn parse_mode(answer: &str, kind: ServiceKind, lang: Lang) -> Result<AuthMode, String> {
    let text = answer.trim().to_ascii_lowercase();
    let default = match kind {
        ServiceKind::HomeAssistant => AuthMode::Token,
        ServiceKind::Proxmox | ServiceKind::TrueNas => AuthMode::Password,
    };
    if text.is_empty() {
        return Ok(default);
    }
    match text.as_str() {
        "1" | "p" | "mdp" | "password" | "mot de passe" => Ok(AuthMode::Password),
        "2" | "t" | "token" | "jeton" | "key" | "api key" | "cle" | "clé" => Ok(AuthMode::Token),
        _ => Err(lang.err_mode().to_string()),
    }
}

fn parse_cert(answer: &str, lang: Lang) -> Result<bool, String> {
    let text = answer.trim().to_ascii_lowercase();
    if text.is_empty() {
        return Ok(true);
    }
    match text.as_str() {
        "1" | "auto-signé" | "auto-signe" | "auto signé" | "self-signed" | "self signed" | "insecure" | "accepte" | "accepté" | "oui"
        | "o" | "yes" | "y" => Ok(true),
        "2" | "valide" | "valide uniquement" | "valid" | "valid only" | "strict" | "non" | "n" | "no" => Ok(false),
        _ => Err(lang.err_cert().to_string()),
    }
}

/// Adds `config` to `entries`, replacing every existing entry with the same (trimmed) name at the
/// first such position. True when an entry was replaced.
fn upsert(entries: &mut Vec<WidgetConfig>, config: WidgetConfig) -> bool {
    let name = config.name.trim();
    let Some(index) = entries.iter().position(|entry| entry.name.trim() == name) else {
        entries.push(config);
        return false;
    };
    entries.retain(|entry| entry.name.trim() != name);
    entries.insert(index.min(entries.len()), config);
    true
}

/// Reads `services.json` (`{"widgets": [...]}`); a missing file is an empty list.
fn read_services(path: &Path, lang: Lang) -> Result<Vec<WidgetConfig>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(path).map_err(|e| lang.services_read(path, &e))?;
    let config = config::parse_config(&text).map_err(|e| lang.services_read(path, &e))?;
    Ok(config.widgets)
}

/// Prompts and signs in on `input`/`out`, then saves to `path`. Returns the process exit code.
fn session<R: BufRead, W: Write, C: FnMut(&Credentials) -> SignIn>(
    kind: ServiceKind,
    input: &mut R,
    out: &mut W,
    echo: &mut dyn Echo,
    connect: &mut C,
    path: &Path,
    lang: Lang,
) -> i32 {
    match run_session(kind, input, out, echo, connect, path, lang) {
        Ok(code) => code,
        Err(message) => {
            let _ = out.write_all(message.as_bytes());
            let _ = out.write_all(b"\n");
            let _ = out.flush();
            1
        }
    }
}

fn run_session<R: BufRead, W: Write, C: FnMut(&Credentials) -> SignIn>(
    kind: ServiceKind,
    input: &mut R,
    out: &mut W,
    echo: &mut dyn Echo,
    connect: &mut C,
    path: &Path,
    lang: Lang,
) -> Result<i32, String> {
    let address = ask(input, out, lang.prompt_address(), lang)?;
    let address = address.trim();
    if address.is_empty() {
        return Err(lang.err_address().to_string());
    }

    let name = ask(input, out, &lang.prompt_name(kind.id()), lang)?;
    let name = if name.trim().is_empty() { kind.id().to_string() } else { name.trim().to_string() };

    let user = ask(input, out, lang.prompt_user(), lang)?;
    let user = user.trim().to_string();

    let secret = ask_secret(input, out, echo, lang.prompt_secret(), lang)?;
    if secret.trim().is_empty() {
        return Err(lang.err_secret().to_string());
    }

    let mode_answer = ask(
        input,
        out,
        &lang.prompt_mode(match kind {
            ServiceKind::HomeAssistant => AuthMode::Token,
            ServiceKind::Proxmox | ServiceKind::TrueNas => AuthMode::Password,
        }),
        lang,
    )?;
    let mode = parse_mode(&mode_answer, kind, lang)?;
    if mode == AuthMode::Password && user.is_empty() {
        return Err(lang.err_user().to_string());
    }

    let cert_answer = ask(input, out, lang.prompt_cert(), lang)?;
    let insecure = parse_cert(&cert_answer, lang)?;

    // Same normalization as the Services wizard; `sign_in` normalizes again (idempotent).
    let address = normalize_address(kind, address);

    let mut creds = Credentials { kind, name, address, user, secret, mode, otp: None, insecure };
    let mut outcome = connect(&creds);
    if let SignIn::NeedOtp = outcome {
        let code = ask_secret(input, out, echo, lang.prompt_otp(), lang)?;
        let code = code.trim().to_string();
        if code.is_empty() {
            return Err(lang.err_otp_missing().to_string());
        }
        creds.otp = Some(code);
        outcome = connect(&creds);
        if let SignIn::NeedOtp = outcome {
            return Err(lang.err_otp_refused().to_string());
        }
    }

    match outcome {
        SignIn::Done { config, note } => {
            let mut entries = read_services(path, lang)?;
            let replaced = upsert(&mut entries, config.clone());
            config::write_services(path, &entries).map_err(|e| lang.services_write(path, &e))?;
            let message = lang.saved(&config.name, path, replaced);
            let _ = out.write_all(message.as_bytes());
            let _ = out.write_all(b"\n");
            if !note.trim().is_empty() {
                let line = lang.note(note.trim());
                let _ = out.write_all(line.as_bytes());
                let _ = out.write_all(b"\n");
            }
            let _ = out.flush();
            Ok(0)
        }
        SignIn::Failed(message) => Err(lang.sign_in_failed(&message)),
        SignIn::NeedOtp => Err(lang.err_otp_refused().to_string()),
    }
}

/// The `services.json` path for a config file, or the app's default search path when none is given.
fn services_file(config_path: Option<&Path>) -> PathBuf {
    if let Some(path) = config_path {
        return config::services_path(path);
    }
    let paths = config::search_paths();
    let base = paths
        .iter()
        .find(|p| p.is_file())
        .cloned()
        .or_else(|| paths.into_iter().next())
        .unwrap_or_else(|| PathBuf::from("/etc/zerolab/config.json"));
    config::services_path(&base)
}

/// Device name used for the token and key names created on the servers (`zerolab-<host>`).
fn device_name() -> String {
    if let Ok(text) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
        let name = text.trim();
        if !name.is_empty() {
            return name.to_string();
        }
    }
    if let Ok(name) = std::env::var("HOSTNAME") {
        let name = name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
    }
    "cardputer".to_string()
}

/// Runs `stty` on the inherited terminal; false when stdin is not a terminal (or `stty` is absent).
fn stty(args: &[&str]) -> bool {
    Command::new("stty").args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
}

/// Real terminal echo control through `stty -echo` / `stty echo` (stdin is inherited).
struct SttyEcho;

impl Echo for SttyEcho {
    fn disable(&mut self) -> bool {
        stty(&["-echo"])
    }

    fn restore(&mut self) {
        let _ = stty(&["echo"]);
    }
}

/// `zerolab --add <kind>` over ssh: prompts on the terminal, signs in, saves to `services.json`,
/// prints the note (never the secret). Returns the exit code (0 saved, 1 failed, 2 bad usage).
pub fn run(kind: &str, args: &[String]) -> i32 {
    let env_lang = lang_from_env(std::env::var_os("LANG").as_deref());
    let (options, lang) = match parse_args(args, env_lang) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("zerolab: {message}");
            return 2;
        }
    };
    if options.help {
        println!("{}", lang.usage());
        return 0;
    }
    let Some(service) = ServiceKind::from_id(kind) else {
        eprintln!("zerolab: {}", lang.unknown_kind(kind));
        eprintln!("{}", lang.usage());
        return 2;
    };

    let path = services_file(options.config.as_deref());
    let device = device_name();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut out = stdout.lock();
    let mut echo = SttyEcho;
    let mut connect = |creds: &Credentials| -> SignIn { sign_in(creds, &Curl, &device) };
    session(service, &mut input, &mut out, &mut echo, &mut connect, &path, lang)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io::Cursor;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("zerolab-add-cli-{}-{id}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("temp dir");
            Self { path }
        }

        fn services(&self) -> PathBuf {
            self.path.join("services.json")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    struct SilentEcho;

    impl Echo for SilentEcho {
        fn disable(&mut self) -> bool {
            false
        }

        fn restore(&mut self) {}
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| s.to_string()).collect()
    }

    fn run_input(kind: ServiceKind, input: &str, answers: Vec<SignIn>, path: &Path, lang: Lang) -> (i32, String, Vec<Credentials>) {
        let mut reader = Cursor::new(input.as_bytes().to_vec());
        let mut out: Vec<u8> = Vec::new();
        let mut echo = SilentEcho;
        let mut queue: VecDeque<SignIn> = answers.into();
        let mut calls = Vec::new();
        let mut connect = |creds: &Credentials| -> SignIn {
            calls.push(creds.clone());
            queue.pop_front().expect("scripted answer")
        };
        let code = session(kind, &mut reader, &mut out, &mut echo, &mut connect, path, lang);
        drop(connect);
        (code, String::from_utf8(out).expect("utf-8 transcript"), calls)
    }

    fn proxmox_done(name: &str, token: &str, note: &str) -> SignIn {
        SignIn::Done {
            config: WidgetConfig {
                kind: "proxmox".to_string(),
                name: name.to_string(),
                url: Some("https://192.0.2.10:8006".to_string()),
                user: Some("root@pam".to_string()),
                token: Some(token.to_string()),
                insecure: true,
                ..WidgetConfig::default()
            },
            note: note.to_string(),
        }
    }

    fn saved_widgets(path: &Path) -> Vec<WidgetConfig> {
        let text = std::fs::read_to_string(path).expect("services.json");
        config::parse_config(&text).expect("valid services.json").widgets
    }

    #[test]
    fn success_saves_widget_in_mode_0600_and_prints_note_never_secret() {
        let dir = TempDir::new("success");
        let path = dir.services();
        let input = "192.0.2.10\nLab\nroot@pam\npve-secret-pw\n1\n\n";
        let note = "token created without PVEAuditor";
        let (code, out, calls) = run_input(ServiceKind::Proxmox, input, vec![proxmox_done("Lab", "token-new", note)], &path, Lang::En);
        assert_eq!(code, 0, "{out}");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].kind, ServiceKind::Proxmox);
        assert_eq!(calls[0].address, "https://192.0.2.10:8006");
        assert_eq!(calls[0].name, "Lab");
        assert_eq!(calls[0].user, "root@pam");
        assert_eq!(calls[0].secret, "pve-secret-pw");
        assert_eq!(calls[0].mode, AuthMode::Password);
        assert_eq!(calls[0].otp, None);
        assert!(calls[0].insecure);
        assert!(out.contains("Address (host[:port]):"), "{out}");
        assert!(out.contains("Password or token (no echo):"), "{out}");
        assert!(out.contains("Certificate"), "{out}");
        assert!(out.contains("added to"), "{out}");
        assert!(out.contains(note), "{out}");
        assert!(!out.contains("pve-secret-pw"), "secret echoed: {out}");
        assert!(!out.contains("token-new"), "token echoed: {out}");

        let widgets = saved_widgets(&path);
        assert_eq!(widgets.len(), 1);
        assert_eq!(widgets[0].kind, "proxmox");
        assert_eq!(widgets[0].name, "Lab");
        assert_eq!(widgets[0].url.as_deref(), Some("https://192.0.2.10:8006"));
        assert_eq!(widgets[0].token.as_deref(), Some("token-new"));
        assert!(widgets[0].password.is_none());
        assert!(widgets[0].insecure);
        let mode = std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let raw = std::fs::read_to_string(&path).expect("services.json");
        assert!(!raw.contains("pve-secret-pw"), "password leaked into services.json: {raw}");
    }

    #[test]
    fn need_otp_then_success_asks_once_and_sends_the_code() {
        let dir = TempDir::new("otp");
        let path = dir.services();
        // cert left empty: self-signed accepted; the last line is the 2FA code.
        let input = "192.0.2.10\nLab\nroot@pam\npve-secret-pw\n1\n\n123456\n";
        let (code, out, calls) =
            run_input(ServiceKind::Proxmox, input, vec![SignIn::NeedOtp, proxmox_done("Lab", "token-new", "")], &path, Lang::En);
        assert_eq!(code, 0, "{out}");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].otp, None);
        assert_eq!(calls[1].otp.as_deref(), Some("123456"));
        assert_eq!(calls[1].secret, "pve-secret-pw");
        assert!(out.contains("Two-factor code"), "{out}");
        assert!(!out.contains("123456"), "otp echoed: {out}");
        assert!(!out.contains("pve-secret-pw"), "{out}");
        let widgets = saved_widgets(&path);
        assert_eq!(widgets.len(), 1);
        assert_eq!(widgets[0].token.as_deref(), Some("token-new"));
    }

    #[test]
    fn need_otp_twice_or_empty_code_fails_without_saving() {
        let dir = TempDir::new("otp-refused");
        let path = dir.services();
        let input = "192.0.2.10\nLab\nroot@pam\npve-secret-pw\n1\n\n123456\n";
        let (code, out, calls) = run_input(ServiceKind::Proxmox, input, vec![SignIn::NeedOtp, SignIn::NeedOtp], &path, Lang::En);
        assert_eq!(code, 1, "{out}");
        assert_eq!(calls.len(), 2);
        assert!(!path.exists(), "nothing is saved when the 2FA step fails");
        assert!(out.contains("two-factor code refused"), "{out}");
        assert!(!out.contains("123456"), "{out}");

        let dir = TempDir::new("otp-empty");
        let path = dir.services();
        let input = "192.0.2.10\nLab\nroot@pam\npve-secret-pw\n1\n\n\n";
        let (code, out, calls) = run_input(ServiceKind::Proxmox, input, vec![SignIn::NeedOtp], &path, Lang::En);
        assert_eq!(code, 1, "{out}");
        assert_eq!(calls.len(), 1, "no second sign-in without a code");
        assert!(!path.exists());
        assert!(out.contains("missing two-factor code"), "{out}");
    }

    #[test]
    fn failed_sign_in_returns_1_and_writes_nothing() {
        let dir = TempDir::new("failed");
        let path = dir.services();
        let input = "192.0.2.10\nLab\nroot@pam\npve-secret-pw\n1\n\n";
        let (code, out, calls) =
            run_input(ServiceKind::Proxmox, input, vec![SignIn::Failed("authentication failed".to_string())], &path, Lang::Fr);
        assert_eq!(code, 1, "{out}");
        assert_eq!(calls.len(), 1);
        assert!(!path.exists(), "services.json must not be created on failure");
        assert!(out.contains("échec de la connexion"), "{out}");
        assert!(out.contains("authentication failed"), "{out}");
        assert!(!out.contains("pve-secret-pw"), "{out}");
    }

    #[test]
    fn existing_widget_with_the_same_name_is_replaced_in_place() {
        let dir = TempDir::new("replace");
        let path = dir.services();
        let existing = vec![
            WidgetConfig {
                kind: "proxmox".to_string(),
                name: "Lab".to_string(),
                url: Some("https://192.0.2.20:8006".to_string()),
                token: Some("old-token".to_string()),
                ..WidgetConfig::default()
            },
            WidgetConfig {
                kind: "tcp".to_string(),
                name: "Other".to_string(),
                url: Some("tcp://192.0.2.30:443".to_string()),
                ..WidgetConfig::default()
            },
        ];
        config::write_services(&path, &existing).expect("seed services.json");

        let input = "192.0.2.10\nLab\nroot@pam\npve-secret-pw\n1\n\n";
        let (code, out, calls) = run_input(ServiceKind::Proxmox, input, vec![proxmox_done("Lab", "token-new", "")], &path, Lang::En);
        assert_eq!(code, 0, "{out}");
        assert_eq!(calls.len(), 1);
        assert!(out.contains("replaced in"), "{out}");
        let widgets = saved_widgets(&path);
        assert_eq!(widgets.len(), 2, "no duplicate added");
        assert_eq!(widgets[0].name, "Lab");
        assert_eq!(widgets[0].token.as_deref(), Some("token-new"));
        assert_eq!(widgets[0].url.as_deref(), Some("https://192.0.2.10:8006"));
        assert_eq!(widgets[1].name, "Other");
        assert_eq!(widgets[1].url.as_deref(), Some("tcp://192.0.2.30:443"));
        let raw = std::fs::read_to_string(&path).expect("services.json");
        assert!(!raw.contains("old-token"), "stale token kept: {raw}");
        assert!(!raw.contains("pve-secret-pw"), "{raw}");
    }

    #[test]
    fn empty_answers_are_rejected_or_defaulted() {
        // End of input before the first answer: cancelled, nothing called or saved.
        let dir = TempDir::new("empty-eof");
        let path = dir.services();
        let (code, out, calls) = run_input(ServiceKind::Proxmox, "", vec![], &path, Lang::En);
        assert_eq!(code, 1, "{out}");
        assert!(calls.is_empty());
        assert!(!path.exists());
        assert!(out.contains("Address"), "{out}");
        assert!(out.contains("input cancelled"), "{out}");

        // Blank address.
        let (code, out, calls) = run_input(ServiceKind::Proxmox, "\n", vec![], &path, Lang::Fr);
        assert_eq!(code, 1, "{out}");
        assert!(calls.is_empty());
        assert!(!path.exists());
        assert!(out.contains("Adresse"), "{out}");
        assert!(out.contains("adresse manquante"), "{out}");

        // Blank secret.
        let (code, out, calls) = run_input(ServiceKind::Proxmox, "192.0.2.10\nLab\nroot@pam\n\n", vec![], &path, Lang::En);
        assert_eq!(code, 1, "{out}");
        assert!(calls.is_empty());
        assert!(!path.exists());
        assert!(out.contains("missing password or token"), "{out}");

        // Blank user in password mode.
        let (code, out, calls) = run_input(ServiceKind::Proxmox, "192.0.2.10\nLab\n\npw\n1\n\n", vec![], &path, Lang::En);
        assert_eq!(code, 1, "{out}");
        assert!(calls.is_empty());
        assert!(!path.exists());
        assert!(out.contains("missing user name"), "{out}");

        // Blank name, mode and certificate use the defaults (kind id, password, self-signed accepted).
        let (code, out, calls) = run_input(
            ServiceKind::TrueNas,
            "nas.example.test\n\nroot\nkey\n\n\n",
            vec![SignIn::Done {
                config: WidgetConfig {
                    kind: "truenas".to_string(),
                    name: "truenas".to_string(),
                    url: Some("https://nas.example.test".to_string()),
                    api_key: Some("api-key-new".to_string()),
                    ..WidgetConfig::default()
                },
                note: String::new(),
            }],
            &path,
            Lang::En,
        );
        assert_eq!(code, 0, "{out}");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "truenas");
        assert_eq!(calls[0].mode, AuthMode::Password);
        assert!(calls[0].insecure);
        assert!(path.exists());
    }

    #[test]
    fn token_mode_and_valid_certificate_choices() {
        let dir = TempDir::new("token");
        let path = dir.services();
        let input = "ha.example.test\nHA\n\ntoken-secret\n2\n2\n";
        let (code, out, calls) = run_input(
            ServiceKind::HomeAssistant,
            input,
            vec![SignIn::Done {
                config: WidgetConfig {
                    kind: "homeassistant".to_string(),
                    name: "HA".to_string(),
                    url: Some("http://ha.example.test:8123".to_string()),
                    token: Some("long-lived-new".to_string()),
                    insecure: false,
                    ..WidgetConfig::default()
                },
                note: String::new(),
            }],
            &path,
            Lang::En,
        );
        assert_eq!(code, 0, "{out}");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].mode, AuthMode::Token);
        assert_eq!(calls[0].user, "");
        assert_eq!(calls[0].secret, "token-secret");
        assert!(!calls[0].insecure);
        assert!(!out.contains("token-secret"), "{out}");
        let widgets = saved_widgets(&path);
        assert_eq!(widgets.len(), 1);
        assert_eq!(widgets[0].token.as_deref(), Some("long-lived-new"));
        assert!(!widgets[0].insecure);

        // Home Assistant defaults to token mode when the mode line is left empty.
        let dir = TempDir::new("token-default");
        let path = dir.services();
        let input = "ha.example.test\nHA\n\ntoken-secret\n\n\n";
        let (code, out, calls) = run_input(ServiceKind::HomeAssistant, input, vec![SignIn::NeedOtp], &path, Lang::En);
        assert_eq!(code, 1, "{out}");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].mode, AuthMode::Token);
        assert!(calls[0].insecure);

        // Invalid mode and certificate answers are refused before any network call.
        let (code, out, calls) = run_input(ServiceKind::Proxmox, "192.0.2.10\nLab\nroot\npw\nx\n\n", vec![], &path, Lang::En);
        assert_eq!(code, 1, "{out}");
        assert!(calls.is_empty());
        assert!(out.contains("invalid sign-in mode"), "{out}");

        let (code, out, calls) = run_input(ServiceKind::Proxmox, "192.0.2.10\nLab\nroot\npw\n1\nx\n", vec![], &path, Lang::En);
        assert_eq!(code, 1, "{out}");
        assert!(calls.is_empty());
        assert!(out.contains("invalid certificate choice"), "{out}");
    }

    #[test]
    fn malformed_services_json_is_not_overwritten() {
        let dir = TempDir::new("corrupt");
        let path = dir.services();
        std::fs::write(&path, "{ not json").expect("seed corrupt file");
        let input = "192.0.2.10\nLab\nroot@pam\npve-secret-pw\n1\n\n";
        let (code, out, calls) = run_input(ServiceKind::Proxmox, input, vec![proxmox_done("Lab", "token-new", "")], &path, Lang::Fr);
        assert_eq!(code, 1, "{out}");
        assert_eq!(calls.len(), 1);
        assert!(out.contains("lecture de"), "{out}");
        assert!(!out.contains("pve-secret-pw"), "{out}");
        assert_eq!(std::fs::read_to_string(&path).expect("kept"), "{ not json");
    }

    #[test]
    fn language_follows_lang_and_falls_back_to_english() {
        for (value, expected) in [
            (Some("fr_FR.UTF-8"), Lang::Fr),
            (Some("fr"), Lang::Fr),
            (Some("FR_ca"), Lang::Fr),
            (Some("en_US.UTF-8"), Lang::En),
            (Some("C"), Lang::En),
            (Some("ja_JP.UTF-8"), Lang::En),
            (None, Lang::En),
        ] {
            assert_eq!(lang_from_env(value.map(OsStr::new)), expected, "{value:?}");
        }
    }

    #[test]
    fn args_parse_config_lang_help_and_errors() {
        let (options, lang) = parse_args(&strings(&["--config", "/tmp/config.json", "--lang", "fr"]), Lang::En).unwrap();
        assert_eq!(options.config.as_deref(), Some(Path::new("/tmp/config.json")));
        assert!(!options.help);
        assert_eq!(lang, Lang::Fr);

        let (options, lang) = parse_args(&strings(&["--lang=en", "--config=/tmp/other.json"]), Lang::Fr).unwrap();
        assert_eq!(options.config.as_deref(), Some(Path::new("/tmp/other.json")));
        assert_eq!(lang, Lang::En);

        let (options, lang) = parse_args(&strings(&["--help"]), Lang::En).unwrap();
        assert!(options.help);
        assert_eq!(lang, Lang::En);

        let (_, lang) = parse_args(&[], Lang::Fr).unwrap();
        assert_eq!(lang, Lang::Fr);

        let err = parse_args(&strings(&["--bogus"]), Lang::En).unwrap_err();
        assert!(err.contains("--bogus"), "{err}");
        let err = parse_args(&strings(&["--config"]), Lang::En).unwrap_err();
        assert!(err.contains("--config"), "{err}");
        let err = parse_args(&strings(&["--lang", "de"]), Lang::Fr).unwrap_err();
        assert!(err.contains("--lang"), "{err}");
        assert!(err.contains("fr ou en"), "{err}");
    }

    #[test]
    fn services_path_follows_the_config_file() {
        assert_eq!(services_file(Some(Path::new("/tmp/lab/config.json"))), PathBuf::from("/tmp/lab/services.json"));
        let default = services_file(None);
        assert_eq!(default.file_name(), Some(OsStr::new("services.json")));
    }

    #[test]
    fn upsert_replaces_all_same_name_entries_at_first_position() {
        let entry = |name: &str, url: &str| WidgetConfig {
            kind: "http".to_string(),
            name: name.to_string(),
            url: Some(url.to_string()),
            ..WidgetConfig::default()
        };
        let mut entries = vec![
            entry("A", "http://a.example.test"),
            entry("Lab", "http://old1.example.test"),
            entry("B", "http://b.example.test"),
            entry("Lab", "http://old2.example.test"),
        ];
        let replaced = upsert(&mut entries, entry("Lab", "http://new.example.test"));
        assert!(replaced);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["A", "Lab", "B"]);
        assert_eq!(entries[1].url.as_deref(), Some("http://new.example.test"));

        let added = upsert(&mut entries, entry("C", "http://c.example.test"));
        assert!(!added);
        assert_eq!(entries.last().map(|e| e.name.as_str()), Some("C"));
    }
}
