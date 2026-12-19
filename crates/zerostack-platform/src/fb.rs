// SPDX-License-Identifier: MIT
//! The panel of the CardputerZero as a Linux framebuffer: 320x170, 16 bits per pixel (RGB565).

use crate::canvas::Canvas;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

pub struct Framebuffer {
    file: File,
    stride: usize,
    width: usize,
    /// The last frame written (RGB565), to send only the rows that changed: the panel is on a SPI bus.
    previous: std::cell::RefCell<Vec<u8>>,
}

/// Inclusive ranges of rows (of `row_bytes` bytes) that differ between two frames of the same size.
pub fn changed_row_runs(previous: &[u8], current: &[u8], row_bytes: usize) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    if previous.len() != current.len() || row_bytes == 0 {
        return vec![(0, current.len() / row_bytes.max(1) - 1)];
    }
    for (y, (a, b)) in previous.chunks(row_bytes).zip(current.chunks(row_bytes)).enumerate() {
        if a != b {
            match runs.last_mut() {
                Some(last) if last.1 + 1 == y => last.1 = y,
                _ => runs.push((y, y)),
            }
        }
    }
    runs
}

/// Finds the framebuffer whose size is `w`x`h` at 16 bpp, returning its device path and line length in bytes.
fn find(w: usize, h: usize) -> Option<(String, usize)> {
    let mut found = fs::read_dir("/sys/class/graphics").ok()?.flatten().filter_map(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        name.strip_prefix("fb")?.parse::<u32>().ok()?;
        let read = |f: &str| fs::read_to_string(e.path().join(f)).ok().map(|s| s.trim().to_owned());
        let size = read("virtual_size")?;
        let bpp: usize = read("bits_per_pixel")?.parse().ok()?;
        let stride: usize = read("stride")?.parse().ok()?;
        (size == format!("{w},{h}") && bpp == 16).then(|| (format!("/dev/{name}"), stride))
    });
    found.next()
}

impl Framebuffer {
    pub fn open(w: usize, h: usize) -> Result<Self, String> {
        let (path, stride) =
            crate::gh0st::screen(w, h).or_else(|| find(w, h)).ok_or_else(|| format!("no {w}x{h} 16 bpp framebuffer found"))?;
        Self::on(path.as_ref(), stride, w)
    }

    /// A screen of `width` pixels whose lines are `stride` bytes apart, at `path`.
    pub fn on(path: &Path, stride: usize, width: usize) -> Result<Self, String> {
        let file = OpenOptions::new().write(true).open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        Ok(Self { file, stride, width, previous: std::cell::RefCell::new(Vec::new()) })
    }

    /// Forgets what is on the screen: the next frame is written whole.
    pub fn invalidate(&self) {
        self.previous.borrow_mut().clear();
    }

    /// Writes the rows of the canvas that changed since the last call (the whole canvas the first time).
    pub fn present(&self, canvas: &Canvas) -> io::Result<()> {
        let data = canvas.to_rgb565();
        let row = self.width * 2;
        let mut previous = self.previous.borrow_mut();
        let runs = if previous.is_empty() { vec![(0, data.len() / row - 1)] } else { changed_row_runs(&previous, &data, row) };
        for (y0, y1) in runs {
            let rows = &data[y0 * row..(y1 + 1) * row];
            if self.stride == row {
                self.file.write_all_at(rows, (y0 * self.stride) as u64)?;
            } else {
                for (i, line) in rows.chunks(row).enumerate() {
                    self.file.write_all_at(line, ((y0 + i) * self.stride) as u64)?;
                }
            }
        }
        *previous = data;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_written_line_by_line_and_then_only_what_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fb");
        std::fs::write(&path, [0xAAu8; 3 * 6]).unwrap();
        // two pixels a line, with two bytes of padding the app must leave alone
        let screen = Framebuffer::on(&path, 6, 2).unwrap();
        let mut canvas = Canvas::new(2, 3, 0xFF0000);
        screen.present(&canvas).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), [0, 0xF8, 0, 0xF8, 0xAA, 0xAA].repeat(3));
        // what has not changed is not sent again
        std::fs::write(&path, [0x11u8; 3 * 6]).unwrap();
        canvas.set(0, 1, 0x00FF00);
        screen.present(&canvas).unwrap();
        let got = std::fs::read(&path).unwrap();
        assert_eq!((&got[..6], &got[6..10], &got[12..]), (&[0x11; 6][..], &[0xE0, 0x07, 0, 0xF8][..], &[0x11; 6][..]));
        screen.invalidate();
        screen.present(&canvas).unwrap();
        assert_eq!(std::fs::read(&path).unwrap()[..2], [0, 0xF8]);
    }

    #[test]
    fn a_missing_screen_is_an_error() {
        assert!(Framebuffer::on(Path::new("/nonexistent/fb"), 4, 2).is_err());
    }

    #[test]
    fn only_the_changed_rows_are_reported_and_adjacent_ones_merge() {
        let a = vec![0u8; 10 * 4];
        let mut b = a.clone();
        assert!(changed_row_runs(&a, &b, 4).is_empty());
        b[4 * 2] = 1; // row 2
        b[4 * 3 + 1] = 1; // row 3
        b[4 * 7 + 3] = 1; // row 7
        assert_eq!(changed_row_runs(&a, &b, 4), [(2, 3), (7, 7)]);
        assert_eq!(changed_row_runs(&a, &[0u8; 8], 4), [(0, 1)]); // size mismatch: everything
    }
}
