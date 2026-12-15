//! Further windows of the same app: a second screen beside the main one.
//!
//! Each is a top-level window on the main one's connection, so they share
//! its seat: one keyboard, one pointer, one set of pads, whichever window
//! they are over. A further window knows only its own size, scale and
//! whether it is shown; the pointer and fingers say which window they are
//! on.
//!
//! They are told apart from the main window by the number each object is
//! made with, which keeps the main window's handling as it was.

use wayland_client::protocol::{wl_compositor, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use super::Platform;

/// What it takes to make another window, kept from setup.
pub(super) struct Shell {
    pub compositor: wl_compositor::WlCompositor,
    pub wm_base: xdg_wm_base::XdgWmBase,
    pub decorations: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    pub fractional: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    pub viewporter: Option<wp_viewporter::WpViewporter>,
}

/// One further window.
pub struct Extra {
    pub surface: wl_surface::WlSurface,
    _xdg_surface: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    decoration: Option<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1>,
    viewport: Option<wp_viewport::WpViewport>,
    fractional: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    /// Its size in logical pixels, and one waiting for its configure.
    pub logical_size: (u32, u32),
    pending_size: Option<(u32, u32)>,
    /// The compositor's scale for it; 1 where it gives none.
    scale: f64,
    /// It has a size from the compositor, so it can be drawn to.
    pub configured: bool,
    /// Its size or scale changed since [`Extra::take_changed`].
    changed: bool,
    /// Not shown, so nothing waits to take its frames.
    pub suspended: bool,
    /// The user closed it.
    pub closed: bool,
}

impl Extra {
    /// Its scale: without a viewport to map any buffer onto it, whole
    /// numbers only.
    pub fn scale(&self) -> f64 {
        if self.viewport.is_some() {
            self.scale
        } else {
            1.0
        }
    }

    /// Its size in physical pixels.
    pub fn physical_extent(&self) -> (u32, u32) {
        let (w, h) = self.logical_size;
        let s = self.scale();
        (
            ((w as f64 * s).round() as u32).max(1),
            ((h as f64 * s).round() as u32).max(1),
        )
    }

    /// Whether its size or scale changed since last asked, telling the
    /// compositor how its buffer maps onto it if so.
    pub fn take_changed(&mut self) -> bool {
        if !std::mem::take(&mut self.changed) {
            return false;
        }
        if let Some(vp) = &self.viewport {
            let (w, h) = self.logical_size;
            vp.set_destination(w as i32, h as i32);
        }
        true
    }
}

impl Platform {
    /// Open a further window of `size` logical pixels. It can be drawn to
    /// once [`Extra::configured`], after the compositor has answered.
    pub fn open_extra(&mut self, title: &str, size: (u32, u32)) -> usize {
        let qh = self.qh.clone();
        let index = self.extras.len();
        let shell = &self.shell;
        let surface = shell.compositor.create_surface(&qh, ());
        let fractional = shell
            .fractional
            .as_ref()
            .map(|m| m.get_fractional_scale(&surface, &qh, index));
        let viewport = shell
            .viewporter
            .as_ref()
            .map(|v| v.get_viewport(&surface, &qh, ()));
        let xdg_surface = shell.wm_base.get_xdg_surface(&surface, &qh, index);
        let toplevel = xdg_surface.get_toplevel(&qh, index);
        toplevel.set_title(title.to_string());
        toplevel.set_app_id(self.app_id.clone());
        let decoration = shell.decorations.as_ref().map(|m| {
            let d = m.get_toplevel_decoration(&toplevel, &qh, ());
            d.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
            d
        });
        surface.commit();
        self.extras.push(Extra {
            surface,
            _xdg_surface: xdg_surface,
            toplevel,
            decoration,
            viewport,
            fractional,
            logical_size: (size.0.max(1), size.1.max(1)),
            pending_size: None,
            scale: 1.0,
            configured: false,
            changed: true,
            suspended: false,
            closed: false,
        });
        index
    }

    pub fn extra(&self, index: usize) -> Option<&Extra> {
        self.extras.get(index)
    }

    pub fn extra_mut(&mut self, index: usize) -> Option<&mut Extra> {
        self.extras.get_mut(index)
    }

    /// Which further window a surface is, if one: for the pointer and
    /// fingers to say what they are on.
    pub(super) fn extra_of(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.extras.iter().position(|e| e.surface == *surface)
    }

    /// The further window the pointer is over, or `None` on the main one.
    pub fn pointer_window(&self) -> Option<usize> {
        self.pointer_on
    }
}

impl Extra {
    /// Take the window off the screen for good. What hangs off the window
    /// goes first: a compositor ends the connection over a decoration
    /// left without its window.
    pub fn destroy(&self) {
        if let Some(d) = &self.decoration {
            d.destroy();
        }
        if let Some(f) = &self.fractional {
            f.destroy();
        }
        if let Some(v) = &self.viewport {
            v.destroy();
        }
        self.toplevel.destroy();
        self._xdg_surface.destroy();
        self.surface.destroy();
    }
}

impl Dispatch<xdg_surface::XdgSurface, usize> for Platform {
    fn event(
        state: &mut Self,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let xdg_surface::Event::Configure { serial } = event else {
            return;
        };
        xdg_surface.ack_configure(serial);
        let Some(e) = state.extras.get_mut(*index) else {
            return;
        };
        e.configured = true;
        if let Some(size) = e.pending_size.take().filter(|s| *s != e.logical_size) {
            e.logical_size = size;
            e.changed = true;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, usize> for Platform {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(e) = state.extras.get_mut(*index) else {
            return;
        };
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                if width > 0 && height > 0 {
                    e.pending_size = Some((width as u32, height as u32));
                }
                let suspended = xdg_toplevel::State::Suspended as u32;
                e.suspended = states
                    .chunks_exact(4)
                    .any(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]) == suspended);
            }
            xdg_toplevel::Event::Close => e.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, usize> for Platform {
    fn event(
        state: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wp_fractional_scale_v1::Event::PreferredScale { scale } = event else {
            return;
        };
        let s = scale as f64 / 120.0;
        if let Some(e) = state.extras.get_mut(*index).filter(|e| e.scale != s) {
            e.scale = s;
            e.changed = true;
        }
    }
}
