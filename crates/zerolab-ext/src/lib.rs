// SPDX-License-Identifier: MIT
//! The external screen of the display kit (EXT header): a 320x240 SPI panel with no MISO line, behind its own 5 V rail.
//!
//! The hardware facts and the dead ends are in `../ScreenExpansionKit/NOTES.md` and `../ECRAN-EXTERNE-2026-12-19.md`. The
//! panel code is that of ScreenExpansionKit (MIT) through ZeroTivi.

use std::io;

pub mod hardware;
pub mod panel;
pub mod power;

/// Size of the panel in pixels.
pub const W: usize = 320;
pub const H: usize = 240;

/// Why the panel could not be started.
#[derive(Debug)]
pub enum HwError {
    /// Somebody else owns the panel (ScreenExpansionKit's mirror, another app).
    Busy(String),
    Failed(String),
}

pub trait Display {
    /// `be` is whole rows in RGB565 big endian.
    fn write_rows(&mut self, y0: usize, be: &[u8]) -> io::Result<()>;
}

pub trait Hardware {
    type D: Display;
    /// Power the rail, open SPI/GPIO, initialise the panel.
    fn acquire(&mut self) -> Result<Self::D, HwError>;
    /// Put the panel to sleep, free the lines, cut the 5 V.
    fn release(&mut self, d: Self::D);
}
