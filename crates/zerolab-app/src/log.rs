// SPDX-License-Identifier: MIT
//! The log of the app: `~/.local/share/zerolab/zerolab.log`, truncated at each start. The Gh0st OS shell keeps stderr and
//! no journal can be read over `ssh`, so this file is how anyone learns what the app did.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// `$XDG_DATA_HOME/zerolab/zerolab.log`, else `~/.local/share/zerolab/zerolab.log`.
pub fn log_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()).map(PathBuf::from);
    let base = base.or_else(|| std::env::var_os("HOME").filter(|d| !d.is_empty()).map(|h| Path::new(&h).join(".local/share")))?;
    Some(base.join("zerolab/zerolab.log"))
}

pub struct Log {
    file: Option<File>,
    start: Instant,
}

impl Log {
    /// Opens (and truncates) `path`; `None` keeps stderr only.
    pub fn open(path: Option<PathBuf>) -> Self {
        let file = path.and_then(|p| {
            if let Some(dir) = p.parent() {
                fs::create_dir_all(dir).ok()?;
            }
            File::create(p).ok()
        });
        Self { file, start: Instant::now() }
    }

    /// One line, with the seconds since the start. Also on stderr.
    pub fn line(&mut self, text: &str) {
        let line = format!("[{:8.2}] {text}", self.start.elapsed().as_secs_f32());
        eprintln!("zerolab: {line}");
        if let Some(f) = &mut self.file {
            let _ = writeln!(f, "{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("zerolab-app-log-{}-{id}-{tag}", std::process::id()))
    }

    #[test]
    fn lines_go_to_the_file_and_the_file_is_new_each_time() {
        let dir = temp_dir("dir");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("a/b/zerolab.log");
        let mut log = Log::open(Some(path.clone()));
        log.line("first");
        log.line("second");
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("] first") && text.contains("] second"));
        let mut again = Log::open(Some(path.clone()));
        again.line("third");
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1, "truncated at each start");
        Log::open(None).line("no file: only stderr");
        let _ = fs::remove_dir_all(&dir);
    }
}
