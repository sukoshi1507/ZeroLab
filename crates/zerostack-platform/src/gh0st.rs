// SPDX-License-Identifier: MIT
//! What Gh0st OS expects from an app: leave on SIGTERM, sleep when idle, and on its shell link pause cleanly and keep
//! the screen on during long work. Every call does nothing on a system without the link.
//! The same file is used by the ZeroStack apps.

use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static QUIT: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    QUIT.store(true, Ordering::SeqCst);
}

/// Catches SIGTERM (Esc held, Close), SIGINT and SIGHUP: the main loop then leaves the normal way.
pub fn catch_signals() {
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only stores an atomic flag, which is safe in a signal handler.
        unsafe { libc::signal(sig, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
}

pub fn quit_requested() -> bool {
    QUIT.load(Ordering::SeqCst)
}

/// What changed on the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Another app is in front: stop drawing and close the keyboard, then call [`Link::paused`].
    Pause,
    /// In front again: reopen the keyboard and draw the whole screen.
    Resume,
}

/// The app's end of the shell link.
pub struct Link {
    fd: Option<RawFd>,
    awake: bool,
}

impl Link {
    /// The link of `GH0ST_SHELL_FD`, if there is one.
    pub fn from_env() -> Self {
        let fd = std::env::var("GH0ST_SHELL_FD").ok().and_then(|s| s.parse::<RawFd>().ok()).filter(|fd| *fd > 2);
        Self::on(fd)
    }

    pub fn on(fd: Option<RawFd>) -> Self {
        // SAFETY: fcntl on a number; it fails harmlessly if it is not an open descriptor.
        let fd = fd.filter(|fd| unsafe { libc::fcntl(*fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0);
        Self { fd, awake: false }
    }

    pub fn fd(&self) -> Option<RawFd> {
        self.fd
    }

    fn send(&self, message: &str) {
        let Some(fd) = self.fd else { return };
        // SAFETY: the buffer is valid for its length; a failed send is ignored, as the contract asks.
        unsafe { libc::send(fd, message.as_ptr().cast(), message.len(), libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT) };
    }

    /// The answer to a pause: from now on the app draws nothing and reads no keys.
    pub fn paused(&self) {
        self.send("paused");
    }

    /// Keeps the screen on while the app is in front (a transfer, a demo), or lets it go dark again.
    pub fn awake(&mut self, on: bool) {
        if on != self.awake {
            self.awake = on;
            self.send(if on { "awake\t1" } else { "awake\t0" });
        }
    }

    /// Reads what the shell has sent: answers `hello`, and returns the last pause or resume.
    pub fn poll(&mut self) -> Option<Change> {
        let fd = self.fd?;
        let mut change = None;
        let mut buf = [0u8; 8192];
        loop {
            // SAFETY: the buffer is valid for its length.
            let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT) };
            if n == 0 {
                self.fd = None; // the shell is gone: keep running
            }
            if n <= 0 {
                return change;
            }
            match buf[..n as usize].split(|b| *b == b'\t').next() {
                Some(b"hello") => self.send("hello\t5"),
                Some(b"pause") => change = Some(Change::Pause),
                Some(b"resume") => change = Some(Change::Resume),
                _ => {}
            }
        }
    }
}

/// How long the main loop may sleep: briefly while something happens, longer once the app is quiet.
pub struct Pace {
    last: Instant,
}

const BUSY_FOR: Duration = Duration::from_millis(500);
pub const BUSY_STEP: Duration = Duration::from_millis(20);
pub const IDLE_STEP: Duration = Duration::from_millis(250);
pub const BEHIND_STEP: Duration = Duration::from_millis(500);

impl Pace {
    pub fn new(now: Instant) -> Self {
        Self { last: now }
    }

    /// A key arrived or the screen changed.
    pub fn touch(&mut self, now: Instant) {
        self.last = now;
    }

    pub fn step(&self, now: Instant) -> Duration {
        if now.duration_since(self.last) < BUSY_FOR {
            BUSY_STEP
        } else {
            IDLE_STEP
        }
    }
}

/// Sleeps until one of `fds` has something to read, a signal arrives, or `timeout` passes.
pub fn wait(fds: &[RawFd], timeout: Duration) {
    if quit_requested() {
        return;
    }
    let mut set: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
    // SAFETY: the array is valid for its length.
    let n = unsafe {
        libc::poll(set.as_mut_ptr(), set.len() as libc::nfds_t, libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX))
    };
    // A device that went away is always "ready": do not spin on it.
    if n > 0 && set.iter().any(|p| p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0) {
        std::thread::sleep(BUSY_STEP);
    }
}

/// The main loop of an app as the shell sees it: in front or behind, and how long it may sleep.
pub struct Shell {
    pub link: Link,
    pace: Pace,
    pub behind: bool,
    redraw: bool,
    /// The app was started by Gh0st OS.
    pub linked: bool,
}

impl Shell {
    pub fn new(now: Instant) -> Self {
        let link = Link::from_env();
        let linked = link.fd().is_some();
        Self { link, pace: Pace::new(now), behind: false, redraw: false, linked }
    }

    /// Follows the shell: on a pause the keyboard is closed, on a resume it is opened again and the next frame is due.
    pub fn follow<K, R: Default>(
        &mut self,
        now: Instant,
        keypads: &mut Vec<K>,
        router: &mut R,
        discover: fn() -> Vec<K>,
    ) -> Option<Change> {
        let change = self.link.poll()?;
        match change {
            Change::Pause => {
                keypads.clear();
                *router = R::default();
                self.behind = true;
                self.link.paused();
            }
            Change::Resume => {
                *keypads = discover();
                self.behind = false;
                self.redraw = true;
                self.pace.touch(now);
            }
        }
        Some(change)
    }

    /// A key arrived.
    pub fn touch(&mut self, now: Instant) {
        self.pace.touch(now);
    }

    /// Whether to draw now, given that the app says its screen changed. Nothing is drawn while behind.
    pub fn frame(&mut self, dirty: bool, now: Instant) -> bool {
        if self.behind || !(dirty || self.redraw) {
            return false;
        }
        self.redraw = false;
        self.pace.touch(now);
        true
    }

    /// Sleeps until a key, a message of the shell, a signal, the next turn of the loop, or the moment something is `due`.
    pub fn sleep(&self, keyboards: impl Iterator<Item = RawFd>, now: Instant, due: Option<Duration>) {
        let fds: Vec<RawFd> = keyboards.chain(self.link.fd()).collect();
        // poll counts whole milliseconds: rounded up, or the loop would spin just before the moment
        let step = due.map_or(self.pace.step(now), |d| self.pace.step(now).min(d + Duration::from_millis(1)));
        wait(&fds, if self.behind { BEHIND_STEP } else { step });
    }
}

/// The screen the launcher names (`LV_LINUX_FBDEV_DEVICE`, else `/dev/fb_lcd`) if it is `w`x`h` at 16 bpp: its path and
/// line length.
pub fn screen(w: usize, h: usize) -> Option<(String, usize)> {
    let named = std::env::var("LV_LINUX_FBDEV_DEVICE").ok().filter(|p| !p.is_empty());
    named.into_iter().chain(["/dev/fb_lcd".to_owned()]).find_map(|path| {
        let (xres, yres, bpp, stride) = geometry(&path)?;
        (xres == w && yres == h && bpp == 16).then_some((path, stride))
    })
}

/// Width, height, bits per pixel and line length, asked of the framebuffer driver.
fn geometry(path: &str) -> Option<(usize, usize, usize, usize)> {
    use std::os::fd::AsRawFd;
    const FBIOGET_VSCREENINFO: u32 = 0x4600;
    const FBIOGET_FSCREENINFO: u32 = 0x4602;
    let file = std::fs::File::open(path).ok()?;
    let ask = |request: u32| {
        let mut info = [0u64; 32]; // larger than both structures, and aligned for them
                                   // SAFETY: the driver writes at most the size of the structure it was asked for (160 and 80 bytes).
        let ok = unsafe { libc::ioctl(file.as_raw_fd(), request as _, info.as_mut_ptr()) } == 0;
        ok.then(|| info.iter().flat_map(|v| v.to_ne_bytes()).collect::<Vec<u8>>())
    };
    let word = |b: &[u8], at: usize| u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize;
    let var = ask(FBIOGET_VSCREENINFO)?;
    let fix = ask(FBIOGET_FSCREENINFO)?;
    // `line_length` comes after id[16], an unsigned long, four u32 and three u16 (padded).
    let line = if cfg!(target_pointer_width = "64") { 48 } else { 44 };
    Some((word(&var, 0), word(&var, 4), word(&var, 24), word(&fix, line)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (RawFd, RawFd) {
        let mut fds = [0; 2];
        // SAFETY: socketpair fills the two-element array.
        assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, fds.as_mut_ptr()) }, 0);
        (fds[0], fds[1])
    }

    fn read(fd: RawFd) -> String {
        let mut b = [0u8; 64];
        // SAFETY: the buffer is valid for its length.
        let n = unsafe { libc::recv(fd, b.as_mut_ptr().cast(), b.len(), libc::MSG_DONTWAIT) };
        String::from_utf8_lossy(&b[..n.max(0) as usize]).into_owned()
    }

    fn shell(fd: RawFd, m: &str) {
        // SAFETY: the buffer is valid for its length.
        unsafe { libc::send(fd, m.as_ptr().cast(), m.len(), 0) };
    }

    #[test]
    fn hello_is_answered_and_pause_and_resume_are_reported() {
        let (app, sh) = pair();
        let mut link = Link::on(Some(app));
        shell(sh, "hello\t5\tbar");
        assert_eq!(link.poll(), None);
        assert_eq!(read(sh), "hello\t5");
        shell(sh, "pause");
        assert_eq!(link.poll(), Some(Change::Pause));
        link.paused();
        assert_eq!(read(sh), "paused");
        shell(sh, "resume");
        assert_eq!(link.poll(), Some(Change::Resume));
        link.awake(true);
        link.awake(true);
        assert_eq!(read(sh), "awake\t1");
        assert_eq!(read(sh), "", "said once");
        // The shell goes away. `shutdown` first: a child of a test running beside this one may still hold the descriptor.
        // SAFETY: shutting down and closing our own descriptors.
        unsafe {
            libc::shutdown(sh, libc::SHUT_RDWR);
            libc::close(sh);
        }
        assert_eq!(link.poll(), None);
        assert_eq!(link.fd(), None);
        // SAFETY: as above.
        unsafe { libc::close(app) };
    }

    #[test]
    fn behind_nothing_is_drawn_and_the_keyboard_is_closed_until_resume() {
        let (app, sh) = pair();
        let now = Instant::now();
        let mut shell_side = Shell { link: Link::on(Some(app)), pace: Pace::new(now), behind: false, redraw: false, linked: true };
        let (mut keys, mut router) = (vec![1, 2], 7u8);
        shell(sh, "pause");
        assert_eq!(shell_side.follow(now, &mut keys, &mut router, || vec![3]), Some(Change::Pause));
        assert!(keys.is_empty() && router == 0 && !shell_side.frame(true, now));
        assert_eq!(read(sh), "paused");
        shell(sh, "resume");
        shell_side.follow(now, &mut keys, &mut router, || vec![3]);
        assert_eq!(keys, [3]);
        assert!(shell_side.frame(false, now), "the whole screen is due");
        assert!(!shell_side.frame(false, now));
        // SAFETY: closing our own descriptors.
        unsafe {
            libc::close(sh);
            libc::close(app);
        }
    }

    #[test]
    fn without_a_link_everything_is_a_no_op() {
        let mut link = Link::on(None);
        link.awake(true);
        link.paused();
        assert_eq!(link.poll(), None);
    }

    #[test]
    fn the_loop_slows_down_once_quiet() {
        let t = Instant::now();
        let mut p = Pace::new(t);
        assert_eq!(p.step(t), BUSY_STEP);
        assert_eq!(p.step(t + BUSY_FOR), IDLE_STEP);
        p.touch(t + BUSY_FOR);
        assert_eq!(p.step(t + BUSY_FOR), BUSY_STEP);
    }
}
