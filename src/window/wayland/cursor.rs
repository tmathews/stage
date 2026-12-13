//! The cursor an app asks for, by shape (`wp_cursor_shape_manager_v1`).
//!
//! The app names a shape; the compositor draws it from the desktop's cursor
//! theme at exactly the size the output needs. That is the whole point: one
//! theme and one size for the desktop, set in one place, sharp at every
//! scale, instead of every app loading its own copy of a theme at whatever
//! size it guessed.
//!
//! A compositor without the protocol gets the old behaviour: the app loads
//! the system's XCursor theme itself (`$XCURSOR_THEME` at `$XCURSOR_SIZE`,
//! if anything sets them) and attaches the image to a cursor surface. That
//! path knows nothing of output scale and shows only a cursor's first frame.

use wayland_client::{delegate_noop, protocol::wl_pointer, QueueHandle};
use wayland_cursor::CursorTheme;
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{self, Shape},
    wp_cursor_shape_manager_v1,
};

use super::Platform;

pub(super) type ShapeManager = wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
pub(super) type ShapeDevice = wp_cursor_shape_device_v1::WpCursorShapeDeviceV1;

macro_rules! cursors {
    ($($(#[$doc:meta])* $v:ident => [$($name:literal),+];)+) => {
        /// A cursor shape: the CSS cursor names, which are also the
        /// protocol's.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
        pub enum Cursor {
            #[default]
            $($(#[$doc])* $v,)+
        }

        impl Cursor {
            pub(super) fn shape(self) -> Shape {
                match self {
                    $(Cursor::$v => Shape::$v,)+
                }
            }

            /// The XCursor names to try, most wanted first, for a compositor
            /// without the shape protocol. Themes disagree about names (the
            /// same hand is `grabbing` in one, `closedhand` in another), so
            /// each shape carries the legacy spellings after its CSS one.
            fn xcursor_names(self) -> &'static [&'static str] {
                match self {
                    $(Cursor::$v => &[$($name),+],)+
                }
            }
        }
    };
}

cursors! {
    /// The arrow.
    Default => ["default", "left_ptr"];
    ContextMenu => ["context-menu"];
    Help => ["help", "question_arrow", "whats_this"];
    /// A link or other clickable thing.
    Pointer => ["pointer", "hand2", "hand1"];
    /// Busy, but still taking input.
    Progress => ["progress", "left_ptr_watch"];
    Wait => ["wait", "watch"];
    Cell => ["cell", "plus"];
    Crosshair => ["crosshair", "cross", "tcross"];
    Text => ["text", "xterm", "ibeam"];
    VerticalText => ["vertical-text"];
    Alias => ["alias", "dnd-link"];
    Copy => ["copy", "dnd-copy"];
    Move => ["move", "dnd-move"];
    NoDrop => ["no-drop", "dnd-no-drop"];
    NotAllowed => ["not-allowed", "crossed_circle", "forbidden"];
    Grab => ["grab", "openhand", "hand1"];
    Grabbing => ["grabbing", "closedhand", "fleur"];
    EResize => ["e-resize", "right_side"];
    NResize => ["n-resize", "top_side"];
    NeResize => ["ne-resize", "top_right_corner"];
    NwResize => ["nw-resize", "top_left_corner"];
    SResize => ["s-resize", "bottom_side"];
    SeResize => ["se-resize", "bottom_right_corner"];
    SwResize => ["sw-resize", "bottom_left_corner"];
    WResize => ["w-resize", "left_side"];
    EwResize => ["ew-resize", "sb_h_double_arrow", "h_double_arrow"];
    NsResize => ["ns-resize", "sb_v_double_arrow", "v_double_arrow"];
    NeswResize => ["nesw-resize", "fd_double_arrow"];
    NwseResize => ["nwse-resize", "bd_double_arrow"];
    ColResize => ["col-resize", "sb_h_double_arrow"];
    RowResize => ["row-resize", "sb_v_double_arrow"];
    AllScroll => ["all-scroll", "fleur"];
    ZoomIn => ["zoom-in"];
    ZoomOut => ["zoom-out"];
}

/// What [`Platform`] needs to show a cursor: the shape manager, or the
/// fallback's theme.
pub(super) enum Source {
    Shape(ShapeManager),
    Theme(CursorTheme),
    None,
}

/// The fallback's size: `XCURSOR_SIZE`, else the XCursor default.
pub(super) fn fallback_size() -> u32 {
    std::env::var("XCURSOR_SIZE")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(24)
}

impl Platform {
    /// Show `cursor` while the pointer is over this window. Takes effect at once while the pointer is here, and is
    /// remembered for the next time it enters.
    pub fn set_cursor(&mut self, cursor: Cursor) {
        if self.cursor == cursor {
            return;
        }
        self.cursor = cursor;
        if let Some(serial) = self.cursor_serial {
            self.apply_cursor(serial);
        }
    }

    /// The shape device for a new pointer, when the compositor has shapes.
    pub(super) fn pointer_shape_device(
        &self,
        pointer: &wl_pointer::WlPointer,
        qh: &QueueHandle<Self>,
    ) -> Option<ShapeDevice> {
        match &self.cursor_source {
            Source::Shape(m) => Some(m.get_pointer(pointer, qh, ())),
            _ => None,
        }
    }

    /// Hide the cursor over this window, or show it again: hidden while a
    /// game is played with a pad, say.
    pub fn set_cursor_hidden(&mut self, hidden: bool) {
        if self.cursor_hidden == hidden {
            return;
        }
        self.cursor_hidden = hidden;
        if let Some(serial) = self.cursor_serial {
            self.apply_cursor(serial);
        }
    }

    pub(super) fn apply_cursor(&mut self, serial: u32) {
        if self.cursor_hidden {
            if let Some(pointer) = &self.pointer {
                pointer.set_cursor(serial, None, 0, 0);
            }
            return;
        }
        if let Some(dev) = &self.cursor_shape_device {
            dev.set_shape(serial, self.cursor.shape());
            return;
        }
        let (Source::Theme(theme), Some(csurf), Some(pointer)) = (
            &mut self.cursor_source,
            self.cursor_surface.as_ref(),
            self.pointer.as_ref(),
        ) else {
            return;
        };
        // None of the names in the theme: leave the cursor as it is, rather
        // than a pointer that vanishes under an unusual theme.
        let Some(name) = self.cursor.in_theme(theme) else {
            return;
        };
        let img = &theme.get_cursor(name).expect("found above")[0];
        let (hx, hy) = img.hotspot();
        csurf.attach(Some(img), 0, 0);
        csurf.damage(0, 0, i32::MAX, i32::MAX);
        csurf.commit();
        pointer.set_cursor(serial, Some(csurf), hx as i32, hy as i32);
    }
}

impl Cursor {
    /// The first of this shape's XCursor names that `theme` carries.
    fn in_theme(self, theme: &mut CursorTheme) -> Option<&'static str> {
        self.xcursor_names()
            .iter()
            .copied()
            .find(|n| theme.get_cursor(n).is_some())
    }
}

delegate_noop!(Platform: ignore ShapeManager);
delegate_noop!(Platform: ignore ShapeDevice);
