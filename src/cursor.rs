//! The pointer's look, as an app asks for it.

/// A cursor shape, by its CSS name: the desktop draws it from its own theme,
/// so it matches every other app and is sharp at every scale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Cursor {
    #[default]
    /// The arrow.
    Default,
    ContextMenu,
    Help,
    /// A link or other clickable thing.
    Pointer,
    /// Busy, but still taking input.
    Progress,
    Wait,
    Cell,
    /// For picking a point precisely.
    Crosshair,
    /// Over text that can be typed into or chosen.
    Text,
    VerticalText,
    Alias,
    Copy,
    /// Over something that moves any way.
    Move,
    NoDrop,
    /// Over something that can't be used now.
    NotAllowed,
    /// Over something that can be dragged.
    Grab,
    /// While dragging it.
    Grabbing,
    EResize,
    NResize,
    NeResize,
    NwResize,
    SResize,
    SeResize,
    SwResize,
    WResize,
    /// Over a border that moves left and right.
    EwResize,
    /// Over a border that moves up and down.
    NsResize,
    NeswResize,
    NwseResize,
    ColResize,
    RowResize,
    AllScroll,
    ZoomIn,
    ZoomOut,
}
