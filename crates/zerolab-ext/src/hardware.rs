//! The real hardware behind the [`Hardware`] trait: 5 V rail, SPI panel, GPIO.

use std::{
    io,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::{panel::Panel, power, Display, Hardware, HwError};

/// How long the 5 V rail stays off before it is switched on again. Switching it back on after a few seconds left the
/// panel white (not initialised) on a CardputerZero, 10 s was fine; the real threshold is not known, so this is generous.
/// `ZEROLAB_MIN_OFF_MS` overrides it (0 for experiments).
pub const MIN_OFF: Duration = Duration::from_secs(5);

fn min_off() -> Duration {
    std::env::var("ZEROLAB_MIN_OFF_MS").ok().and_then(|v| v.parse().ok()).map_or(MIN_OFF, Duration::from_millis)
}

/// When the rail was last switched off, in milliseconds since the Unix epoch. Kept in a file as well, because the app can be
/// closed and opened again within the cool-down (the first white screen came from that).
static LAST_OFF: Mutex<Option<u128>> = Mutex::new(None);

/// Set when the app leaves, so a panel start waiting for the rail cool-down or the module start returns at once.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Makes the current panel start give up its waits and not switch the 5 V on (the app is quitting).
pub fn interrupt_acquire() {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Allows panel starts again (a new start, not a quit in progress).
pub fn clear_interrupt() {
    INTERRUPTED.store(false, Ordering::SeqCst);
}

fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Sleeps up to `d`, checking every 20 ms whether a quit asked to interrupt it. False when interrupted.
fn sleep_interruptible(d: Duration) -> bool {
    let started = Instant::now();
    loop {
        if interrupted() {
            return false;
        }
        let left = d.saturating_sub(started.elapsed());
        if left.is_zero() {
            return true;
        }
        sleep(left.min(Duration::from_millis(20)));
    }
}

fn interrupted_error() -> HwError {
    HwError::Failed("panel start interrupted".into())
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis())
}

fn stamp_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()).map(std::path::PathBuf::from);
    let base =
        base.or_else(|| std::env::var_os("HOME").filter(|d| !d.is_empty()).map(|h| std::path::Path::new(&h).join(".local/share")))?;
    Some(base.join("zerolab/ext_off_ms"))
}

/// How long to wait before the rail may be switched on again, given when it was cut and what time it is.
pub fn cool_down(last_off_ms: Option<u128>, now_ms: u128, min: Duration) -> Duration {
    // A stamp in the future (clock set back) counts as "just now", never as a longer wait than `min`.
    last_off_ms.map_or(Duration::ZERO, |t| {
        let elapsed = u64::try_from(now_ms.saturating_sub(t)).unwrap_or(u64::MAX);
        min.saturating_sub(Duration::from_millis(elapsed))
    })
}

fn last_off() -> Option<u128> {
    let mem = *LAST_OFF.lock().unwrap_or_else(|e| e.into_inner());
    let file = stamp_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| t.trim().parse().ok());
    mem.max(file)
}

/// Cuts the 5 V rail and notes the time, so that the next start waits out the cool-down. Safe to call twice: the app calls it itself
/// when the worker has not finished closing the panel in time.
pub fn power_off() {
    let _ = power::set_ext_5v(false);
    let now = now_ms();
    *LAST_OFF.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
    if let Some(p) = stamp_path() {
        let _ = p.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(p, now.to_string()));
    }
}

/// ScreenExpansionKit's mirror owns the same SPI device, GPIO lines and 5 V rail.
const SEK_UNIT: &str = "screenexpansion.service";

pub struct Real {
    pub speed_hz: u32,
}

/// True when ScreenExpansionKit's user service is running.
pub fn sek_is_active() -> bool {
    Command::new("systemctl")
        .args(["--user", "is-active", SEK_UNIT])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "active")
        .unwrap_or(false)
}

/// A GPIO line or the SPI device that is already taken means another program (ScreenExpansionKit's mirror) owns the port.
/// The error of the GPIO library keeps only its text, so this reads the text.
pub fn classify(e: &io::Error) -> HwError {
    let text = e.to_string();
    if e.raw_os_error() == Some(16) || text.to_ascii_lowercase().contains("busy") {
        HwError::Busy(format!("the EXT port is in use: {text}"))
    } else {
        HwError::Failed(format!("panel: {text}"))
    }
}

pub struct RealDisplay {
    panel: Panel,
}

impl Display for RealDisplay {
    fn write_rows(&mut self, y0: usize, be: &[u8]) -> io::Result<()> {
        self.panel.write_rows(y0, be)
    }
}

impl Hardware for Real {
    type D = RealDisplay;

    fn acquire(&mut self) -> Result<RealDisplay, HwError> {
        if sek_is_active() {
            return Err(HwError::Busy(
                "ScreenExpansionKit is running: stop it with `systemctl --user stop screenexpansion.service`".into(),
            ));
        }
        if interrupted() {
            return Err(interrupted_error());
        }
        let started = Instant::now();
        let wait = cool_down(last_off(), now_ms(), min_off());
        if !wait.is_zero() {
            eprintln!("zerolab-ext: the 5 V was cut a moment ago, waiting {} ms before switching it on", wait.as_millis());
            if !sleep_interruptible(wait) {
                eprintln!("zerolab-ext: panel start interrupted during the cool-down");
                return Err(interrupted_error());
            }
        }
        if interrupted() {
            return Err(interrupted_error());
        }
        power::set_ext_5v(true).map_err(|e| HwError::Failed(format!("5 V rail: {e}")))?;
        eprintln!("zerolab-ext: 5 V on");
        if !sleep_interruptible(Duration::from_millis(500)) {
            power_off();
            eprintln!("zerolab-ext: panel start interrupted after switching the 5 V on");
            return Err(interrupted_error());
        }
        // let the module start
        if interrupted() {
            power_off();
            return Err(interrupted_error());
        }
        let result = Panel::open(self.speed_hz).and_then(|mut p| p.init().map(|()| p));
        match result {
            Ok(panel) => {
                eprintln!("zerolab-ext: panel initialised ({} ms in all)", started.elapsed().as_millis());
                Ok(RealDisplay { panel })
            }
            Err(e) => {
                power_off();
                eprintln!("zerolab-ext: panel not initialised: {e}");
                Err(classify(&e))
            }
        }
    }

    fn release(&mut self, mut d: RealDisplay) {
        // Best effort, in this order: every step is tried even if one fails.
        let _ = d.panel.sleep_display();
        let _ = d.panel.release_lines();
        drop(d);
        power_off();
        eprintln!("zerolab-ext: panel asleep, 5 V off");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rail_waits_only_for_what_is_left_of_its_cool_down() {
        let min = Duration::from_secs(5);
        assert_eq!(cool_down(None, 10_000, min), Duration::ZERO, "never cut: no wait");
        assert_eq!(cool_down(Some(10_000), 10_000, min), min);
        assert_eq!(cool_down(Some(10_000), 12_000, min), Duration::from_secs(3));
        assert_eq!(cool_down(Some(10_000), 15_000, min), Duration::ZERO);
        assert_eq!(cool_down(Some(10_000), 70_000, min), Duration::ZERO);
        assert_eq!(cool_down(Some(20_000), 10_000, min), min, "a clock set back is not a reason to wait longer");
    }

    #[test]
    fn a_taken_port_is_told_apart_from_a_broken_one() {
        assert!(matches!(classify(&io::Error::from_raw_os_error(16)), HwError::Busy(_)));
        assert!(matches!(classify(&io::Error::other("Device or resource busy")), HwError::Busy(_)));
        assert!(matches!(classify(&io::Error::from_raw_os_error(13)), HwError::Failed(_)));
        assert!(matches!(classify(&io::Error::other("no such file")), HwError::Failed(_)));
    }

    #[test]
    fn an_interrupted_cool_down_wait_stops_promptly() {
        clear_interrupt();
        let flag = std::thread::spawn(|| {
            sleep(Duration::from_millis(30));
            interrupt_acquire();
        });
        let started = Instant::now();
        assert!(!sleep_interruptible(Duration::from_secs(5)));
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        flag.join().unwrap();
        assert!(interrupted(), "the wait was left interrupted");
        clear_interrupt();
    }
}
