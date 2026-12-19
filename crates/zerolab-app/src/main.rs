// SPDX-License-Identifier: MIT
//! ZeroLab: a homelab dashboard for the CardputerZero's 320x170 screen.
//!
//!   zerolab [--demo] [--png OUT.png] [--size WxH] [--lang fr|en|ja|zh] [--theme dark|light] [--config FILE]
//!           [--scene dashboard|detail|report|companion|confirm|services|form|connecting|error|picker] [--select N] [--page N] [--scroll N]
//!   zerolab --add <proxmox|homeassistant|truenas> [--config FILE] [--lang fr|en]
//!
//! `--add` runs the Services sign-in wizard on the terminal and exits with its code before opening the framebuffer or
//! the keyboard (it never starts the dashboard).
//!
//! `--demo` shows fixed sample tiles (healthy, warning, down and unreachable) without reading a config or the network.
//! `--png` renders one picture to a file and exits; `--size` defaults to 320x170 and `--scene` to `dashboard`, with
//! `--select` choosing the tile, `--page` selecting the first tile of page N (1-based) and `--scroll` the first detail line. The `services`, `form`, `connecting`, `error`
//! and `picker` scenes are sample screens of the Services wizard and of the Home Assistant entity picker on
//! fictional `.example.test` services (no config, no network); in `picker`, `--select` is the cursor and a non-zero
//! `--scroll` focuses the filter with a sample text.
//! `ZEROLAB_FB_FILE` stands a plain file in for the framebuffer when the loop is tried on a PC; `ZEROLAB_EXT_FILE`
//! stands a file in for the external panel.

mod add_cli;
mod companion;
mod ext;
mod keymap;
mod log;
mod picker_flow;
mod poller;
mod services_flow;
mod view;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use ext::{ExtOutput, IntervalStats, Output, Phase, Settings};
use keymap::Action;
use log::Log;
use picker_flow::PickerFlow;
use poller::{Poller, Task};
use services_flow::ServicesFlow;
use view::{apply, demo_report, draw_confirm, draw_screen, App, Flow, ReportBack, Screen};
use zerolab_core::config::{self, Config, ConfigError, WidgetConfig, WidgetSlot};
use zerolab_core::diagnose::{self, TestReport};
use zerolab_core::http::{Curl, Http};
use zerolab_core::widget::{ActionInfo, Health, Line, WidgetState};
use zerolab_ui::{tr, Fonts, Lang, Mode, Str, ThemeKind};
use zerostack_platform::fb::Framebuffer;
use zerostack_platform::gh0st::{self, Shell};
use zerostack_platform::input::{KeyRouter, Keypad, Routed};
use zerostack_platform::{screenshot, Canvas};

/// The built-in screen of the CardputerZero.
const SCREEN_W: i32 = 320;
const SCREEN_H: i32 = 170;
/// The external panel of the display kit.
const EXT_W: i32 = 320;
const EXT_H: i32 = 240;
/// 10 pictures a second are enough for a dashboard.
const FRAME: Duration = Duration::from_millis(100);
/// The companion view on the built-in screen while the dashboard is external: 10 Hz, the SPI bus is shared.
const COMPANION_FRAME: Duration = Duration::from_millis(100);
/// One statistics line in the log every 5 s.
const STATS_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SceneOpt {
    #[default]
    Dashboard,
    Detail,
    Report,
    /// The built-in companion view while the dashboard is external.
    Companion,
    /// The first-activation confirmation question.
    Confirm,
    /// The Services wizard's sample list.
    Services,
    /// The Services wizard's sample add/edit form.
    Form,
    /// The Services wizard's sample "Connecting…" card.
    Connecting,
    /// The Services wizard's sample failure card.
    Error,
    /// The Home Assistant entity picker's sample list.
    Picker,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Options {
    demo: bool,
    png: Option<PathBuf>,
    w: i32,
    h: i32,
    lang: Option<Lang>,
    theme: Option<ThemeKind>,
    config: Option<PathBuf>,
    scene: SceneOpt,
    select: usize,
    /// `--page N`: 1-based page chosen for a `--png` capture (first tile of that page).
    page: Option<usize>,
    scroll: usize,
    /// `--add <kind> [args...]`: handled by `add_cli` before the UI starts.
    add: Option<(String, Vec<String>)>,
    help: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            demo: false,
            png: None,
            w: SCREEN_W,
            h: SCREEN_H,
            lang: None,
            theme: None,
            config: None,
            scene: SceneOpt::Dashboard,
            select: 0,
            page: None,
            scroll: 0,
            add: None,
            help: false,
        }
    }
}

const USAGE: &str = "\
usage: zerolab [--demo] [--png OUT.png] [--size WxH] [--lang fr|en|ja|zh] [--theme dark|light] [--config FILE]
               [--scene dashboard|detail|report|companion|confirm|services|form|connecting|error|picker] [--select N] [--page N] [--scroll N]
       zerolab --add <proxmox|homeassistant|truenas> [--config FILE] [--lang fr|en]";

fn fail(msg: &str) -> ! {
    eprintln!("zerolab: {msg}");
    std::process::exit(1)
}

/// A command-line usage error prints the message followed by the full usage (including `--add`), exit 2.
fn fail_usage(msg: &str) -> ! {
    eprintln!("zerolab: {msg}");
    eprintln!("{USAGE}");
    std::process::exit(2)
}

fn usage() -> &'static str {
    USAGE
}

fn parse_size(text: &str) -> Result<(i32, i32), String> {
    let parsed = text.split_once('x').and_then(|(w, h)| Some((w.parse::<i32>().ok()?, h.parse::<i32>().ok()?)));
    match parsed {
        Some((w, h)) if (1..=2048).contains(&w) && (1..=2048).contains(&h) => Ok((w, h)),
        _ => Err("--size wants WIDTHxHEIGHT, each between 1 and 2048".into()),
    }
}

fn parse_lang(text: &str) -> Result<Lang, String> {
    match text {
        "fr" => Ok(Lang::Fr),
        "en" => Ok(Lang::En),
        "ja" => Ok(Lang::Ja),
        "zh" => Ok(Lang::Zh),
        _ => Err(format!("--lang wants fr, en, ja or zh (got {text:?})")),
    }
}

fn parse_theme(text: &str) -> Result<ThemeKind, String> {
    match text {
        "dark" => Ok(ThemeKind::Dark),
        "light" => Ok(ThemeKind::Light),
        _ => Err(format!("--theme wants dark or light (got {text:?})")),
    }
}

fn parse_scene(text: &str) -> Result<SceneOpt, String> {
    match text {
        "dashboard" => Ok(SceneOpt::Dashboard),
        "detail" => Ok(SceneOpt::Detail),
        "report" => Ok(SceneOpt::Report),
        "companion" => Ok(SceneOpt::Companion),
        "confirm" => Ok(SceneOpt::Confirm),
        "services" => Ok(SceneOpt::Services),
        "form" => Ok(SceneOpt::Form),
        "connecting" => Ok(SceneOpt::Connecting),
        "error" => Ok(SceneOpt::Error),
        "picker" => Ok(SceneOpt::Picker),
        _ => Err(format!(
            "--scene wants dashboard, detail, report, companion, confirm, services, form, connecting, error or picker (got {text:?})"
        )),
    }
}

fn parse_index(option: &str, text: &str) -> Result<usize, String> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{option} wants a whole number (got {text:?})"));
    }
    text.parse::<usize>().map_err(|_| format!("{option} is too large (got {text:?})"))
}

fn parse_page(text: &str) -> Result<usize, String> {
    let page = parse_index("--page", text)?;
    if page == 0 {
        Err("--page wants a page number starting at 1 (got 0)".into())
    } else {
        Ok(page)
    }
}

impl Options {
    /// Parses the arguments after the program name.
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut opts = Self::default();
        // `--add` takes over the whole command line: the kind and the remaining options go to add_cli.
        if args.first().map(String::as_str) == Some("--add") {
            let kind = args.get(1).cloned().unwrap_or_default();
            let rest = args.get(2..).unwrap_or(&[]).to_vec();
            opts.add = Some((kind, rest));
            return Ok(opts);
        }
        let mut i = 0;
        while i < args.len() {
            let arg = args[i].as_str();
            match arg {
                "--demo" => opts.demo = true,
                "--help" | "-h" => opts.help = true,
                "--png" | "--size" | "--lang" | "--theme" | "--config" | "--scene" | "--select" | "--page" | "--scroll" => {
                    let value = args.get(i + 1).ok_or_else(|| format!("{arg} wants a value"))?;
                    match arg {
                        "--png" => opts.png = Some(PathBuf::from(value)),
                        "--size" => {
                            let (w, h) = parse_size(value)?;
                            opts.w = w;
                            opts.h = h;
                        }
                        "--lang" => opts.lang = Some(parse_lang(value)?),
                        "--theme" => opts.theme = Some(parse_theme(value)?),
                        "--config" => opts.config = Some(PathBuf::from(value)),
                        "--scene" => opts.scene = parse_scene(value)?,
                        "--select" => opts.select = parse_index(arg, value)?,
                        "--page" => opts.page = Some(parse_page(value)?),
                        "--scroll" => opts.scroll = parse_index(arg, value)?,
                        _ => {}
                    }
                    i += 1;
                }
                other => return Err(format!("unknown option {other}")),
            }
            i += 1;
        }
        Ok(opts)
    }
}

fn theme_from_config(text: &str) -> ThemeKind {
    if text.eq_ignore_ascii_case("light") {
        ThemeKind::Light
    } else {
        ThemeKind::Dark
    }
}

fn mode_from_config(text: &str) -> Mode {
    if text.eq_ignore_ascii_case("list") {
        Mode::List
    } else {
        Mode::Grid
    }
}

/// Loads the config (`--config`, or the first search path with a sibling `services.json`). The flag says whether a
/// config (or services) file was actually found; without one the caller falls back to the defaults rather than to
/// the core `Config::default()` language.
fn load_config_for(opts: &Options) -> Result<(Config, bool), String> {
    match &opts.config {
        Some(path) => config::load_from(path).map(|config| (config, true)).map_err(|e| e.to_string()),
        None => match config::load_config() {
            Ok(config) => Ok((config, true)),
            Err(ConfigError::NotFound(_)) => {
                // No config.json yet: services saved by the wizard beside the first search path still load.
                let services = services_file(opts);
                if services.is_file() {
                    let text = std::fs::read_to_string(&services).map_err(|e| format!("{}: {e}", services.display()))?;
                    config::parse_config(&text).map(|config| (config, true)).map_err(|e| format!("{}: {e}", services.display()))
                } else {
                    Ok((Config::default(), false))
                }
            }
            Err(e) => Err(e.to_string()),
        },
    }
}

/// Priority: command line option, then the language chosen with F2 in `settings.json`, then `config.json`, then fr.
fn resolve_lang(option: Option<Lang>, settings: Option<Lang>, config: Option<Lang>) -> Lang {
    option.or(settings).or(config).unwrap_or_default()
}

/// Priority: command line option, then the theme chosen with T in `settings.json`, then `config.json`, then dark.
fn resolve_theme(option: Option<ThemeKind>, settings: Option<ThemeKind>, config: Option<ThemeKind>) -> ThemeKind {
    option.or(settings).or(config).unwrap_or_default()
}

/// Reloads the fonts only when the current face does not serve `lang` (zh uses the Simplified Chinese face, fr/en/ja
/// share the Japanese one).
fn ensure_fonts(fonts: &mut Fonts, lang: Lang) {
    if !fonts.serves(lang) {
        *fonts = Fonts::load_or_fallback(lang);
    }
}

fn sample(health: Health, main: &str, detail: &str) -> WidgetState {
    WidgetState { health, main: main.into(), detail: detail.into(), lines: Vec::new() }
}

fn with_lines(state: WidgetState, lines: &[(&str, Health)]) -> WidgetState {
    let lines = lines.iter().map(|(text, health)| Line { text: (*text).to_string(), health: *health }).collect();
    WidgetState { health: state.health, main: state.main, detail: state.detail, lines }
}

/// Fixed sample tiles for `--demo`: healthy, warning, down and unreachable states, no real host or address.
fn demo_entries() -> Vec<(&'static str, WidgetState)> {
    vec![
        (
            "NAS",
            with_lines(
                sample(Health::Ok, "12 ms", "HTTP 200"),
                &[
                    ("uptime 12 j", Health::Ok),
                    ("CPU 18 %", Health::Ok),
                    ("RAM 42 %", Health::Ok),
                    ("volume 3.2 / 4 To", Health::Ok),
                    ("SMART OK", Health::Ok),
                    ("temp 38 °C", Health::Ok),
                    ("last scrub OK", Health::Ok),
                ],
            ),
        ),
        (
            "Pi-hole",
            with_lines(
                sample(Health::Ok, "20.2 % blocked", "48k queries · 23 clients"),
                &[
                    ("queries today 48 120", Health::Ok),
                    ("blocked 9 720", Health::Ok),
                    ("clients 23", Health::Ok),
                    ("blocklist 184k domains", Health::Ok),
                    ("cache 61 %", Health::Ok),
                    ("uptime 5 j 4 h", Health::Ok),
                    ("blocking enabled", Health::Ok),
                ],
            ),
        ),
        (
            "Proxmox",
            with_lines(
                sample(Health::Warn, "88 %", "storage pool"),
                &[
                    ("node pve1", Health::Ok),
                    ("CPU 34 %", Health::Ok),
                    ("RAM 61 %", Health::Ok),
                    ("storage 88 %", Health::Warn),
                    ("VMs 4 / 5 up", Health::Ok),
                    ("CTs 3 / 3 up", Health::Ok),
                    ("temp 47 °C", Health::Ok),
                    ("pool warning", Health::Warn),
                ],
            ),
        ),
        (
            "Routeur",
            with_lines(
                sample(Health::Down, "down", "no network"),
                &[
                    ("WAN down", Health::Down),
                    ("LAN up", Health::Ok),
                    ("uptime 0 min", Health::Down),
                    ("last error timeout", Health::Down),
                    ("IPv6 off", Health::Down),
                ],
            ),
        ),
        (
            "Docker",
            with_lines(
                sample(Health::Ok, "3/12 running", "2 stopped"),
                &[
                    ("running 3", Health::Ok),
                    ("stopped 2", Health::Warn),
                    ("healthy 3", Health::Ok),
                    ("images 14", Health::Ok),
                    ("CPU 6 %", Health::Ok),
                    ("RAM 18 %", Health::Ok),
                ],
            ),
        ),
        (
            "AdGuard",
            with_lines(
                sample(Health::Warn, "612 ms", "response time"),
                &[
                    ("queries 12 400", Health::Ok),
                    ("blocked 31 %", Health::Ok),
                    ("avg 612 ms", Health::Warn),
                    ("filters 6", Health::Ok),
                    ("clients 14", Health::Ok),
                    ("protection on", Health::Ok),
                ],
            ),
        ),
        (
            "Capteur",
            with_lines(
                sample(Health::Ok, "24 °C", "sensor"),
                &[
                    ("temp 24 °C", Health::Ok),
                    ("humidity 46 %", Health::Ok),
                    ("battery 92 %", Health::Ok),
                    ("signal good", Health::Ok),
                    ("last seen 1 min", Health::Ok),
                ],
            ),
        ),
        (
            "TrueNAS",
            with_lines(
                sample(Health::Down, "down", "unreachable"),
                &[
                    ("host unreachable", Health::Down),
                    ("pool unknown", Health::Down),
                    ("last check down", Health::Down),
                    ("retry in 30 s", Health::Down),
                    ("alerts 1", Health::Down),
                ],
            ),
        ),
        (
            "Jellyfin",
            with_lines(
                sample(Health::Ok, "2 streams", "transcode direct"),
                &[
                    ("films 412", Health::Ok),
                    ("series 38", Health::Ok),
                    ("users 5", Health::Ok),
                    ("transcodes 1", Health::Warn),
                    ("lecture en cours", Health::Ok),
                    ("derniere analyse hier", Health::Ok),
                ],
            ),
        ),
        (
            "Immich",
            with_lines(
                sample(Health::Ok, "18 420", "photos et videos"),
                &[
                    ("photos 17 900", Health::Ok),
                    ("videos 520", Health::Ok),
                    ("espace 64 %", Health::Ok),
                    ("sauvegarde OK", Health::Ok),
                    ("indexation a jour", Health::Ok),
                    ("utilisateurs 4", Health::Ok),
                ],
            ),
        ),
        (
            "Scanner",
            with_lines(
                sample(Health::Warn, "en attente", "bac vide"),
                &[
                    ("derniere page hier", Health::Ok),
                    ("encre noire 18 %", Health::Warn),
                    ("encre couleur 54 %", Health::Ok),
                    ("bourrage 0", Health::Ok),
                    ("mode economie", Health::Ok),
                    ("nettoyage conseille", Health::Warn),
                ],
            ),
        ),
        (
            "Meteo",
            with_lines(
                sample(Health::Ok, "17 °C", "ciel degage"),
                &[
                    ("vent 12 km/h", Health::Ok),
                    ("humidite 58 %", Health::Ok),
                    ("pluie 10 %", Health::Ok),
                    ("pression 1014 hPa", Health::Ok),
                    ("UV faible", Health::Ok),
                    ("releve 1 min", Health::Ok),
                ],
            ),
        ),
        (
            "Onduleur",
            with_lines(
                sample(Health::Warn, "42 min", "autonomie batterie"),
                &[
                    ("charge 78 %", Health::Warn),
                    ("tension 228 V", Health::Ok),
                    ("charge 35 %", Health::Ok),
                    ("batterie 3 ans", Health::Warn),
                    ("aucune coupure", Health::Ok),
                    ("test mensuel OK", Health::Ok),
                ],
            ),
        ),
        (
            "Sauvegarde",
            with_lines(
                sample(Health::Ok, "il y a 2 h", "copie hors site"),
                &[
                    ("derniere copie OK", Health::Ok),
                    ("fichiers 92 140", Health::Ok),
                    ("volume 1.4 To", Health::Ok),
                    ("chiffrement actif", Health::Ok),
                    ("prochaine 04:00", Health::Ok),
                    ("verification OK", Health::Ok),
                ],
            ),
        ),
    ]
}

struct Plan {
    names: Vec<String>,
    initial: Vec<WidgetState>,
    tasks: Vec<Task>,
    configs: Vec<Option<WidgetConfig>>,
    actions: Vec<Vec<ActionInfo>>,
    lang: Lang,
    theme: ThemeKind,
    mode: Mode,
    demo: bool,
}

struct LoadedWidgets {
    names: Vec<String>,
    initial: Vec<WidgetState>,
    tasks: Vec<Task>,
    configs: Vec<Option<WidgetConfig>>,
    actions: Vec<Vec<ActionInfo>>,
}

fn load_widgets(config: &Config) -> LoadedWidgets {
    let slots = config::resolve_widgets(config);
    let mut names = Vec::with_capacity(slots.len());
    let mut initial = Vec::with_capacity(slots.len());
    let mut tasks = Vec::new();
    let mut configs = Vec::with_capacity(slots.len());
    let mut actions = Vec::with_capacity(slots.len());
    for (index, slot) in slots.into_iter().enumerate() {
        let WidgetSlot { name, interval_s, outcome, .. } = slot;
        names.push(name);
        configs.push(config.widgets.get(index).cloned());
        match outcome {
            Ok(widget) => {
                actions.push(widget.actions());
                initial.push(WidgetState::down("waiting for first poll"));
                tasks.push(Task { index, widget, interval_s });
            }
            Err(state) => {
                actions.push(Vec::new());
                initial.push(state);
            }
        }
    }
    LoadedWidgets { names, initial, tasks, configs, actions }
}

/// Available actions shown on the demo tiles: Pi-hole and AdGuard pause blocking and enable it.
fn demo_actions(names: &[String]) -> Vec<Vec<ActionInfo>> {
    names
        .iter()
        .map(|name| match name.as_str() {
            "Pi-hole" => vec![
                ActionInfo { id: "pause5", key: 'P', label: "pause 5 min", confirm: true },
                ActionInfo { id: "pause60", key: 'O', label: "pause 1 h", confirm: true },
                ActionInfo { id: "enable", key: 'E', label: "enable blocking", confirm: false },
            ],
            "AdGuard" => vec![
                ActionInfo { id: "pause5", key: 'P', label: "pause 5 min", confirm: true },
                ActionInfo { id: "pause60", key: 'O', label: "pause 1 h", confirm: true },
                ActionInfo { id: "enable", key: 'E', label: "enable protection", confirm: false },
            ],
            _ => Vec::new(),
        })
        .collect()
}

fn build_plan(opts: &Options) -> Result<Plan, String> {
    let settings = Settings::load();
    if opts.demo {
        let (names, initial): (Vec<String>, Vec<WidgetState>) =
            demo_entries().into_iter().map(|(name, state)| (name.to_string(), state)).unzip();
        let configs = vec![None; names.len()];
        let actions = demo_actions(&names);
        return Ok(Plan {
            names,
            initial,
            tasks: Vec::new(),
            configs,
            actions,
            lang: resolve_lang(opts.lang, settings.language, None),
            theme: resolve_theme(opts.theme, settings.theme, None),
            mode: Mode::Grid,
            demo: true,
        });
    }
    let (config, config_found) = load_config_for(opts)?;
    let LoadedWidgets { names, initial, tasks, configs, actions } = load_widgets(&config);
    let config_lang = config_found.then(|| Lang::from_code(&config.language));
    let config_theme = config_found.then(|| theme_from_config(&config.theme));
    Ok(Plan {
        names,
        initial,
        tasks,
        configs,
        actions,
        lang: resolve_lang(opts.lang, settings.language, config_lang),
        theme: resolve_theme(opts.theme, settings.theme, config_theme),
        mode: mode_from_config(&config.layout),
        demo: false,
    })
}

fn screen_name(screen: &Screen) -> &'static str {
    match screen {
        Screen::Dashboard => "dashboard",
        Screen::Detail { .. } => "detail",
        Screen::Report { .. } => "report",
        Screen::Confirm => "confirm",
        Screen::Services => "services",
        Screen::Picker => "picker",
    }
}

/// Path of `services.json`: beside `--config` when given, otherwise beside the first config file found, or beside
/// the first search path when no config exists yet.
fn services_file(opts: &Options) -> PathBuf {
    if let Some(path) = &opts.config {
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

/// Name of this machine, used for the token and key names created on the servers (`zerolab-<host>`).
fn hostname() -> String {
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

/// Opens the Services wizard: loads `services.json` and starts a flow that signs in with the bounded curl client
/// (in `--demo` mode there is no file and no network access).
fn open_services(app: &mut App, opts: &Options, demo: bool, log: &mut Log) {
    let (path, http) = if demo { (None, None) } else { (Some(services_file(opts)), Some(Arc::new(Curl) as Arc<dyn Http>)) };
    app.services = ServicesFlow::new(path, hostname(), http);
    app.help = false;
    app.notice = None;
    app.screen = Screen::Services;
    log.line("services: opened");
}

/// Number of widgets described in `config.json` itself (`services.json` excluded): the first widgets of the merged
/// list come from `config.json`, the following ones from `services.json`.
fn config_widget_count(opts: &Options) -> usize {
    let path = match &opts.config {
        Some(path) => path.clone(),
        None => match config::search_paths().into_iter().find(|p| p.is_file()) {
            Some(path) => path,
            None => return 0,
        },
    };
    // Pointing `--config` straight at services.json means every widget can be edited by the picker.
    if path.file_name().is_some_and(|name| name == "services.json") {
        return 0;
    }
    std::fs::read_to_string(&path).ok().and_then(|text| config::parse_config(&text).ok()).map_or(0, |c| c.widgets.len())
}

/// Opens the entity picker on the selected Home Assistant widget. A widget coming from `config.json` gets the
/// "edit entities in config.json" message instead of the picker; a widget from `services.json` loads its entities
/// in a worker thread and writes its chosen ids back there on F2.
fn open_picker(app: &mut App, opts: &Options, count: usize, log: &mut Log) -> bool {
    let Some(index) = app.selected_index(count) else { return false };
    let Some(cfg) = app.configs.get(index).cloned().flatten() else { return false };
    if !matches!(cfg.kind.trim().to_ascii_lowercase().as_str(), "homeassistant" | "home_assistant") {
        return false;
    }
    let path = services_file(opts);
    let services = match services_flow::load_services(&path) {
        Ok(services) => services,
        Err(e) => {
            app.notice = Some(e);
            return false;
        }
    };
    let config_count = config_widget_count(opts);
    let services_index = if index >= config_count { Some(index - config_count).filter(|i| *i < services.len()) } else { None };
    let http: Option<Arc<dyn Http>> = Some(Arc::new(Curl));
    app.picker = PickerFlow::new(
        Some(path),
        services,
        services_index,
        &cfg.entities,
        cfg.url.as_deref().unwrap_or(""),
        cfg.token.as_deref().unwrap_or(""),
        cfg.insecure,
        http,
    );
    app.help = false;
    app.notice = None;
    app.screen = Screen::Picker;
    log.line("picker: opened");
    true
}

/// Reloads the config from disk after a service was saved or deleted and starts a fresh set of pollers.
fn restart_pollers(runtime: &mut Runtime, app: &mut App, opts: &Options, log: &mut Log) {
    if runtime.poller.is_none() {
        return;
    }
    let (config, _) = match load_config_for(opts) {
        Ok(found) => found,
        Err(e) => {
            log.line(&format!("services: cannot reload the config: {e}"));
            return;
        }
    };
    if let Some(old) = runtime.poller.take() {
        old.stop();
    }
    let LoadedWidgets { names, initial, tasks, configs, actions } = load_widgets(&config);
    let http: Arc<dyn Http> = Arc::new(Curl);
    let poller = Poller::start(tasks, initial, &http);
    runtime.names = names;
    runtime.states = poller.states();
    runtime.generation = poller.generation();
    runtime.poller = Some(poller);
    app.configs = configs;
    app.actions = actions;
    app.pending = None;
    app.alert = None;
    let count = runtime.names.len();
    app.selected = if count == 0 { 0 } else { app.selected.min(count - 1) };
    log.line(&format!("services: pollers restarted ({} widgets)", runtime.names.len()));
}

/// A connection test running in its own thread; the report is shown when it arrives.
struct PendingTest {
    rx: Receiver<TestReport>,
    back: ReportBack,
    index: usize,
}

/// Starts the connection test of the selected slot. Demo tiles get a fictional report at once; a real slot is tested
/// by a thread and its report arrives through `pending`.
fn launch_test(app: &mut App, names: &[String], states: &[WidgetState], pending: &mut Option<PendingTest>, log: &mut Log) -> bool {
    let Some(index) = app.selected_index(states.len()) else { return false };
    let back = match &app.screen {
        Screen::Dashboard => ReportBack::Dashboard,
        Screen::Detail { scroll } => ReportBack::Detail { scroll: *scroll },
        Screen::Report { .. } | Screen::Confirm | Screen::Services | Screen::Picker => return false,
    };
    if pending.is_some() {
        log.line("test: a connection test is already running");
        return false;
    }
    let name = names.get(index).map(String::as_str).unwrap_or("widget");
    let Some(cfg) = app.configs.get(index).and_then(|c| c.as_ref()).cloned() else {
        let report = demo_report(&states[index]);
        app.show_report(report, back, index);
        log.line(&format!("test: demo report for {name}"));
        return true;
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let http: Arc<dyn Http> = Arc::new(Curl);
        let report = diagnose::test_connection(&cfg, http.as_ref());
        let _ = tx.send(report);
    });
    *pending = Some(PendingTest { rx, back, index });
    log.line(&format!("test: started for {name}"));
    false
}

/// Shows the report of a finished test thread, if one is ready.
fn poll_test(app: &mut App, pending: &mut Option<PendingTest>, log: &mut Log) -> bool {
    let received = pending.as_ref().map(|job| job.rx.try_recv());
    match received {
        Some(Ok(report)) => {
            let Some(PendingTest { back, index, .. }) = pending.take() else { return false };
            app.show_report(report, back, index);
            log.line("test: report ready");
            true
        }
        Some(Err(TryRecvError::Disconnected)) => {
            pending.take();
            log.line("test: thread stopped without a report");
            false
        }
        Some(Err(TryRecvError::Empty)) | None => false,
    }
}

fn render_png(opts: &Options, out: &Path) {
    let plan = build_plan(opts).unwrap_or_else(|e| fail(&e));
    let Plan { names, initial, configs, actions, lang, theme, mode, .. } = plan;
    let mut app = App::new(lang, theme, mode, opts.h, configs);
    app.actions = actions;
    match opts.scene {
        SceneOpt::Services => {
            app.services = ServicesFlow::demo();
            app.services.select(opts.select);
            app.screen = Screen::Services;
        }
        SceneOpt::Form => {
            app.services = ServicesFlow::demo_form();
            app.screen = Screen::Services;
        }
        SceneOpt::Connecting => {
            app.services = ServicesFlow::demo_connecting();
            app.screen = Screen::Services;
        }
        SceneOpt::Error => {
            app.services = ServicesFlow::demo_error();
            app.screen = Screen::Services;
        }
        SceneOpt::Picker => {
            let mut picker = PickerFlow::demo();
            picker.select(opts.select);
            if opts.scroll > 0 {
                picker.set_filter("temp");
            }
            app.picker = picker;
            app.screen = Screen::Picker;
        }
        SceneOpt::Confirm => app.screen = Screen::Confirm,
        _ => {}
    }
    if !names.is_empty() {
        // `--demo --scene detail` shows the first tile with visible actions (Pi-hole) unless another is selected.
        let default_with_actions = opts.demo && opts.scene == SceneOpt::Detail && opts.select == 0;
        let mut selected = if default_with_actions {
            names.iter().position(|name| name == "Pi-hole" || name == "AdGuard").unwrap_or(0)
        } else {
            opts.select.min(names.len() - 1)
        };
        if let Some(page_number) = opts.page {
            if let Some(index) = app.page_start(names.len(), page_number) {
                selected = index;
            }
        }
        app.selected = selected;
        match opts.scene {
            SceneOpt::Dashboard
            | SceneOpt::Companion
            | SceneOpt::Confirm
            | SceneOpt::Services
            | SceneOpt::Form
            | SceneOpt::Connecting
            | SceneOpt::Error
            | SceneOpt::Picker => {}
            SceneOpt::Detail => app.screen = Screen::Detail { scroll: opts.scroll },
            SceneOpt::Report => {
                let index = app.selected;
                let report = match app.configs.get(index).and_then(|c| c.as_ref()) {
                    Some(cfg) => {
                        let http: Arc<dyn Http> = Arc::new(Curl);
                        diagnose::test_connection(cfg, http.as_ref())
                    }
                    None => demo_report(&initial[index]),
                };
                app.show_report(report, ReportBack::Dashboard, index);
            }
        }
    }
    let fonts = Fonts::load_or_fallback(app.lang);
    let mut canvas = Canvas::new(opts.w, opts.h, 0);
    match opts.scene {
        SceneOpt::Companion => companion::draw(&mut canvas, &fonts, &app, &names, &initial, Some(SystemTime::now())),
        SceneOpt::Confirm => draw_confirm(&mut canvas, &fonts, &app),
        _ => draw_screen(&mut canvas, &fonts, &app, &names, &initial),
    }
    screenshot::write_png(out, &canvas.to_rgba(), opts.w as u32, opts.h as u32).unwrap_or_else(|e| fail(&e));
}

struct Runtime {
    names: Vec<String>,
    states: Arc<Mutex<Vec<WidgetState>>>,
    generation: Arc<AtomicU64>,
    poller: Option<Poller>,
}

fn open_framebuffer(opts: &Options) -> Result<Framebuffer, String> {
    match std::env::var_os("ZEROLAB_FB_FILE").filter(|p| !p.is_empty()) {
        Some(path) => Framebuffer::on(Path::new(&path), (opts.w as usize) * 2, opts.w as usize),
        None => Framebuffer::open(opts.w as usize, opts.h as usize),
    }
}

/// Advances a periodic deadline; after a long stall the next turn is one period from now.
fn next_due(deadline: Instant, now: Instant, step: Duration) -> Instant {
    let next = deadline + step;
    if next > now {
        next
    } else {
        now + step
    }
}

fn record_draw(frames: &mut u64, total_us: &mut u64, worst_us: &mut u64, elapsed: Duration) {
    let us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
    *frames += 1;
    *total_us = total_us.saturating_add(us);
    *worst_us = (*worst_us).max(us);
}

/// Drives the switch between the built-in screen and the external 320x240 panel, and keeps settings.json in step.
/// The panel itself is reached through [`ExtOutput`]; nothing here blocks the main loop.
struct ExtDriver {
    ext: ExtOutput,
    settings: Settings,
    /// The confirmation question is on the built-in screen, waiting for Enter or Esc.
    confirm: bool,
    last_phase: Phase,
}

impl ExtDriver {
    fn new(settings: Settings) -> Self {
        Self { ext: ExtOutput::new(), settings, confirm: false, last_phase: Phase::Off }
    }

    /// True while the external panel is starting or on: the built-in screen then shows the companion view.
    fn on(&self) -> bool {
        matches!(self.ext.phase(), Phase::Starting | Phase::On)
    }

    fn phase(&self) -> Phase {
        self.ext.phase()
    }

    fn confirming(&self) -> bool {
        self.confirm
    }

    fn push(&mut self, canvas: &Canvas) {
        self.ext.push(canvas);
    }

    fn take_interval(&self) -> IntervalStats {
        self.ext.take_interval()
    }

    fn dropped(&self) -> u64 {
        self.ext.dropped()
    }

    fn save(&self, log: &mut Log) {
        if let Err(e) = self.settings.save() {
            log.line(&format!("settings: {e}"));
        }
    }

    /// Persists the language picked with F2 together with the other settings.
    fn remember_language(&mut self, lang: Lang, log: &mut Log) {
        if self.settings.language != Some(lang) {
            self.settings.language = Some(lang);
            self.save(log);
        }
    }

    /// Persists the theme picked with T together with the other settings.
    fn remember_theme(&mut self, theme: ThemeKind, log: &mut Log) {
        if self.settings.theme != Some(theme) {
            self.settings.theme = Some(theme);
            self.save(log);
        }
    }

    /// Starts on the external panel at startup when the settings ask for it and it was confirmed before.
    fn startup(&mut self, app: &mut App, log: &mut Log) -> bool {
        if self.settings.output == Output::External && self.settings.ext_confirmed {
            self.ext.start();
            // start() always leaves the worker in its starting state; do not race it to On before the first poll
            self.last_phase = Phase::Starting;
            app.h = EXT_H;
            log.line("external screen: starting (saved output)");
            true
        } else {
            false
        }
    }

    /// Key E: start on the external panel, or stop it and return to the built-in screen (rail cut).
    fn toggle(&mut self, app: &mut App, log: &mut Log) -> bool {
        match self.ext.phase() {
            Phase::Off | Phase::Failed => {
                if self.ext.phase() == Phase::Failed {
                    self.ext.stop();
                }
                self.ext.start();
                self.settings.output = Output::External;
                self.save(log);
                self.confirm = false;
                self.last_phase = Phase::Starting;
                app.h = EXT_H;
                app.notice = None;
                if matches!(app.screen, Screen::Confirm) {
                    app.screen = Screen::Dashboard;
                }
                log.line("external screen: starting");
                true
            }
            Phase::Starting | Phase::On => {
                self.stop(app, log, None);
                log.line("external screen: back to the built-in screen");
                true
            }
        }
    }

    /// Stops the worker (closing the panel and cutting the 5 V), saves `output=internal` and restores the internal layout.
    fn stop(&mut self, app: &mut App, log: &mut Log, notice: Option<&str>) {
        self.ext.stop();
        self.settings.output = Output::Internal;
        self.save(log);
        self.confirm = false;
        self.last_phase = Phase::Off;
        app.h = SCREEN_H;
        if matches!(app.screen, Screen::Confirm) {
            app.screen = Screen::Dashboard;
        }
        app.notice = notice.map(str::to_string);
    }

    /// Answer to the confirmation question.
    fn answer(&mut self, yes: bool, app: &mut App, log: &mut Log) -> bool {
        if !self.confirm {
            return false;
        }
        if !yes {
            self.stop(app, log, None);
            log.line("external screen: not confirmed, back to the built-in screen");
            return true;
        }
        self.confirm = false;
        self.settings.ext_confirmed = true;
        self.save(log);
        app.screen = Screen::Dashboard;
        log.line("external screen: confirmed");
        true
    }

    /// Follows the worker: asks for confirmation once the panel is on, falls back to the built-in screen on failure.
    fn poll(&mut self, app: &mut App, log: &mut Log) -> bool {
        let phase = self.ext.phase();
        if phase == self.last_phase {
            return false;
        }
        log.line(&format!("external screen: {:?} -> {:?}", self.last_phase, phase));
        match phase {
            Phase::On => {
                if self.settings.output == Output::External && !self.settings.ext_confirmed && !self.confirm {
                    self.confirm = true;
                    app.screen = Screen::Confirm;
                }
                self.last_phase = phase;
            }
            Phase::Failed => {
                log.line("external screen: unavailable, back to the built-in screen");
                self.stop(app, log, Some(tr(app.lang, Str::NoticeExtUnavailable)));
                return true;
            }
            _ => self.last_phase = phase,
        }
        true
    }

    /// Frees the panel when the app leaves (the saved `output=external` is kept for the next start).
    fn shutdown(&mut self, log: &mut Log) {
        let phase = self.ext.phase();
        if phase != Phase::Off {
            self.ext.stop();
            self.confirm = false;
            self.last_phase = Phase::Off;
            log.line(&format!("external screen: stopped from {phase:?}"));
        }
    }
}

fn run(opts: &Options) {
    let mut log = Log::open(log::log_path());
    let plan = match build_plan(opts) {
        Ok(plan) => plan,
        Err(e) => {
            log.line(&format!("config: {e}"));
            fail(&e);
        }
    };
    let Plan { names, initial, tasks, configs, actions, lang, theme, mode, demo } = plan;
    let mut app = App::new(lang, theme, mode, opts.h, configs);
    app.actions = actions;
    gh0st::catch_signals();
    // before anything that starts a program: the link's descriptor must not be inherited
    let mut shell = Shell::new(Instant::now());
    let framebuffer = open_framebuffer(opts).unwrap_or_else(|e| {
        log.line(&format!("framebuffer: {e}"));
        fail(&e)
    });
    let mut keypads = Keypad::discover();
    if keypads.is_empty() {
        log.line("no keyboard found in /dev/input (the screen still works)");
    }
    let http: Arc<dyn Http> = Arc::new(Curl);
    let mut runtime = if demo {
        Runtime { names, states: Arc::new(Mutex::new(initial)), generation: Arc::new(AtomicU64::new(0)), poller: None }
    } else {
        let poller = Poller::start(tasks, initial, &http);
        let states = poller.states();
        let generation = poller.generation();
        Runtime { names, states, generation, poller: Some(poller) }
    };
    let mut driver = ExtDriver::new(Settings::load());
    let settings_text = format!("output={} ext_confirmed={}", driver.settings.output.as_str(), driver.settings.ext_confirmed);
    log.line(&format!(
        "zerolab {} lang={} theme={} mode={:?} widgets={} demo={demo} {settings_text}",
        env!("CARGO_PKG_VERSION"),
        app.lang.code(),
        app.theme.code(),
        app.mode,
        runtime.names.len()
    ));
    let mut fonts = Fonts::load_or_fallback(app.lang);
    let mut canvas = Canvas::new(opts.w, opts.h, 0);
    // the external panel is always drawn at 320x240, with the same UI code as the built-in screen
    let mut big = Canvas::new(EXT_W, EXT_H, 0);
    let mut router = KeyRouter::default();
    let start = Instant::now();
    let mut next_frame = start;
    let mut next_companion = start;
    let mut next_stats = start + STATS_EVERY;
    let mut last_generation = runtime.generation.load(Ordering::Acquire);
    let mut dirty = true;
    let mut quit = false;
    let mut framebuffer_error_at: Option<Instant> = None;
    let mut pending: Option<PendingTest> = None;
    let mut pending_actions: Vec<Receiver<Result<String, String>>> = Vec::new();
    let mut last_update = Some(SystemTime::now());
    let mut mire_sent = false;
    // counters of the current 5 s statistics window
    let mut stats_start = start;
    let mut stats_frames: u64 = 0;
    let mut stats_draw_us: u64 = 0;
    let mut stats_draw_worst_us: u64 = 0;
    let mut reported_dropped: u64 = 0;
    if driver.startup(&mut app, &mut log) {
        dirty = true;
        next_frame = Instant::now();
        next_companion = next_frame;
    }
    while !quit && !gh0st::quit_requested() {
        let now = Instant::now();
        match shell.follow(now, &mut keypads, &mut router, Keypad::discover) {
            Some(gh0st::Change::Resume) => {
                framebuffer.invalidate();
                next_frame = now;
                next_companion = now;
                dirty = true;
            }
            Some(gh0st::Change::Pause) | None => {}
        }
        for pad in &mut keypads {
            for ev in pad.poll() {
                shell.touch(now);
                for routed in router.on_event(ev, now) {
                    let Routed::Down(key) = routed else { continue };
                    if shell.behind {
                        continue;
                    }
                    // The Services wizard takes raw keys: typing in its form must never hit the F Z X C arrow remapping.
                    if app.screen == Screen::Services {
                        let outcome = app.services.on_key(key);
                        let mut changed = outcome.changed;
                        if app.services.poll() {
                            changed = true;
                        }
                        if app.services.take_reload() {
                            restart_pollers(&mut runtime, &mut app, opts, &mut log);
                            changed = true;
                        }
                        if outcome.back {
                            app.screen = Screen::Dashboard;
                            app.services.clear();
                            log.line("services: back to the dashboard");
                            changed = true;
                        }
                        if changed {
                            dirty = true;
                        }
                        continue;
                    }
                    // The entity picker takes raw keys too: in the filter field F Z X C are letters, never arrows.
                    if app.screen == Screen::Picker {
                        let outcome = app.picker.on_key(key);
                        let mut changed = outcome.changed;
                        if app.picker.poll() {
                            changed = true;
                        }
                        if app.picker.take_reload() {
                            restart_pollers(&mut runtime, &mut app, opts, &mut log);
                            changed = true;
                        }
                        if outcome.back {
                            app.screen = Screen::Dashboard;
                            app.picker.clear();
                            log.line("picker: back to the dashboard");
                            changed = true;
                        }
                        if changed {
                            dirty = true;
                        }
                        continue;
                    }
                    let action = match keymap::map_key(key) {
                        Some(action) => action,
                        None => match keymap::widget_key(key) {
                            Some(c) => Action::WidgetKey(c),
                            None => continue,
                        },
                    };
                    if action == Action::Refresh {
                        if driver.confirming() {
                            continue;
                        }
                        match &runtime.poller {
                            Some(poller) => {
                                poller.refresh();
                                log.line("refresh: polling every widget now");
                            }
                            None => log.line("refresh: the demo samples are fixed"),
                        }
                        continue;
                    }
                    let states = runtime.states.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let previous_lang = app.lang;
                    let previous_theme = app.theme;
                    let (flow, mut changed) = apply(&mut app, action, &states);
                    if app.lang != previous_lang {
                        ensure_fonts(&mut fonts, app.lang);
                        driver.remember_language(app.lang, &mut log);
                        changed = true;
                    }
                    if app.theme != previous_theme {
                        driver.remember_theme(app.theme, &mut log);
                        changed = true;
                    }
                    let mut switched = false;
                    match flow {
                        Flow::Test => {
                            if launch_test(&mut app, &runtime.names, &states, &mut pending, &mut log) {
                                changed = true;
                            }
                        }
                        Flow::ToggleExternal => {
                            changed = driver.toggle(&mut app, &mut log) || changed;
                            switched = true;
                        }
                        Flow::Confirm(yes) => {
                            changed = driver.answer(yes, &mut app, &mut log) || changed;
                            switched = true;
                        }
                        Flow::Services => {
                            open_services(&mut app, opts, demo, &mut log);
                            changed = true;
                        }
                        Flow::Picker => {
                            if open_picker(&mut app, opts, runtime.names.len(), &mut log) {
                                changed = true;
                            }
                        }
                        Flow::Perform { index, id, label } => match &runtime.poller {
                            Some(poller) => {
                                pending_actions.push(poller.perform(index, id));
                                log.line(&format!("action: requested {id} for widget {index}"));
                            }
                            None => {
                                let lang = app.lang;
                                app.show_action_result(lang, Ok(tr(lang, label).to_string()), Instant::now());
                                changed = true;
                                log.line(&format!("action: demo {id} for widget {index}"));
                            }
                        },
                        Flow::Quit => quit = true,
                        Flow::Continue => {}
                    }
                    if switched {
                        dirty = true;
                        next_frame = Instant::now();
                        next_companion = next_frame;
                        mire_sent = false;
                    }
                    if changed {
                        dirty = true;
                        if !matches!(action, Action::Up | Action::Down | Action::Left | Action::Right | Action::Select(_)) {
                            log.line(&format!(
                                "{action:?}: screen={} mode={:?} theme={} help={}",
                                screen_name(&app.screen),
                                app.mode,
                                app.theme.code(),
                                app.help
                            ));
                        }
                    }
                }
            }
        }
        if quit {
            break;
        }
        if poll_test(&mut app, &mut pending, &mut log) {
            dirty = true;
        }
        // Widget actions run on their poller threads and answer through channels; each result shows for 3 s.
        let action_now = Instant::now();
        let mut action_results = Vec::new();
        let mut action_index = 0;
        while action_index < pending_actions.len() {
            match pending_actions[action_index].try_recv() {
                Ok(result) => {
                    action_results.push(result);
                    pending_actions.swap_remove(action_index);
                }
                Err(TryRecvError::Empty) => action_index += 1,
                Err(TryRecvError::Disconnected) => {
                    action_results.push(Err("action thread stopped".to_string()));
                    pending_actions.swap_remove(action_index);
                }
            }
        }
        for result in action_results {
            log.line(&format!("action: finished (ok={})", result.is_ok()));
            let lang = app.lang;
            app.show_action_result(lang, result, action_now);
            dirty = true;
        }
        if app.tick(Instant::now()) {
            dirty = true;
        }
        // A Services sign-in thread may finish between two key events (or while the wizard is idle).
        if app.screen == Screen::Services {
            let mut changed = app.services.poll();
            if app.services.take_reload() {
                restart_pollers(&mut runtime, &mut app, opts, &mut log);
                changed = true;
            }
            if changed {
                dirty = true;
            }
        }
        // The entity list of the picker arrives on its own thread.
        if app.screen == Screen::Picker {
            let mut changed = app.picker.poll();
            if app.picker.take_reload() {
                restart_pollers(&mut runtime, &mut app, opts, &mut log);
                changed = true;
            }
            if changed {
                dirty = true;
            }
        }
        let generation = runtime.generation.load(Ordering::Acquire);
        if generation != last_generation {
            last_generation = generation;
            last_update = Some(SystemTime::now());
            dirty = true;
        }
        let now = Instant::now();
        if driver.poll(&mut app, &mut log) {
            dirty = true;
            next_frame = now;
            next_companion = now;
            mire_sent = false;
        }

        let now = Instant::now();
        let external_mode = driver.on();
        let external_on = driver.phase() == Phase::On;

        // While the confirmation is pending the external panel shows the six test bands.
        if !shell.behind && external_on && driver.confirming() && !mire_sent {
            companion::draw_mire(&mut big);
            driver.push(&big);
            mire_sent = true;
        }
        if !driver.confirming() {
            mire_sent = false;
        }

        // A full 320x240 picture for the external panel; push never waits for the worker.
        if !shell.behind && external_on && !driver.confirming() && now >= next_frame {
            if dirty {
                let states = runtime.states.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let at = Instant::now();
                draw_screen(&mut big, &fonts, &app, &runtime.names, &states);
                driver.push(&big);
                record_draw(&mut stats_frames, &mut stats_draw_us, &mut stats_draw_worst_us, at.elapsed());
                dirty = false;
            }
            next_frame = next_due(next_frame, now, FRAME);
        }

        // Built-in screen alone: the dashboard, detail or report as before.
        if !shell.behind && !external_mode && now >= next_frame {
            if dirty {
                let states = runtime.states.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let at = Instant::now();
                draw_screen(&mut canvas, &fonts, &app, &runtime.names, &states);
                record_draw(&mut stats_frames, &mut stats_draw_us, &mut stats_draw_worst_us, at.elapsed());
                if let Err(e) = framebuffer.present(&canvas) {
                    // a screen that keeps failing would fill the log ten times a second
                    if framebuffer_error_at.is_none_or(|at| now.duration_since(at) >= Duration::from_secs(10)) {
                        log.line(&format!("framebuffer: {e}"));
                        framebuffer_error_at = Some(now);
                    }
                }
                dirty = false;
            }
            next_frame = next_due(next_frame, now, FRAME);
        }

        // Built-in screen while the external panel is driven: the companion view (or the confirmation), at 10 Hz only.
        if !shell.behind && external_mode && now >= next_companion {
            let at = Instant::now();
            if driver.confirming() {
                draw_confirm(&mut canvas, &fonts, &app);
            } else if app.screen == Screen::Services {
                // the wizard stays on the built-in screen too while the panel shows it
                app.services.draw(&mut canvas, &fonts, app.lang, app.theme);
            } else if app.screen == Screen::Picker {
                app.picker.draw(&mut canvas, &fonts, app.lang, app.theme);
            } else {
                let states = runtime.states.lock().unwrap_or_else(|e| e.into_inner()).clone();
                companion::draw(&mut canvas, &fonts, &app, &runtime.names, &states, last_update);
            }
            record_draw(&mut stats_frames, &mut stats_draw_us, &mut stats_draw_worst_us, at.elapsed());
            if let Err(e) = framebuffer.present(&canvas) {
                if framebuffer_error_at.is_none_or(|at| now.duration_since(at) >= Duration::from_secs(10)) {
                    log.line(&format!("framebuffer: {e}"));
                    framebuffer_error_at = Some(now);
                }
            }
            next_companion = next_due(next_companion, now, COMPANION_FRAME);
        }

        let now = Instant::now();
        if now >= next_stats {
            let elapsed_s = now.saturating_duration_since(stats_start).as_secs_f64().max(0.001);
            let ext_stats = driver.take_interval();
            let dropped_total = driver.dropped();
            let dropped = dropped_total.saturating_sub(reported_dropped);
            reported_dropped = dropped_total;
            let draw_avg = stats_draw_us as f64 / 1000.0 / stats_frames.max(1) as f64;
            let draw_worst = stats_draw_worst_us as f64 / 1000.0;
            let send_avg = ext_stats.send_us as f64 / 1000.0 / ext_stats.frames.max(1) as f64;
            let send_worst = ext_stats.worst_us as f64 / 1000.0;
            log.line(&format!(
                "stats: {:.1} img/s, dessin moy {:.1} ms pire {:.1} ms, envoi moy {:.1} ms pire {:.1} ms, {} lignes ecrites, {} abandonnees",
                stats_frames as f64 / elapsed_s,
                draw_avg,
                draw_worst,
                send_avg,
                send_worst,
                ext_stats.rows,
                dropped
            ));
            stats_frames = 0;
            stats_draw_us = 0;
            stats_draw_worst_us = 0;
            stats_start = now;
            next_stats = now + STATS_EVERY;
        }

        let due = if external_on && !driver.confirming() {
            next_frame.min(next_companion)
        } else if external_mode {
            next_companion
        } else {
            next_frame
        };
        let due = due.min(next_stats);
        let wait = due.saturating_duration_since(Instant::now());
        shell.sleep(keypads.iter().map(Keypad::fd), Instant::now(), Some(wait));
    }
    driver.shutdown(&mut log);
    if let Some(poller) = runtime.poller.take() {
        poller.stop();
    }
    // leave a black screen rather than the last picture
    canvas.fill_rect(0, 0, opts.w, opts.h, 0);
    let _ = framebuffer.present(&canvas);
    log.line("bye");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let opts = Options::parse(&args[1..]).unwrap_or_else(|e| fail_usage(&e));
    if opts.help {
        println!("{}", usage());
        return;
    }
    // `--add` runs the terminal wizard and exits with its status before any framebuffer or keyboard opening.
    if let Some((kind, rest)) = &opts.add {
        std::process::exit(add_cli::run(kind, rest));
    }
    if let Some(out) = &opts.png {
        render_png(&opts, out);
        return;
    }
    run(&opts);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::fs;

    fn opts(args: &[&str]) -> Result<Options, String> {
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        Options::parse(&owned)
    }

    #[test]
    fn options_defaults_and_full_command_line() {
        let d = opts(&[]).unwrap();
        assert_eq!((d.w, d.h), (320, 170));
        assert!(!d.demo && d.png.is_none() && d.lang.is_none() && d.theme.is_none() && d.config.is_none());
        assert_eq!((d.scene, d.select, d.page, d.scroll), (SceneOpt::Dashboard, 0, None, 0));
        assert_eq!((d.add.as_ref(), d.help), (None, false));
        assert!(usage().contains("--add") && usage().contains("proxmox|homeassistant|truenas") && usage().contains("--page"));
        let help = opts(&["--help"]).unwrap();
        assert!(help.help && help.add.is_none());
        let add = opts(&["--add", "proxmox", "--config", "/tmp/services.json", "--lang", "en"]).unwrap();
        assert_eq!(
            add.add,
            Some((
                "proxmox".to_string(),
                vec!["--config".to_string(), "/tmp/services.json".to_string(), "--lang".to_string(), "en".to_string()]
            ))
        );
        assert!(!add.demo && add.png.is_none() && !add.help, "--add is not mixed with UI options");
        let bare = opts(&["--add"]).unwrap();
        assert_eq!(bare.add, Some((String::new(), Vec::new())), "missing kind reaches add_cli, which reports usage");
        let add_help = opts(&["--add", "truenas", "--help"]).unwrap();
        assert_eq!(add_help.add, Some(("truenas".to_string(), vec!["--help".to_string()])));
        let o = opts(&[
            "--demo",
            "--png",
            "/tmp/out.png",
            "--size",
            "320x240",
            "--lang",
            "ja",
            "--theme",
            "light",
            "--config",
            "/tmp/conf.json",
            "--scene",
            "detail",
            "--select",
            "3",
            "--page",
            "2",
            "--scroll",
            "2",
        ])
        .unwrap();
        assert!(o.demo);
        assert_eq!(o.png.as_deref(), Some(Path::new("/tmp/out.png")));
        assert_eq!((o.w, o.h), (320, 240));
        assert_eq!(o.lang, Some(Lang::Ja));
        assert_eq!(o.theme, Some(ThemeKind::Light));
        assert_eq!(o.config.as_deref(), Some(Path::new("/tmp/conf.json")));
        assert_eq!(o.scene, SceneOpt::Detail);
        assert_eq!(o.select, 3);
        assert_eq!(o.page, Some(2));
        assert_eq!(o.scroll, 2);
        for scene in ["dashboard", "detail", "report", "companion", "confirm", "services", "form", "connecting", "error", "picker"] {
            assert_eq!(opts(&["--scene", scene]).unwrap().scene, parse_scene(scene).unwrap());
        }
        for bad in [
            vec!["--size", "320"],
            vec!["--size", "0x170"],
            vec!["--size", "320x2049"],
            vec!["--lang", "de"],
            vec!["--theme", "blue"],
            vec!["--png"],
            vec!["--scene", "grid"],
            vec!["--scene"],
            vec!["--select", "x"],
            vec!["--select", "-1"],
            vec!["--select"],
            vec!["--page", "0"],
            vec!["--page", "-1"],
            vec!["--page", "x"],
            vec!["--page"],
            vec!["--scroll", "1.5"],
            vec!["--scroll"],
            vec!["--bogus"],
        ] {
            assert!(opts(&bad).is_err(), "{bad:?}");
        }
        for lang in ["fr", "en", "ja", "zh"] {
            assert!(opts(&["--lang", lang]).is_ok());
        }
    }

    #[test]
    fn demo_has_healthy_warning_down_and_unreachable_tiles() {
        let entries = demo_entries();
        assert!(entries.len() >= 14, "three pages of six at 320x170 plus room to spare");
        assert!(entries.iter().any(|(_, s)| s.health == Health::Ok));
        assert!(entries.iter().any(|(_, s)| s.health == Health::Warn));
        assert!(entries.iter().any(|(_, s)| s.health == Health::Down));
        assert!(entries
            .iter()
            .any(|(_, s)| s.health == Health::Down && (s.detail.contains("network") || s.detail.contains("unreachable"))));
        // every tile has enough detail lines to fill and scroll its screen
        assert!(entries.iter().all(|(_, s)| s.lines.len() > 4));
        // no real address anywhere in the samples
        assert!(entries.iter().all(|(n, s)| !n.contains('.')
            && !s.detail.contains("http://")
            && !s.detail.contains("https://")
            && s.lines.iter().all(|l| !l.text.contains("http://") && !l.text.contains("https://") && !l.text.contains('@'))));
        // automatic pagination gives at least three pages on the built-in screen and two on the external panel
        let names: Vec<Option<&str>> = entries.iter().map(|_| None).collect();
        let p170 = zerolab_ui::tiles::paginate(&names, Mode::Grid, SCREEN_H);
        let p240 = zerolab_ui::tiles::paginate(&names, Mode::Grid, EXT_H);
        assert!(p170.len() >= 3, "{} pages at 170", p170.len());
        assert_eq!(p240.len(), entries.len().div_ceil(9));
        assert!(p170.iter().all(|p| p.len() <= 6));
        assert!(p240.iter().all(|p| p.len() <= 9));
    }

    #[test]
    fn demo_renders_a_non_empty_png() {
        let o = Options { demo: true, ..Options::default() };
        let Plan { names, initial, configs, lang, theme, mode, .. } = build_plan(&o).unwrap();
        let fonts = Fonts::fallback();
        let app = App::new(lang, theme, mode, o.h, configs);
        let mut canvas = Canvas::new(o.w, o.h, 0);
        draw_screen(&mut canvas, &fonts, &app, &names, &initial);
        let colors: HashSet<u32> = (0..o.w).flat_map(|x| (0..o.h).map(move |y| (x, y))).map(|(x, y)| canvas.get(x, y).unwrap()).collect();
        assert!(colors.len() > 4, "the grid drew several colours: {}", colors.len());
        let path = std::env::temp_dir().join(format!("zerolab-app-demo-{}.png", std::process::id()));
        screenshot::write_png(&path, &canvas.to_rgba(), o.w as u32, o.h as u32).unwrap();
        let bytes = fs::read(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
        assert!(bytes.len() > o.w as usize * o.h as usize / 8, "a real picture, not an empty PNG");
    }

    #[test]
    fn page_option_renders_the_requested_page() {
        let dir = std::env::temp_dir();
        let mut bytes = Vec::new();
        for page in [1usize, 2, 3] {
            let path = dir.join(format!("zerolab-app-page-{}-{page}.png", std::process::id()));
            // Pin language and theme so a settings file (or another test changing HOME) cannot alter the capture.
            let opts = Options { demo: true, page: Some(page), lang: Some(Lang::En), theme: Some(ThemeKind::Dark), ..Options::default() };
            render_png(&opts, &path);
            let picture = fs::read(&path).unwrap();
            let _ = fs::remove_file(&path);
            assert!(picture.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]), "page {page}");
            bytes.push(picture);
        }
        assert_ne!(bytes[0], bytes[1], "page 2 is not page 1");
        assert_ne!(bytes[1], bytes[2], "page 3 is not page 2");
        // An out-of-range page is clamped to the last page, like --select clamps to the last tile.
        let path = dir.join(format!("zerolab-app-page-{}-far.png", std::process::id()));
        let opts = Options { demo: true, page: Some(99), lang: Some(Lang::En), theme: Some(ThemeKind::Dark), ..Options::default() };
        render_png(&opts, &path);
        let far = fs::read(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert_eq!(far, bytes[2], "page 99 falls back to the last page");
        // `page_start` clamps and reports the global index of the page's first tile (14 demo tiles, 3 pages at 170).
        let app = App::new(Lang::En, ThemeKind::Dark, Mode::Grid, 170, Vec::new());
        assert_eq!(app.page_start(14, 1), Some(0));
        assert_eq!(app.page_start(14, 2), Some(6));
        assert_eq!(app.page_start(14, 3), Some(12));
        assert_eq!(app.page_start(14, 99), Some(12));
        assert_eq!(app.page_start(0, 1), None);
        // The 320x240 panel fits 9 tiles per page: the second page starts at index 9.
        let tall = App::new(Lang::En, ThemeKind::Dark, Mode::Grid, 240, Vec::new());
        assert_eq!(tall.page_start(14, 2), Some(9));
        assert_eq!(tall.page_start(14, 3), Some(9), "only two pages on the external-size grid");
    }

    /// A test environment: `HOME`, `ZEROLAB_CONFIG`, `ZEROLAB_EXT_FILE` and `ZEROLAB_MIN_OFF_MS=0`, restored on drop.
    struct TestEnv {
        _lock: std::sync::MutexGuard<'static, ()>,
        dir: PathBuf,
        home: PathBuf,
        ext_file: PathBuf,
        old: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl TestEnv {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let lock = crate::ext::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("zerolab-app-main-{}-{id}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let home = dir.join("home");
            let ext_file = dir.join("ext.bin");
            let config_env = dir.join("no-config.json");
            fs::create_dir_all(&home).unwrap();
            let mut old = Vec::new();
            for (key, value) in [
                ("HOME", home.clone().into_os_string()),
                ("ZEROLAB_CONFIG", config_env.clone().into_os_string()),
                ("ZEROLAB_EXT_FILE", ext_file.clone().into_os_string()),
                ("ZEROLAB_MIN_OFF_MS", std::ffi::OsString::from("0")),
            ] {
                old.push((key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            Self { _lock: lock, dir, home, ext_file, old }
        }

        fn settings_file(&self) -> PathBuf {
            self.home.join(".config/zerolab/settings.json")
        }

        fn config_file(&self) -> PathBuf {
            self.home.join(".config/zerolab/config.json")
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            for (key, value) in &self.old {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn test_app() -> App {
        App::new(Lang::Fr, ThemeKind::Dark, Mode::Grid, SCREEN_H, vec![None; 4])
    }

    fn wait_active(driver: &mut ExtDriver, app: &mut App, log: &mut Log) -> Phase {
        let started = Instant::now();
        loop {
            driver.poll(app, log);
            let phase = driver.phase();
            if phase == Phase::On || phase == Phase::Failed || phase == Phase::Off || started.elapsed() > Duration::from_secs(3) {
                return phase;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn first_activation_asks_confirms_on_enter_and_saves_the_settings() {
        let env = TestEnv::new("first");
        let mut log = Log::open(None);
        let mut app = test_app();
        let mut driver = ExtDriver::new(Settings::default());
        assert!(!driver.on());
        assert!(driver.toggle(&mut app, &mut log));
        assert!(driver.on());
        assert_eq!(app.h, EXT_H);
        // output=external is saved at once, ext_confirmed is still false
        let saved = Settings::load_from(&env.settings_file());
        assert_eq!((saved.output, saved.ext_confirmed), (Output::External, false));
        assert_eq!(wait_active(&mut driver, &mut app, &mut log), Phase::On);
        assert!(driver.confirming());
        assert_eq!(app.screen, Screen::Confirm);
        // the external panel can receive a picture (the file link accepts it)
        let mut big = Canvas::new(EXT_W, EXT_H, 0);
        companion::draw_mire(&mut big);
        driver.push(&big);
        let started = Instant::now();
        while driver.ext.sent() == 0 && started.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(driver.ext.sent(), 1);
        assert!(fs::read(&env.ext_file).unwrap().len() == ext::PICTURE_BYTES);
        // Enter = yes: confirmed, saved, dashboard shown
        assert!(driver.answer(true, &mut app, &mut log));
        assert!(!driver.confirming());
        assert_eq!(app.screen, Screen::Dashboard);
        let saved = Settings::load_from(&env.settings_file());
        assert_eq!((saved.output, saved.ext_confirmed), (Output::External, true));
        // E again returns to the built-in screen and stops the panel cleanly
        let stopped = Instant::now();
        assert!(driver.toggle(&mut app, &mut log));
        assert!(stopped.elapsed() < Duration::from_secs(2));
        assert!(!driver.on());
        assert_eq!(driver.phase(), Phase::Off);
        assert_eq!(app.h, SCREEN_H);
        let saved = Settings::load_from(&env.settings_file());
        assert_eq!((saved.output, saved.ext_confirmed), (Output::Internal, true));
    }

    #[test]
    fn first_activation_no_goes_back_without_confirming() {
        let env = TestEnv::new("no");
        let mut log = Log::open(None);
        let mut app = test_app();
        let mut driver = ExtDriver::new(Settings::default());
        assert!(driver.toggle(&mut app, &mut log));
        assert_eq!(wait_active(&mut driver, &mut app, &mut log), Phase::On);
        assert!(driver.confirming());
        assert_eq!(app.screen, Screen::Confirm);
        assert!(driver.answer(false, &mut app, &mut log));
        assert!(!driver.confirming());
        assert!(!driver.on());
        assert_eq!(driver.phase(), Phase::Off);
        assert_eq!(app.screen, Screen::Dashboard);
        assert_eq!(app.h, SCREEN_H);
        let saved = Settings::load_from(&env.settings_file());
        assert_eq!((saved.output, saved.ext_confirmed), (Output::Internal, false));
    }

    #[test]
    fn startup_restarts_on_the_external_screen_only_when_confirmed() {
        let env = TestEnv::new("startup");
        let mut log = Log::open(None);
        // output=external but not confirmed: stays inside
        Settings { output: Output::External, ext_confirmed: false, ..Settings::default() }.save_to(&env.settings_file()).unwrap();
        let mut driver = ExtDriver::new(Settings::load());
        let mut app = test_app();
        assert!(!driver.startup(&mut app, &mut log));
        assert!(!driver.on());
        // confirmed: starts on the external screen right away, no question
        Settings { output: Output::External, ext_confirmed: true, ..Settings::default() }.save_to(&env.settings_file()).unwrap();
        let mut driver = ExtDriver::new(Settings::load());
        let mut app = test_app();
        assert!(driver.startup(&mut app, &mut log));
        assert!(driver.on());
        assert_eq!(app.h, EXT_H);
        assert_eq!(wait_active(&mut driver, &mut app, &mut log), Phase::On);
        assert!(!driver.confirming());
        assert_eq!(app.screen, Screen::Dashboard);
        // leaving keeps output=external for the next start and cuts the panel
        driver.shutdown(&mut log);
        assert_eq!(driver.phase(), Phase::Off);
        let saved = Settings::load_from(&env.settings_file());
        assert_eq!((saved.output, saved.ext_confirmed), (Output::External, true));
    }

    #[test]
    fn a_failing_panel_falls_back_to_the_built_in_screen_with_a_notice() {
        let env = TestEnv::new("fail");
        // make the file link fail: its folder is a plain file, not a directory
        let broken = env.dir.join("not-a-dir");
        fs::write(&broken, b"x").unwrap();
        std::env::set_var("ZEROLAB_EXT_FILE", broken.join("ext.bin"));
        let mut log = Log::open(None);
        let mut app = test_app();
        let mut driver = ExtDriver::new(Settings { output: Output::External, ext_confirmed: true, ..Settings::default() });
        assert!(driver.startup(&mut app, &mut log));
        assert_eq!(wait_active(&mut driver, &mut app, &mut log), Phase::On);
        let big = Canvas::new(EXT_W, EXT_H, 0);
        driver.push(&big);
        let started = Instant::now();
        let mut fell_back = false;
        while started.elapsed() < Duration::from_secs(3) {
            if driver.phase() == Phase::Failed {
                assert!(driver.poll(&mut app, &mut log));
                fell_back = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(fell_back, "the failed write was noticed");
        assert!(!driver.on());
        assert_eq!(driver.phase(), Phase::Off);
        assert_eq!(app.h, SCREEN_H);
        assert_eq!(app.screen, Screen::Dashboard);
        assert!(app.notice.is_some());
        let saved = Settings::load_from(&env.settings_file());
        assert_eq!(saved.output, Output::Internal);
    }

    #[test]
    fn f2_cycles_the_language_fr_en_ja_zh_and_confirm_ignores_it() {
        assert_eq!(keymap::map_key(zerostack_platform::input::Key::F2), Some(Action::ToggleLang));
        let states = vec![WidgetState::down("x")];
        let mut app = test_app();
        assert_eq!(app.lang, Lang::Fr);
        // dashboard and help page
        for want in [Lang::En, Lang::Ja, Lang::Zh, Lang::Fr] {
            assert_eq!(apply(&mut app, Action::ToggleLang, &states), (Flow::Continue, true));
            assert_eq!(app.lang, want);
        }
        assert_eq!(apply(&mut app, Action::ToggleHelp, &states), (Flow::Continue, true));
        assert_eq!(apply(&mut app, Action::ToggleLang, &states), (Flow::Continue, true));
        assert_eq!(app.lang, Lang::En);
        app.help = false;
        // detail and report screens keep the language shortcut
        app.screen = Screen::Detail { scroll: 0 };
        assert_eq!(apply(&mut app, Action::ToggleLang, &states), (Flow::Continue, true));
        assert_eq!(app.lang, Lang::Ja);
        app.show_report(demo_report(&states[0]), ReportBack::Dashboard, 0);
        assert_eq!(apply(&mut app, Action::ToggleLang, &states), (Flow::Continue, true));
        assert_eq!(app.lang, Lang::Zh);
        // the confirmation question only answers Enter/Esc/E: F2 and T do nothing there
        app.screen = Screen::Confirm;
        assert_eq!(apply(&mut app, Action::ToggleLang, &states), (Flow::Continue, false));
        assert_eq!(apply(&mut app, Action::ToggleTheme, &states), (Flow::Continue, false));
        assert_eq!((app.lang, app.theme), (Lang::Zh, ThemeKind::Dark));
    }

    #[test]
    fn ensure_fonts_reloads_the_chinese_face_and_back() {
        if Fonts::load(Lang::Ja).is_err() {
            return; // no Noto Sans CJK on this machine: only the fontless fallback
        }
        let mut fonts = Fonts::load_or_fallback(Lang::Fr);
        assert!(fonts.serves(Lang::En) && fonts.serves(Lang::Ja), "fr, en and ja share the Japanese face");
        ensure_fonts(&mut fonts, Lang::Zh);
        assert!(fonts.serves(Lang::Zh) && !fonts.serves(Lang::Ja) && !fonts.serves(Lang::Fr));
        ensure_fonts(&mut fonts, Lang::Ja);
        assert!(fonts.serves(Lang::Ja) && fonts.serves(Lang::Fr) && !fonts.serves(Lang::Zh));
        ensure_fonts(&mut fonts, Lang::Fr);
        assert!(fonts.serves(Lang::Fr));
    }

    #[test]
    fn f2_and_t_persist_language_and_theme_in_settings() {
        use std::os::unix::fs::PermissionsExt;
        let env = TestEnv::new("persist");
        let mut log = Log::open(None);
        let mut app = test_app();
        let mut driver = ExtDriver::new(Settings::load());
        assert_eq!(apply(&mut app, Action::ToggleLang, &[]), (Flow::Continue, true));
        assert_eq!(app.lang, Lang::En);
        driver.remember_language(app.lang, &mut log);
        let saved = Settings::load_from(&env.settings_file());
        assert_eq!((saved.language, saved.theme), (Some(Lang::En), None));
        assert_eq!(apply(&mut app, Action::ToggleTheme, &[]), (Flow::Continue, true));
        assert_eq!(app.theme, ThemeKind::Light);
        driver.remember_theme(app.theme, &mut log);
        let saved = Settings::load_from(&env.settings_file());
        assert_eq!((saved.language, saved.theme), (Some(Lang::En), Some(ThemeKind::Light)));
        assert_eq!((saved.output, saved.ext_confirmed), (Output::Internal, false), "other settings are kept");
        assert_eq!(fs::metadata(env.settings_file()).unwrap().permissions().mode() & 0o777, 0o600);
        // F2 again persists ja; a later start reads the choice back
        assert_eq!(apply(&mut app, Action::ToggleLang, &[]), (Flow::Continue, true));
        driver.remember_language(app.lang, &mut log);
        assert_eq!(Settings::load_from(&env.settings_file()).language, Some(Lang::Ja));
        let plan = build_plan(&Options { demo: true, ..Options::default() }).unwrap();
        assert_eq!((plan.lang, plan.theme), (Lang::Ja, ThemeKind::Light));
    }

    #[test]
    fn language_and_theme_priority_is_option_then_settings_then_config_then_default() {
        let env = TestEnv::new("priority");
        let path = env.config_file();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{\"language\":\"zh\",\"theme\":\"light\"}").unwrap();
        let base = Options::default();
        // config.json alone
        let plan = build_plan(&base).unwrap();
        assert_eq!((plan.lang, plan.theme), (Lang::Zh, ThemeKind::Light));
        // settings.json wins over config.json
        Settings { language: Some(Lang::Ja), theme: Some(ThemeKind::Dark), ..Settings::default() }.save_to(&env.settings_file()).unwrap();
        let plan = build_plan(&base).unwrap();
        assert_eq!((plan.lang, plan.theme), (Lang::Ja, ThemeKind::Dark));
        // --lang/--theme win over settings
        let cli = Options { lang: Some(Lang::En), theme: Some(ThemeKind::Light), ..Options::default() };
        let plan = build_plan(&cli).unwrap();
        assert_eq!((plan.lang, plan.theme), (Lang::En, ThemeKind::Light));
        // a partial settings file only overrides what it has: theme still comes from config.json
        Settings { language: Some(Lang::Fr), ..Settings::default() }.save_to(&env.settings_file()).unwrap();
        let plan = build_plan(&base).unwrap();
        assert_eq!((plan.lang, plan.theme), (Lang::Fr, ThemeKind::Light));
        // nothing anywhere: fr and dark
        fs::remove_file(env.settings_file()).unwrap();
        fs::remove_file(&path).unwrap();
        let plan = build_plan(&base).unwrap();
        assert_eq!((plan.lang, plan.theme), (Lang::Fr, ThemeKind::Dark));
        // demo mode: options then settings then the same defaults, without reading config
        let plan = build_plan(&Options { demo: true, ..Options::default() }).unwrap();
        assert_eq!((plan.lang, plan.theme), (Lang::Fr, ThemeKind::Dark));
        Settings { language: Some(Lang::Zh), theme: Some(ThemeKind::Light), ..Settings::default() }.save_to(&env.settings_file()).unwrap();
        let plan = build_plan(&Options { demo: true, ..Options::default() }).unwrap();
        assert_eq!((plan.lang, plan.theme), (Lang::Zh, ThemeKind::Light));
        let cli = Options { demo: true, lang: Some(Lang::Ja), theme: Some(ThemeKind::Dark), ..Options::default() };
        let plan = build_plan(&cli).unwrap();
        assert_eq!((plan.lang, plan.theme), (Lang::Ja, ThemeKind::Dark));
    }
}
