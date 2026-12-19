// SPDX-License-Identifier: MIT
//! What a ZeroStack app needs from the CardputerZero, and nothing of any one app: a pixel canvas, the framebuffer it
//! goes to, the keyboard, the Gh0st OS shell and screenshots. Kept apart so that it can become a crate of its own.

pub mod canvas;
pub mod fb;
pub mod gh0st;
pub mod input;
pub mod screenshot;

pub use canvas::{Canvas, Rgb};
