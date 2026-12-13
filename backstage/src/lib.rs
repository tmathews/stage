//! Backstage: an editor and debug UI toolkit for Stage games, for the
//! tools a game builds beside itself rather than its own menus and HUD.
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
//! | [`icons`] | The toolkit's own icons |
//! | [`areas`] | The window tiled into areas with draggable borders |
//! | [`Ui`], [`Frame`] | Widgets laid out and responding, frame by frame |
//!
//! ```no_run
//! # fn f(stage: &mut stage::Stage<u8>, ui: &mut backstage::Ui) {
//! # let (mut roughness, mut name) = (0.5, String::new());
//! let mut f = ui.frame(stage);
//! f.begin_region(backstage::Rect::new(0.0, 0.0, 320.0, 600.0));
//! if f.begin_panel("Material") {
//!     f.slider("Roughness", &mut roughness, 0.0, 1.0);
//!     f.text("Name", &mut name);
//!     f.end_panel();
//! }
//! f.end_region();
//! f.finish();
//! # }
//! ```

pub mod areas;
mod color;
pub mod edit;
pub mod icons;
pub mod paint;
pub mod theme;
mod ui;
pub mod widgets;

pub use areas::{Areas, Placed, Split};
pub use color::Color;
pub use icons::Icons;
pub use paint::{joined_column, joined_row, Painter, Rect};
pub use theme::{Metrics, Theme, WidgetColors};
pub use ui::{
    Canvas, Frame, Hold, Id, ListEvent, ListOptions, Num, ToolButton, TreeResponse, TreeRow, Ui,
};
pub use widgets::State;

use stage::{Engine, FontId};

/// Inter, the interface's typeface: clear at small sizes. Its licence is
/// beside it in the crate's assets.
static INTER: &[u8] = include_bytes!("../assets/Inter-Regular.ttf");

/// Load the interface's typeface into `engine`, once.
pub fn font<A>(engine: &mut dyn Engine<A>) -> Result<FontId, String> {
    engine.font_bytes("backstage/Inter-Regular.ttf", INTER)
}
