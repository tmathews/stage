//! The toolkit's own icons: line drawings on a 16-pixel grid, drawn in the
//! colour of the text beside them. A game adds its own the same way, with
//! Stage's `Engine::icon`.

use stage::{Engine, Icon};

/// Every icon the toolkit ships.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Icons {
    pub object: Icon,
    pub material: Icon,
    pub physics: Icon,
    pub scene: Icon,
    pub eye: Icon,
    pub lock: Icon,
    pub play: Icon,
    pub stop: Icon,
}

impl Icons {
    /// Add the icons to `engine`, once.
    pub fn load<A>(e: &mut dyn Engine<A>) -> Icons {
        macro_rules! icon {
            ($name:literal) => {
                e.icon(
                    concat!("backstage/", $name),
                    include_bytes!(concat!("../assets/icons/", $name, ".svg")),
                    true,
                )
            };
        }
        Icons {
            object: icon!("object"),
            material: icon!("material"),
            physics: icon!("physics"),
            scene: icon!("scene"),
            eye: icon!("eye"),
            lock: icon!("lock"),
            play: icon!("play"),
            stop: icon!("stop"),
        }
    }
}
