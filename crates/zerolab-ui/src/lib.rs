// SPDX-License-Identifier: MIT
//! ZeroLab screens: the tile grid / list home screen, the four languages, the dark and light themes and the
//! system Noto CJK font (with a fontless fallback). Draws on a canvas of any size.

// the drawing functions take a position, a size and a style
#![allow(clippy::too_many_arguments)]

pub mod detail;
pub mod font;
pub mod i18n;
pub mod painter;
pub mod report;
pub mod services_screen;
pub mod style;
pub mod tiles;

pub use detail::draw_detail;
pub use font::Fonts;
pub use i18n::{step_label, tr, Lang, Str};
pub use painter::Painter;
pub use style::{Theme, ThemeKind, BAR_H, CONTENT_TOP, FOOT_H, INSET};
pub use tiles::{draw, Entry, Mode, View, GRID_TILES, LIST_ROWS};
pub use zerostack_platform::{Canvas, Rgb};
pub mod entity_picker;
