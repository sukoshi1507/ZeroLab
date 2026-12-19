// SPDX-License-Identifier: MIT
//! Direct output to the external 320x240 screen of the display kit, and the small settings file that goes with it.
//!
//! There is no service: the worker thread owns the panel through `zerolab-ext` (SPI, GPIO and the 5 V rail, including the
//! cool-down the crate waits before powering the rail again). Starting a panel takes seconds, and a picture takes tens of
//! milliseconds on a bus shared with the built-in screen, so neither runs on the caller's thread.
//!
//! One picture is in flight at a time; a picture pushed meanwhile waits in a single slot, replaced by newer ones (the
//! replaced picture is counted as dropped). Only the rows that changed since the previous picture are sent to the panel.
//! `ZEROLAB_EXT_FILE` stands a plain file in for the panel on a PC (each picture is written whole, big endian, as the panel
//! would get it); `ZEROLAB_MIN_OFF_MS` is read by `zerolab-ext`.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, sleep, JoinHandle};
use std::time::{Duration, Instant};

use zerolab_ext::hardware::{self, Real, RealDisplay};
use zerolab_ext::{Display, Hardware, HwError, H, W};
use zerolab_ui::{Lang, ThemeKind};
use zerostack_platform::fb::changed_row_runs;
use zerostack_platform::Canvas;

/// Bytes of a whole picture for the panel (RGB565, big endian).
pub const PICTURE_BYTES: usize = W * H * 2;

/// How long `stop` waits for the worker to close the panel before cutting the 5 V itself.
const SHUTDOWN_WAIT: Duration = Duration::from_millis(1500);

const PHASE_OFF: u8 = 0;
const PHASE_STARTING: u8 = 1;
const PHASE_ON: u8 = 2;
const PHASE_FAILED: u8 = 3;

/// Where the external output is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Nothing started, or stopped.
    Off,
    /// The worker is powering the rail and initialising the panel.
    Starting,
    /// The panel is receiving pictures.
    On,
    /// The worker gave up (busy, no SPI, write failed); call `stop` before trying again.
    Failed,
}

/// Counters of the pictures sent since the last [`ExtOutput::take_interval`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IntervalStats {
    pub frames: u64,
    pub rows: u64,
    /// Sum of the send durations of the frames, in microseconds.
    pub send_us: u64,
    /// Worst send duration of the interval, in microseconds.
    pub worst_us: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtError {
    /// Another program owns the panel.
    Busy(String),
    Other(String),
}

/// One open conversation with the panel.
trait Link: Send {
    /// Shows a whole 320x240 picture (RGB565 big endian). Only the rows that changed need to be sent; returns how many rows
    /// were written.
    fn frame(&mut self, picture: &[u8]) -> Result<usize, ExtError>;
    /// Blanks and sleeps the panel, then cuts the 5 V. Best effort.
    fn close(self: Box<Self>);
}

trait Connect: Send {
    fn connect(&mut self) -> Result<Box<dyn Link>, ExtError>;
}

fn map_hw(e: HwError) -> ExtError {
    match e {
        HwError::Busy(t) => ExtError::Busy(t),
        HwError::Failed(t) => ExtError::Other(t),
    }
}

/// Inclusive runs of rows that differ between two pictures.
fn changed_runs(previous: &[u8], current: &[u8]) -> Vec<(usize, usize)> {
    changed_row_runs(previous, current, W * 2)
}

/// Converts a 320x240 canvas to the panel's RGB565 big-endian layout. Other sizes are refused.
fn picture_from_canvas(canvas: &Canvas) -> Option<Vec<u8>> {
    if canvas.w != W as i32 || canvas.h != H as i32 {
        return None;
    }
    let little = canvas.to_rgb565();
    let mut out = Vec::with_capacity(PICTURE_BYTES);
    for pair in little.as_chunks::<2>().0 {
        out.push(pair[1]);
        out.push(pair[0]);
    }
    Some(out)
}

/// The previous picture and the row runs to write; shared by the real panel and testable with a fake one.
#[derive(Default)]
struct RowWriter {
    previous: Vec<u8>,
}

impl RowWriter {
    /// Sends the changed rows (or the whole picture) and returns how many rows were written.
    fn send<D: Display>(&mut self, display: &mut D, picture: &[u8], whole: bool) -> Result<usize, ExtError> {
        if picture.len() != PICTURE_BYTES {
            return Err(ExtError::Other(format!("picture is {} bytes, expected {PICTURE_BYTES}", picture.len())));
        }
        let runs = if whole || self.previous.len() != picture.len() { vec![(0, H - 1)] } else { changed_runs(&self.previous, picture) };
        let mut rows = 0usize;
        for (y0, y1) in runs {
            display.write_rows(y0, &picture[y0 * W * 2..(y1 + 1) * W * 2]).map_err(|e| ExtError::Other(format!("write failed: {e}")))?;
            rows += y1 - y0 + 1;
        }
        self.previous.clear();
        self.previous.extend_from_slice(picture);
        Ok(rows)
    }
}

/// Drives the panel directly from this process.
struct RealConnect;

impl Connect for RealConnect {
    fn connect(&mut self) -> Result<Box<dyn Link>, ExtError> {
        let mut hw = Real { speed_hz: 50_000_000 };
        let display = hw.acquire().map_err(map_hw)?;
        Ok(Box::new(RealLink { hw, display: Some(display), writer: RowWriter::default() }))
    }
}

struct RealLink {
    hw: Real,
    display: Option<RealDisplay>,
    writer: RowWriter,
}

impl Link for RealLink {
    fn frame(&mut self, picture: &[u8]) -> Result<usize, ExtError> {
        let Some(display) = self.display.as_mut() else {
            return Err(ExtError::Other("the panel is closed".into()));
        };
        self.writer.send(display, picture, false)
    }

    fn close(mut self: Box<Self>) {
        if let Some(display) = self.display.as_mut() {
            let black = vec![0u8; PICTURE_BYTES];
            let _ = self.writer.send(display, &black, true);
        }
        if let Some(display) = self.display.take() {
            self.hw.release(display);
        }
    }
}

/// A file in the place of the panel, for tests on a PC (`ZEROLAB_EXT_FILE`). Each picture replaces the file as a whole,
/// big endian, as the panel would get it.
struct FileConnect(PathBuf);

struct FileLink(PathBuf);

impl Connect for FileConnect {
    fn connect(&mut self) -> Result<Box<dyn Link>, ExtError> {
        Ok(Box::new(FileLink(self.0.clone())))
    }
}

impl Link for FileLink {
    fn frame(&mut self, picture: &[u8]) -> Result<usize, ExtError> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = self.0.file_name().and_then(|n| n.to_str()).unwrap_or("ext").to_string();
        let tmp = self.0.with_file_name(format!(".{name}.{}.{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let result = (|| -> io::Result<()> {
            fs::write(&tmp, picture)?;
            fs::rename(&tmp, &self.0)
        })();
        result.map_err(|e| {
            let _ = fs::remove_file(&tmp);
            ExtError::Other(e.to_string())
        })?;
        Ok(H)
    }

    fn close(self: Box<Self>) {}
}

fn connect_from_env() -> Box<dyn Connect> {
    match std::env::var_os("ZEROLAB_EXT_FILE").filter(|p| !p.is_empty()) {
        Some(path) => Box::new(FileConnect(PathBuf::from(path))),
        None => Box::new(RealConnect),
    }
}

#[derive(Default)]
struct Stats {
    sent: AtomicU64,
    dropped: AtomicU64,
    /// Counters of the current 5 s window, reset by `take_interval`.
    frames: AtomicU64,
    rows: AtomicU64,
    send_us: AtomicU64,
    worst_us: AtomicU64,
}

#[derive(Default)]
struct SharedState {
    in_flight: bool,
    /// The picture handed to the worker for the current in-flight slot, not yet taken by it.
    current: Option<Vec<u8>>,
    /// One waiting slot, replaced by newer pictures while one is in flight.
    pending: Option<Vec<u8>>,
    shutdown: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<SharedState>,
    cv: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, SharedState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Worker {
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
}

/// Output to the external screen. Nothing is opened until [`ExtOutput::start`].
pub struct ExtOutput {
    worker: Option<Worker>,
    phase: Arc<AtomicU8>,
    stats: Arc<Stats>,
}

impl Default for ExtOutput {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtOutput {
    pub fn new() -> Self {
        Self { worker: None, phase: Arc::new(AtomicU8::new(PHASE_OFF)), stats: Arc::new(Stats::default()) }
    }

    /// True once the panel is initialised and receiving pictures. False while starting, after a failure and after stop.
    pub fn is_active(&self) -> bool {
        self.worker.is_some() && self.phase.load(Ordering::SeqCst) == PHASE_ON
    }

    /// Where the output is: off, starting, on or failed.
    pub fn phase(&self) -> Phase {
        if self.worker.is_none() {
            return Phase::Off;
        }
        match self.phase.load(Ordering::SeqCst) {
            PHASE_STARTING => Phase::Starting,
            PHASE_ON => Phase::On,
            PHASE_FAILED => Phase::Failed,
            _ => Phase::Off,
        }
    }

    fn busy(&self) -> bool {
        let phase = self.phase.load(Ordering::SeqCst);
        self.worker.is_some() && (phase == PHASE_STARTING || phase == PHASE_ON)
    }

    /// Prepares a new worker. Returns false when one is already starting or active.
    fn begin(&mut self) -> bool {
        if self.busy() {
            return false;
        }
        if self.worker.is_some() {
            // The previous worker failed or is closing: reap it before starting another.
            self.stop();
        }
        self.phase.store(PHASE_STARTING, Ordering::SeqCst);
        hardware::clear_interrupt();
        true
    }

    /// Powers the panel through `zerolab-ext` (the 5 V rail cool-down included) on the worker thread. Does not block.
    pub fn start(&mut self) {
        if !self.begin() {
            return;
        }
        self.launch(connect_from_env());
    }

    #[cfg(test)]
    fn start_with(&mut self, connect: Box<dyn Connect>) {
        if self.begin() {
            self.launch(connect);
        }
    }

    fn launch(&mut self, mut connect: Box<dyn Connect>) {
        let shared = Arc::new(Shared::default());
        let worker_shared = Arc::clone(&shared);
        let phase = Arc::clone(&self.phase);
        let stats = Arc::clone(&self.stats);
        let spawned = thread::Builder::new().name("zerolab-ext-panel".into()).spawn(move || {
            worker_loop(connect.as_mut(), &worker_shared, &phase, &stats);
        });
        match spawned {
            Ok(join) => self.worker = Some(Worker { shared, join: Some(join) }),
            Err(e) => {
                eprintln!("zerolab: cannot spawn the external screen worker: {e}");
                self.phase.store(PHASE_OFF, Ordering::SeqCst);
            }
        }
    }

    /// Sends a 320x240 picture when the panel is active. With one picture in flight, the picture waits in a single slot and
    /// replaces an older waiting one (counted as dropped).
    pub fn push(&mut self, canvas: &Canvas) {
        if !self.is_active() {
            return;
        }
        let Some(picture) = picture_from_canvas(canvas) else {
            return;
        };
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let mut st = worker.shared.lock();
        if st.shutdown || self.phase.load(Ordering::SeqCst) != PHASE_ON {
            return;
        }
        if st.in_flight {
            if st.pending.replace(picture).is_some() {
                self.stats.dropped.fetch_add(1, Ordering::SeqCst);
            }
        } else {
            st.in_flight = true;
            st.current = Some(picture);
            worker.shared.cv.notify_one();
        }
    }

    /// Stops the worker, closes the panel and cuts the 5 V. Bounded: a worker stuck closing is left behind and the 5 V is
    /// cut here instead.
    pub fn stop(&mut self) {
        self.phase.store(PHASE_OFF, Ordering::SeqCst);
        let Some(mut worker) = self.worker.take() else {
            return;
        };
        {
            let mut st = worker.shared.lock();
            st.shutdown = true;
            st.pending = None;
            st.current = None;
            st.in_flight = false;
            worker.shared.cv.notify_all();
        }
        hardware::interrupt_acquire();
        if let Some(handle) = worker.join.take() {
            if !join_bounded(handle, SHUTDOWN_WAIT) {
                eprintln!("zerolab: the external screen did not close in time, cutting the 5 V");
                hardware::power_off();
            }
        }
        self.phase.store(PHASE_OFF, Ordering::SeqCst);
    }

    /// Pictures sent successfully since this object was created.
    #[cfg(test)]
    pub fn sent(&self) -> u64 {
        self.stats.sent.load(Ordering::SeqCst)
    }

    /// Waiting pictures replaced by a newer one before being sent.
    pub fn dropped(&self) -> u64 {
        self.stats.dropped.load(Ordering::SeqCst)
    }

    /// Pictures, rows and send durations since the previous call, then resets those counters for the next 5 s window.
    pub fn take_interval(&self) -> IntervalStats {
        IntervalStats {
            frames: self.stats.frames.swap(0, Ordering::SeqCst),
            rows: self.stats.rows.swap(0, Ordering::SeqCst),
            send_us: self.stats.send_us.swap(0, Ordering::SeqCst),
            worst_us: self.stats.worst_us.swap(0, Ordering::SeqCst),
        }
    }
}

impl Drop for ExtOutput {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker_loop(connect: &mut dyn Connect, shared: &Shared, phase: &AtomicU8, stats: &Stats) {
    let mut link = match connect.connect() {
        Ok(link) => link,
        Err(e) => {
            let stopping = shared.lock().shutdown;
            if stopping {
                phase.store(PHASE_OFF, Ordering::SeqCst);
            } else {
                eprintln!("zerolab: external screen: {e:?}");
                phase.store(PHASE_FAILED, Ordering::SeqCst);
            }
            return;
        }
    };
    {
        let st = shared.lock();
        if st.shutdown {
            drop(st);
            link.close();
            phase.store(PHASE_OFF, Ordering::SeqCst);
            return;
        }
        phase.store(PHASE_ON, Ordering::SeqCst);
    }
    loop {
        let picture = {
            let mut st = shared.lock();
            loop {
                if st.shutdown {
                    break None;
                }
                if let Some(picture) = st.current.take() {
                    break Some(picture);
                }
                st = shared.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(picture) = picture else {
            break;
        };
        let started = Instant::now();
        let result = link.frame(&picture);
        let elapsed = started.elapsed();
        let mut st = shared.lock();
        match result {
            Ok(rows) => {
                stats.sent.fetch_add(1, Ordering::SeqCst);
                stats.frames.fetch_add(1, Ordering::SeqCst);
                stats.rows.fetch_add(rows as u64, Ordering::SeqCst);
                let us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
                stats.send_us.fetch_add(us, Ordering::SeqCst);
                stats.worst_us.fetch_max(us, Ordering::SeqCst);
                if st.shutdown {
                    st.in_flight = false;
                    break;
                }
                if let Some(next) = st.pending.take() {
                    st.current = Some(next);
                } else {
                    st.in_flight = false;
                }
            }
            Err(e) => {
                st.in_flight = false;
                st.pending = None;
                st.current = None;
                let stopping = st.shutdown;
                if stopping {
                    phase.store(PHASE_OFF, Ordering::SeqCst);
                } else {
                    phase.store(PHASE_FAILED, Ordering::SeqCst);
                }
                drop(st);
                if !stopping {
                    eprintln!("zerolab: external screen lost: {e:?}");
                }
                link.close();
                return;
            }
        }
    }
    phase.store(PHASE_OFF, Ordering::SeqCst);
    link.close();
}

/// Waits for the worker to finish for at most `limit`. False when it did not: it is left behind, still closing the panel.
fn join_bounded(handle: JoinHandle<()>, limit: Duration) -> bool {
    let started = Instant::now();
    while !handle.is_finished() {
        if started.elapsed() >= limit {
            return false;
        }
        sleep(Duration::from_millis(2));
    }
    let _ = handle.join();
    true
}

/// Which screen the dashboard is shown on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Output {
    /// The built-in 320x170 screen.
    #[default]
    Internal,
    /// The external 320x240 screen of the display kit.
    External,
}

impl Output {
    pub fn as_str(self) -> &'static str {
        match self {
            Output::Internal => "internal",
            Output::External => "external",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "internal" => Some(Output::Internal),
            "external" => Some(Output::External),
            _ => None,
        }
    }
}

/// `~/.config/zerolab/settings.json`: `output`, `ext_confirmed`, and the language and theme the user chose with F2 and T.
/// Nothing secret, but still written as mode 0600.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub output: Output,
    /// The user has seen the dashboard on the external screen (the panel has no MISO line, so it cannot be detected).
    pub ext_confirmed: bool,
    /// Chosen with F2; `None` means the settings do not override the config or the default.
    pub language: Option<Lang>,
    /// Chosen with T; `None` means the settings do not override the config or the default.
    pub theme: Option<ThemeKind>,
}

/// Language code from settings: `fr`, `en`, `ja`, `zh` (also accepts a locale such as `ja_JP`), unknown ignored.
fn language_from_setting(text: &str) -> Option<Lang> {
    let trimmed = text.trim().to_ascii_lowercase();
    match trimmed.split(['_', '-', '.']).next().unwrap_or("") {
        "fr" => Some(Lang::Fr),
        "en" => Some(Lang::En),
        "ja" => Some(Lang::Ja),
        "zh" => Some(Lang::Zh),
        _ => None,
    }
}

/// Theme name from settings: `dark` or `light`, case-insensitive; anything else is ignored.
fn theme_from_setting(text: &str) -> Option<ThemeKind> {
    match text.trim().to_ascii_lowercase().as_str() {
        "dark" => Some(ThemeKind::Dark),
        "light" => Some(ThemeKind::Light),
        _ => None,
    }
}

/// `$HOME/.config/zerolab/settings.json`.
pub fn settings_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(Path::new(&home).join(".config/zerolab/settings.json"))
}

impl Settings {
    /// Reads the settings tolerantly: a missing file, bad syntax or a bad value keeps the default for what could not be read.
    pub fn load() -> Self {
        settings_path().map_or_else(Self::default, |path| Self::load_from(&path))
    }

    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    eprintln!("zerolab: settings {}: {e}", path.display());
                }
                Self::default()
            }
        }
    }

    /// Writes the settings atomically (temporary file in the same folder, then rename), mode 0600.
    pub fn save(&self) -> io::Result<()> {
        let path = settings_path().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no HOME for settings.json"))?;
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("settings.json");
        let tmp = path.with_file_name(format!(".{name}.{}.{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let written = (|| -> io::Result<()> {
            let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
            file.write_all(self.to_json().as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, path)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    }

    pub fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        let mut p = JsonParser::new(text);
        p.skip_ws();
        if p.bump() != Some(b'{') {
            return settings;
        }
        loop {
            p.skip_ws();
            if !matches!(p.peek(), Some(b'"')) {
                break;
            }
            let Some(key) = p.parse_string() else {
                break;
            };
            p.skip_ws();
            if p.bump() != Some(b':') {
                break;
            }
            p.skip_ws();
            match key.as_str() {
                "output" => {
                    let before = p.pos;
                    if let Some(value) = p.parse_string() {
                        if let Some(output) = Output::parse(&value) {
                            settings.output = output;
                        }
                    } else {
                        p.pos = before;
                        if !p.skip_value(16) {
                            break;
                        }
                    }
                }
                "ext_confirmed" => {
                    let before = p.pos;
                    if let Some(value) = p.parse_bool() {
                        settings.ext_confirmed = value;
                    } else if let Some(value) = p.parse_string() {
                        match value.trim().to_ascii_lowercase().as_str() {
                            "true" | "1" | "yes" | "on" => settings.ext_confirmed = true,
                            "false" | "0" | "no" | "off" => settings.ext_confirmed = false,
                            _ => {}
                        }
                    } else {
                        p.pos = before;
                        if !p.skip_value(16) {
                            break;
                        }
                    }
                }
                "theme" => {
                    let before = p.pos;
                    if let Some(value) = p.parse_string() {
                        if let Some(theme) = theme_from_setting(&value) {
                            settings.theme = Some(theme);
                        }
                    } else {
                        p.pos = before;
                        if !p.skip_value(16) {
                            break;
                        }
                    }
                }
                "language" => {
                    let before = p.pos;
                    if let Some(value) = p.parse_string() {
                        if let Some(lang) = language_from_setting(&value) {
                            settings.language = Some(lang);
                        }
                    } else {
                        p.pos = before;
                        if !p.skip_value(16) {
                            break;
                        }
                    }
                }
                _ => {
                    if !p.skip_value(16) {
                        break;
                    }
                }
            }
            p.skip_ws();
            match p.peek() {
                Some(b',') => p.pos += 1,
                Some(b'}') | None => {}
                _ => break,
            }
        }
        settings
    }

    pub fn to_json(&self) -> String {
        let mut out = format!("{{\n  \"output\": \"{}\",\n  \"ext_confirmed\": {}", self.output.as_str(), self.ext_confirmed);
        if let Some(language) = self.language {
            out.push_str(&format!(",\n  \"language\": \"{}\"", language.code()));
        }
        if let Some(theme) = self.theme {
            out.push_str(&format!(",\n  \"theme\": \"{}\"", theme.code()));
        }
        out.push_str("\n}\n");
        out
    }
}

/// A tiny tolerant JSON reader, enough for the flat settings object and it skips unknown values (objects, arrays, ...).
struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(text: &'a str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        Self { bytes: text.as_bytes(), pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.peek()? != b'"' {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            let b = self.bump()?;
            match b {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let escape = self.bump()?;
                    match escape {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            let c = char::from_u32(code).unwrap_or('\u{FFFD}');
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return None,
                    }
                }
                b if b < 0x20 => return None,
                other => out.push(other),
            }
        }
    }

    fn parse_hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let b = self.bump()?;
            let digit = (b as char).to_digit(16)?;
            value = value * 16 + digit;
        }
        Some(value)
    }

    fn parse_literal(&mut self, word: &[u8]) -> bool {
        if self.bytes[self.pos..].starts_with(word) {
            self.pos += word.len();
            true
        } else {
            false
        }
    }

    fn parse_bool(&mut self) -> Option<bool> {
        if self.parse_literal(b"true") {
            Some(true)
        } else if self.parse_literal(b"false") {
            Some(false)
        } else {
            None
        }
    }

    fn skip_value(&mut self, depth: u8) -> bool {
        if depth == 0 {
            return false;
        }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => self.parse_string().is_some(),
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return true;
                }
                loop {
                    self.skip_ws();
                    if self.parse_string().is_none() {
                        return false;
                    }
                    self.skip_ws();
                    if self.bump() != Some(b':') || !self.skip_value(depth - 1) {
                        return false;
                    }
                    self.skip_ws();
                    match self.bump() {
                        Some(b',') => continue,
                        Some(b'}') => return true,
                        _ => return false,
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return true;
                }
                loop {
                    if !self.skip_value(depth - 1) {
                        return false;
                    }
                    self.skip_ws();
                    match self.bump() {
                        Some(b',') => continue,
                        Some(b']') => return true,
                        _ => return false,
                    }
                }
            }
            Some(b't') => self.parse_literal(b"true"),
            Some(b'f') => self.parse_literal(b"false"),
            Some(b'n') => self.parse_literal(b"null"),
            Some(b) if b == b'-' || b.is_ascii_digit() => {
                while matches!(self.peek(), Some(c) if c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.' | b'e' | b'E')) {
                    self.pos += 1;
                }
                true
            }
            _ => false,
        }
    }
}

/// Serialises the tests that touch the process environment (HOME, ZEROLAB_EXT_FILE, ...), here and in main.rs.
#[cfg(test)]
pub(crate) static ENV_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn unique_dir(tag: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zerolab-app-ext-{}-{id}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct EnvGuard {
        key: &'static str,
        old: Option<OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let old = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.old {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let started = Instant::now();
        while started.elapsed() < limit {
            if done() {
                return true;
            }
            sleep(Duration::from_millis(2));
        }
        done()
    }

    fn canvas_solid(color: u32) -> Canvas {
        let mut canvas = Canvas::new(W as i32, H as i32, 0);
        canvas.fill_rect(0, 0, W as i32, H as i32, color);
        canvas
    }

    fn expected_solid_bytes(color: u32) -> Vec<u8> {
        let (r, g, b) = ((color >> 16) & 0xFF, (color >> 8) & 0xFF, color & 0xFF);
        let pixel = (((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3)) as u16;
        let mut out = Vec::with_capacity(PICTURE_BYTES);
        for _ in 0..(W * H) {
            out.extend_from_slice(&pixel.to_be_bytes());
        }
        out
    }

    struct FakeDisplay {
        writes: Vec<(usize, Vec<u8>)>,
        fail: bool,
    }

    impl Display for FakeDisplay {
        fn write_rows(&mut self, y0: usize, be: &[u8]) -> io::Result<()> {
            if self.fail {
                return Err(io::Error::other("write"));
            }
            self.writes.push((y0, be.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn pictures_are_converted_to_rgb565_big_endian_and_wrong_sizes_are_refused() {
        let red = picture_from_canvas(&canvas_solid(0xFF0000)).unwrap();
        assert_eq!(red.len(), PICTURE_BYTES);
        assert!(red.as_chunks::<2>().0.iter().all(|p| *p == [0xF8, 0x00]));
        let green = picture_from_canvas(&canvas_solid(0x00FF00)).unwrap();
        assert!(green.as_chunks::<2>().0.iter().all(|p| *p == [0x07, 0xE0]));
        let blue = picture_from_canvas(&canvas_solid(0x0000FF)).unwrap();
        assert!(blue.as_chunks::<2>().0.iter().all(|p| *p == [0x00, 0x1F]));
        assert!(picture_from_canvas(&Canvas::new(320, 170, 0)).is_none());
        assert!(picture_from_canvas(&Canvas::new(240, 320, 0)).is_none());
    }

    #[test]
    fn only_changed_rows_are_found() {
        let a = vec![0u8; PICTURE_BYTES];
        let mut b = a.clone();
        b[W * 2 * 10] = 1;
        b[W * 2 * 11 + 5] = 1;
        b[W * 2 * 200] = 1;
        assert_eq!(changed_runs(&a, &b), [(10, 11), (200, 200)]);
        assert!(changed_runs(&a, &a).is_empty());
    }

    #[test]
    fn the_row_writer_sends_whole_then_only_the_changed_bands() {
        let mut display = FakeDisplay { writes: Vec::new(), fail: false };
        let mut writer = RowWriter::default();
        let first = vec![0u8; PICTURE_BYTES];
        writer.send(&mut display, &first, false).unwrap();
        assert_eq!(display.writes.len(), 1);
        assert_eq!(display.writes[0].0, 0);
        assert_eq!(display.writes[0].1.len(), PICTURE_BYTES);

        let mut second = first.clone();
        second[W * 2 * 10] = 1;
        second[W * 2 * 10 + 7] = 2;
        second[W * 2 * 200] = 3;
        display.writes.clear();
        writer.send(&mut display, &second, false).unwrap();
        assert_eq!(display.writes.len(), 2);
        assert_eq!(display.writes[0], (10, second[W * 2 * 10..W * 2 * 11].to_vec()));
        assert_eq!(display.writes[1], (200, second[W * 2 * 200..W * 2 * 201].to_vec()));

        display.writes.clear();
        writer.send(&mut display, &second, false).unwrap();
        assert!(display.writes.is_empty(), "an identical picture sends nothing");

        let mut third = second.clone();
        for row in 2..=4 {
            third[W * 2 * row + 3] = 9;
        }
        writer.send(&mut display, &third, false).unwrap();
        assert_eq!(display.writes.len(), 1, "adjacent modified rows go in one write");
        assert_eq!(display.writes[0].0, 2);
        assert_eq!(display.writes[0].1.len(), 3 * W * 2);

        display.writes.clear();
        let mut fourth = third.clone();
        fourth[W * 2 * 6] = 4;
        display.fail = true;
        assert!(writer.send(&mut display, &fourth, false).is_err());
        display.fail = false;
        writer.send(&mut display, &fourth, false).unwrap();
        assert_eq!(display.writes.len(), 1);
        assert_eq!(display.writes[0].0, 6, "a failed write keeps the old picture as reference");
    }

    #[test]
    fn settings_round_trip_through_an_atomic_0600_file() {
        let dir = unique_dir("settings");
        let path = dir.join("nested/settings.json");
        let ext = Settings { output: Output::External, ext_confirmed: true, ..Settings::default() };
        ext.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), ext);
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"output\": \"external\""));
        assert!(text.contains("\"ext_confirmed\": true"));

        let int = Settings { output: Output::Internal, ext_confirmed: false, ..Settings::default() };
        int.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), int);
        assert_eq!(fs::read_to_string(&path).unwrap(), int.to_json());
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(leftovers.len(), 1, "no temporary file is left behind: {leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_default_path_follows_home_and_load_save_use_it() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = unique_dir("home");
        let _home = EnvGuard::set("HOME", &dir);
        let path = dir.join(".config/zerolab/settings.json");
        assert_eq!(settings_path(), Some(path.clone()));
        assert_eq!(Settings::load(), Settings::default());
        let ext = Settings { output: Output::External, ext_confirmed: true, language: Some(Lang::Zh), theme: Some(ThemeKind::Light) };
        ext.save().unwrap();
        assert!(path.is_file());
        assert_eq!(Settings::load(), ext);
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_round_trip_language_and_theme_and_ignore_unknown_values() {
        let dir = unique_dir("lang-theme");
        let path = dir.join("settings.json");
        let chosen = Settings { output: Output::External, ext_confirmed: true, language: Some(Lang::Ja), theme: Some(ThemeKind::Light) };
        chosen.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), chosen);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"language\": \"ja\""), "{text}");
        assert!(text.contains("\"theme\": \"light\""), "{text}");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let leftovers: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(leftovers, [std::ffi::OsString::from("settings.json")], "atomic write leaves no temporary file");

        let parsed = Settings::parse("{\"language\":\" ZH_cn \",\"theme\":\"LIGHT\",\"output\":\"external\"}");
        assert_eq!((parsed.language, parsed.theme, parsed.output), (Some(Lang::Zh), Some(ThemeKind::Light), Output::External));
        for (text, want_lang, want_theme) in [
            ("{\"language\":\"de\",\"theme\":\"blue\"}", None, None),
            ("{\"language\":123,\"theme\":1}", None, None),
            ("{\"language\":\"fr\",\"theme\":\"dark\"}", Some(Lang::Fr), Some(ThemeKind::Dark)),
            ("{\"language\":\"ja_JP.UTF-8\"}", Some(Lang::Ja), None),
            ("{\"theme\":\"\",\"language\":\"\"}", None, None),
        ] {
            let got = Settings::parse(text);
            assert_eq!((got.language, got.theme), (want_lang, want_theme), "{text:?}");
        }
        // a file written before the language and theme existed keeps them unset, so config.json still applies
        let old = Settings::parse("{\"output\": \"external\", \"ext_confirmed\": true}");
        assert_eq!((old.language, old.theme), (None, None));
        assert!(!old.to_json().contains("language"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_load_tolerates_missing_files_bad_syntax_and_bad_values() {
        let dir = unique_dir("lenient");
        assert_eq!(Settings::load_from(&dir.join("missing.json")), Settings::default());
        let cases: [(&str, Output, bool); 10] = [
            ("", Output::Internal, false),
            ("not json", Output::Internal, false),
            ("[]", Output::Internal, false),
            ("{}", Output::Internal, false),
            ("{\"output\":\"external\"}", Output::External, false),
            ("{\"ext_confirmed\":true}", Output::Internal, true),
            ("{\"output\":\"hdmi\",\"ext_confirmed\":true}", Output::Internal, true),
            ("{\"output\":\" EXTERNAL \",\"ext_confirmed\":\"yes\"}", Output::External, true),
            ("{\"output\":\"external\",\"ext_confirmed\":true,", Output::External, true),
            ("{\"output\":\"external\",\"extra\":{\"a\":[1,2,{\"b\":null}],\"c\":\"d\"},\"ext_confirmed\":true}", Output::External, true),
        ];
        for (text, output, confirmed) in cases {
            let got = Settings::parse(text);
            assert_eq!((got.output, got.ext_confirmed), (output, confirmed), "for {text:?}");
        }
        let escaped = Settings::parse("{\"output\":\"extern\\u0061l\",\"ext_confirmed\":false}");
        assert_eq!(escaped.output, Output::External);
        assert_eq!(Output::Internal.as_str(), "internal");
        assert_eq!(Output::External.as_str(), "external");

        let path = dir.join("garbage.json");
        fs::write(&path, b"\xFF\xFE not utf8").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_mode_sends_pictures_at_the_dashboard_cadence() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = unique_dir("cadence");
        let file = dir.join("ext.bin");
        let _file_env = EnvGuard::set("ZEROLAB_EXT_FILE", &file);
        let _min_off_env = EnvGuard::set("ZEROLAB_MIN_OFF_MS", "0");
        let mut out = ExtOutput::new();
        assert!(!out.is_active());
        out.push(&canvas_solid(0xFF0000));
        out.start();
        assert!(wait_until(Duration::from_secs(2), || out.is_active()), "the file panel never became active");

        let colors = [0xFF0000u32, 0x00FF00, 0x0000FF, 0xFFFFFF, 0x123456, 0xABCDEF, 0x808080, 0x400000];
        let started = Instant::now();
        for (index, color) in colors.iter().enumerate() {
            out.push(&canvas_solid(*color));
            let expected_sent = index as u64 + 1;
            assert!(wait_until(Duration::from_millis(500), || out.sent() >= expected_sent), "picture {index} was not sent");
            let bytes = fs::read(&file).unwrap();
            assert_eq!(bytes.len(), PICTURE_BYTES);
            assert_eq!(bytes, expected_solid_bytes(*color));
            sleep(Duration::from_millis(5));
        }
        assert!(started.elapsed() < Duration::from_secs(2), "eight pictures went through quickly: {:?}", started.elapsed());
        assert_eq!(out.dropped(), 0, "paced pushes are not dropped");
        let interval = out.take_interval();
        assert_eq!(interval.frames, colors.len() as u64);
        assert!(interval.rows >= (H as u64) * colors.len() as u64, "each picture wrote at least its changed rows: {interval:?}");
        assert!(interval.send_us > 0 || interval.worst_us == 0);
        assert_eq!(out.take_interval(), IntervalStats::default(), "the counters reset after a read");
        out.stop();
        assert!(!out.is_active());
        assert_eq!(out.phase(), Phase::Off);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_mode_burst_accounts_for_every_picture_and_the_latest_wins() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = unique_dir("burst");
        let file = dir.join("ext.bin");
        let _file_env = EnvGuard::set("ZEROLAB_EXT_FILE", &file);
        let mut out = ExtOutput::new();
        out.start();
        assert!(wait_until(Duration::from_secs(2), || out.is_active()));
        let total = 40u32;
        let colors: Vec<u32> = (0..total).map(|i| (((i * 37 + 1) & 0xFF) << 16) | (((i * 91) & 0xFF) << 8) | ((i * 13) & 0xFF)).collect();
        for color in &colors {
            out.push(&canvas_solid(*color));
        }
        let last = *colors.last().unwrap();
        let total = u64::from(total);
        assert!(
            wait_until(Duration::from_secs(5), || out.sent() + out.dropped() == total
                && fs::read(&file).is_ok_and(|b| b == expected_solid_bytes(last))),
            "sent {} dropped {} and latest picture not reached",
            out.sent(),
            out.dropped()
        );
        assert_eq!(out.sent() + out.dropped(), total);
        assert!(out.sent() >= 1);
        out.stop();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_mode_stop_is_clean_and_under_100_ms() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = unique_dir("stop");
        let file = dir.join("ext.bin");
        let _file_env = EnvGuard::set("ZEROLAB_EXT_FILE", &file);
        let _min_off_env = EnvGuard::set("ZEROLAB_MIN_OFF_MS", "0");
        let mut out = ExtOutput::new();
        out.start();
        assert!(wait_until(Duration::from_secs(2), || out.is_active()));
        out.push(&canvas_solid(0xFF0000));
        assert!(wait_until(Duration::from_millis(500), || out.sent() == 1));
        sleep(Duration::from_millis(5));
        let started = Instant::now();
        out.stop();
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_millis(100), "stop took {elapsed:?}");
        assert!(!out.is_active());
        assert_eq!(out.sent(), 1);
        out.push(&canvas_solid(0x00FF00));
        sleep(Duration::from_millis(20));
        assert_eq!(out.sent(), 1, "a stopped output ignores pictures");
        assert_eq!(fs::read(&file).unwrap(), expected_solid_bytes(0xFF0000));

        let started = Instant::now();
        out.stop();
        assert!(started.elapsed() < Duration::from_millis(100), "stopping twice is harmless and quick");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stopping_right_after_start_is_also_under_100_ms() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = unique_dir("early-stop");
        let file = dir.join("ext.bin");
        let _file_env = EnvGuard::set("ZEROLAB_EXT_FILE", &file);
        let _min_off_env = EnvGuard::set("ZEROLAB_MIN_OFF_MS", "0");
        for _ in 0..5 {
            let mut out = ExtOutput::new();
            out.start();
            let started = Instant::now();
            out.stop();
            assert!(started.elapsed() < Duration::from_millis(100), "early stop took {:?}", started.elapsed());
            assert!(!out.is_active());
            assert_eq!(out.sent(), 0);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    struct SlowLog {
        frames: Mutex<Vec<Vec<u8>>>,
        gate: (Mutex<bool>, Condvar),
    }

    impl SlowLog {
        fn new() -> Self {
            Self { frames: Mutex::new(Vec::new()), gate: (Mutex::new(false), Condvar::new()) }
        }

        fn wait_for_first_frame(&self) -> bool {
            wait_until(Duration::from_secs(1), || !self.frames.lock().unwrap_or_else(|e| e.into_inner()).is_empty())
        }

        fn release(&self) {
            let (lock, cv) = &self.gate;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        }
    }

    struct SlowLink {
        log: Arc<SlowLog>,
    }

    impl Link for SlowLink {
        fn frame(&mut self, picture: &[u8]) -> Result<usize, ExtError> {
            assert_eq!(picture.len(), PICTURE_BYTES);
            self.log.frames.lock().unwrap_or_else(|e| e.into_inner()).push(picture[..2].to_vec());
            let (lock, cv) = &self.log.gate;
            let mut released = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*released {
                released = cv.wait(released).unwrap_or_else(|e| e.into_inner());
            }
            Ok(H)
        }

        fn close(self: Box<Self>) {}
    }

    struct SlowConnect {
        log: Arc<SlowLog>,
    }

    impl Connect for SlowConnect {
        fn connect(&mut self) -> Result<Box<dyn Link>, ExtError> {
            Ok(Box::new(SlowLink { log: Arc::clone(&self.log) }))
        }
    }

    #[test]
    fn a_picture_in_flight_keeps_only_the_latest_waiting_and_counts_the_dropped_one() {
        let log = Arc::new(SlowLog::new());
        let mut out = ExtOutput::new();
        out.start_with(Box::new(SlowConnect { log: Arc::clone(&log) }));
        assert!(wait_until(Duration::from_secs(2), || out.is_active()));
        out.push(&canvas_solid(0xFF0000)); // red: F8 00
        assert!(log.wait_for_first_frame(), "the first frame never started");
        out.push(&canvas_solid(0x00FF00)); // green: replaced while waiting
        out.push(&canvas_solid(0x0000FF)); // blue: the latest waiting picture
        log.release();
        assert!(wait_until(Duration::from_secs(2), || out.sent() + out.dropped() == 3), "sent {} dropped {}", out.sent(), out.dropped());
        assert!(wait_until(Duration::from_secs(2), || out.sent() >= 2), "sent {} dropped {}", out.sent(), out.dropped());
        let frames = log.frames.lock().unwrap().clone();
        assert_eq!(frames, [vec![0xF8, 0x00], vec![0x00, 0x1F]]);
        assert_eq!(out.sent(), 2);
        assert_eq!(out.dropped(), 1);
        let started = Instant::now();
        out.stop();
        assert!(started.elapsed() < Duration::from_millis(100), "stop took {:?}", started.elapsed());
    }

    struct FailingLink;

    impl Link for FailingLink {
        fn frame(&mut self, _picture: &[u8]) -> Result<usize, ExtError> {
            Err(ExtError::Other("write".into()))
        }

        fn close(self: Box<Self>) {}
    }

    struct FailingConnect;

    impl Connect for FailingConnect {
        fn connect(&mut self) -> Result<Box<dyn Link>, ExtError> {
            Ok(Box::new(FailingLink))
        }
    }

    struct RefusingConnect;

    impl Connect for RefusingConnect {
        fn connect(&mut self) -> Result<Box<dyn Link>, ExtError> {
            Err(ExtError::Other("no spi".into()))
        }
    }

    #[test]
    fn a_failing_link_or_refused_panel_leaves_the_output_inactive() {
        let mut refused = ExtOutput::new();
        refused.start_with(Box::new(RefusingConnect));
        assert!(wait_until(Duration::from_secs(1), || refused.phase.load(Ordering::SeqCst) == PHASE_FAILED));
        assert!(!refused.is_active());
        refused.push(&canvas_solid(0xFF0000));
        assert_eq!(refused.sent(), 0);
        refused.stop();

        let mut failing = ExtOutput::new();
        failing.start_with(Box::new(FailingConnect));
        assert!(wait_until(Duration::from_secs(1), || failing.is_active()));
        failing.push(&canvas_solid(0xFF0000));
        assert!(wait_until(Duration::from_secs(1), || !failing.is_active()), "a failed write gives up the panel");
        assert_eq!(failing.sent(), 0);
        failing.stop();
    }

    #[test]
    fn pictures_are_ignored_before_start_and_between_starts() {
        let log = Arc::new(SlowLog::new());
        let mut out = ExtOutput::new();
        out.push(&canvas_solid(0xFF0000));
        assert_eq!(out.sent(), 0);
        out.start_with(Box::new(SlowConnect { log: Arc::clone(&log) }));
        assert!(wait_until(Duration::from_secs(2), || out.is_active()));
        log.release();
        out.stop();
        out.push(&canvas_solid(0x00FF00));
        sleep(Duration::from_millis(30));
        assert_eq!(out.sent(), 0);
        assert!(log.frames.lock().unwrap().is_empty());
        assert_eq!(out.dropped(), 0);
    }

    #[test]
    fn a_worker_that_does_not_finish_is_given_up_on_and_one_that_does_is_joined() {
        let done = thread::spawn(|| {});
        assert!(join_bounded(done, Duration::from_secs(1)));
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let stuck = thread::spawn(move || {
            let _ = stop_rx.recv();
        });
        let started = Instant::now();
        assert!(!join_bounded(stuck, Duration::from_millis(60)), "a stuck worker is reported, not waited for");
        assert!(started.elapsed() < Duration::from_millis(500));
        drop(stop_tx);
    }
}
