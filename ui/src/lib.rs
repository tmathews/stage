//! Stage UI: an editor toolkit for Stage games.
//!
//! Its look takes after Blender's: dense rows of dark, softly shaded
//! widgets, joined into groups, in panels that fold away inside tiled
//! areas. The design and code are its own.
//!
//! It draws only through Stage's [`Engine`](stage::Engine), in app pixels.
//! Under Stage's window fit the UI scale sizes everything, and the painter
//! puts every edge on a screen pixel, so the interface stays crisp at any
//! UI scale on any display.
//!
//! | Module | What It Holds |
//! | --- | --- |
//! | [`theme`] | Colours and sizes |
//! | [`paint`] | Boxes, text and marks, snapped to screen pixels |
//! | [`widgets`] | How each widget looks in each state |

mod color;
pub mod paint;
pub mod theme;
pub mod widgets;

pub use color::Color;
pub use paint::{joined_column, joined_row, Painter, Rect};
pub use theme::{Metrics, Theme, WidgetColors};
pub use widgets::State;

use stage::{Engine, FontId};

/// Inter, the interface's typeface: clear at small sizes. Its licence is
/// beside it in the crate's assets.
static INTER: &[u8] = include_bytes!("../assets/Inter-Regular.ttf");

/// Load the interface's typeface into `engine`, once.
pub fn font<A>(engine: &mut dyn Engine<A>) -> Result<FontId, String> {
    engine.font_bytes("stage-ui/Inter-Regular.ttf", INTER)
}
