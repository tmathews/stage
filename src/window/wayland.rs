//! Hand-rolled Wayland client layer: registry, xdg-shell window with
//! server-side decorations, keyboard and pointer input, cursor, output scale
//! tracking (fractional via wp-fractional-scale-v1 + viewporter, with integer
//! fallbacks) and the dmabuf feedback that names the GPU to render on.

use std::time::{Duration, Instant};

use wayland_client::{
    backend::WaylandError,
    delegate_noop,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{
        wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_surface,
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
};
use wayland_cursor::CursorTheme;

pub use cursor::Cursor;
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_dmabuf_feedback_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1, zwp_pointer_gestures_v1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use xkbcommon::xkb;

mod awake;
mod clipboard;
mod cursor;
mod extra;
mod gamepad;
mod lock;
mod pointers;
mod touch;

pub const BTN_LEFT: u32 = 272;
pub const BTN_RIGHT: u32 = 273;
pub const BTN_MIDDLE: u32 = 274;
/// The first of the extra mouse buttons -- on most mice the thumb's back
/// button -- and the last one [`PointerState::extra_down`] keeps a bit for.
pub const BTN_SIDE: u32 = 275;
pub const BTN_TASK: u32 = 279;

// The event types this backend produces live in `crate::input` so game code
// can consume them without depending on Wayland. Re-exported so
// `window::wayland::PointerState` paths resolve too.
pub use crate::input::PointerState;
pub use extra::Extra;
pub use touch::TouchChange;

/// A resolved key press (or repeat), or a release.
#[derive(Clone, Debug)]
pub struct KeyEvent {
    /// The Linux input event code: the key's position, whatever the layout.
    pub code: u32,
    pub keysym: xkb::Keysym,
    /// Committed text for this key (empty for e.g. arrows).
    pub utf8: String,
    pub ctrl: bool,
    pub shift: bool,
}

struct RepeatState {
    /// evdev keycode currently held (xkb keycode - 8)
    key: u32,
    next: Instant,
}

struct Keyboard {
    _kbd: wl_keyboard::WlKeyboard,
    context: xkb::Context,
    state: Option<xkb::State>,
    /// repeats per second / initial delay, from wl_keyboard.repeat_info
    repeat_rate: u32,
    repeat_delay_ms: u32,
    repeat: Option<RepeatState>,
    /// evdev keycodes pressed and not yet released, so losing focus can
    /// release them: the compositor sends no release for a key let go while
    /// the surface did not have the keyboard.
    held: Vec<u32>,
}

struct OutputEntry {
    output: wl_output::WlOutput,
    scale: i32,
    name: u32,
    /// The DRM connector this output is, e.g. "DP-4", from the `wl_output`
    /// `Name` event. `None` on a compositor advertising `wl_output` below
    /// version 4, which is the only reason [`Platform::current_output`] can
    /// come back empty on a mapped surface.
    connector: Option<String>,
}

pub struct Platform {
    pub surface: wl_surface::WlSurface,
    /// The xdg-shell objects giving the surface its window role, kept alive
    /// for the surface's lifetime.
    _xdg_surface: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    _decoration: Option<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1>,

    viewport: Option<wp_viewport::WpViewport>,
    _fractional: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    pointer: Option<wl_pointer::WlPointer>,
    /// Axis source of the scroll frame currently being assembled (finger vs
    /// wheel).
    scroll_source_finger: bool,
    /// Touchpad gestures, when the compositor has them, and the pointer's
    /// pinch. A pinch reports its scale since it began; the last one is
    /// kept to turn that into each update's growth.
    gestures: Option<zwp_pointer_gestures_v1::ZwpPointerGesturesV1>,
    pinch: Option<zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1>,
    pinch_last_scale: f64,
    keyboard: Option<Keyboard>,
    /// Resolved key presses and the repeats emitted so far. Private so the
    /// only way to read them is [`Platform::take_key_events`], which emits the
    /// repeats that have come due first: an app that wakes on
    /// [`Platform::next_repeat_deadline`] can't then drop the repeat.
    key_events: Vec<KeyEvent>,
    /// Whether this surface has the keyboard.
    pub keyboard_focus: bool,
    /// Resolved key releases, drained by the main loop. Every key a press
    /// reported through [`Platform::take_key_events`] is eventually reported
    /// here, including when the surface loses the keyboard with the key still
    /// down -- which is what makes hold-to-do-something safe to build on.
    /// Repeats have no release of their own.
    pub key_releases: Vec<KeyEvent>,

    /// Kept alive for the input devices' lifetimes.
    _seat: wl_seat::WlSeat,
    /// The shape manager, or (without one) the XCursor theme the app draws
    /// from itself — see `cursor.rs`.
    cursor_source: cursor::Source,
    /// The fallback's cursor surface; `None` with shapes.
    cursor_surface: Option<wl_surface::WlSurface>,
    /// The pointer's shape device, when the compositor has shapes.
    cursor_shape_device: Option<cursor::ShapeDevice>,
    /// Which cursor the app has asked for, and the serial of the last
    /// `Enter` -- which is what a cursor request has to carry, and so what
    /// lets one be made at any moment rather than only on the way in.
    cursor: Cursor,
    cursor_serial: Option<u32>,
    cursor_hidden: bool,
    /// Every bound output: the proxy, its integer scale, its registry name
    /// (so a `GlobalRemove` can be matched) and its connector.
    outputs: Vec<OutputEntry>,
    /// The outputs [`Platform::surface`] is currently on, most recently
    /// entered last. A surface spans two of them while it is being dragged
    /// across the boundary, so this is a set rather than one output, and
    /// [`Platform::current_output`] answers with the last to be entered.
    entered: Vec<wl_output::WlOutput>,

    pub running: bool,
    /// The compositor says nothing of the window can be seen (minimised,
    /// on another workspace, or the screen locked), so drawing is wasted.
    pub suspended: bool,
    /// The compositor has the window fullscreen.
    pub fullscreen: bool,
    pub configured: bool,
    pub logical_size: (u32, u32),
    pending_size: Option<(u32, u32)>,
    pub resized: bool,
    /// The compositor says an interactive resize is under way (xdg_toplevel's
    /// `resizing` state): sizes will keep coming, one per motion. Not an edge
    /// like `resized` — it holds for the whole drag.
    /// [`Gfx::settle`](crate::Gfx::settle) hands it to the window's
    /// [`Present`](crate::gpu::Present) policy.
    pub resizing: bool,
    pending_resizing: bool,

    fractional_scale: Option<f64>,
    preferred_buffer_scale: Option<i32>,
    output_scale: i32,
    applied_buffer_scale: i32,
    pub scale_changed: bool,
    /// The surface moved to a different output since the app last looked --
    /// ask [`Platform::current_output`] again. Set on the first enter too,
    /// so an app that only ever reads it on a change still learns where it
    /// started. The app clears it, like `resized`.
    pub output_changed: bool,

    /// The compositor's dmabuf feedback for [`Platform::surface`]: which GPU
    /// it composites this surface on, and so which one to render on to avoid
    /// a copy across GPUs. `None` until the first feedback arrives, or with no
    /// `zwp_linux_dmabuf_v1` v4.
    _dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    _dmabuf_feedback: Option<zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1>,
    pending_main_device: Option<u64>,
    main_device: Option<u64>,
    /// [`main_device`](Platform::main_device) changed since the app last
    /// looked. [`Gfx::settle`](crate::Gfx::settle) clears it.
    pub gpu_changed: bool,

    pub pointer_state: PointerState,

    /// The seat's gamepads, when the compositor hands them out itself.
    gamepads: Option<gamepad::Pads>,
    /// The seat's mice apart, when the compositor tells them apart.
    mice: Option<pointers::Mice>,
    /// What makes another window, the further windows made, and which of
    /// them the pointer is over; see `extra.rs`.
    shell: extra::Shell,
    extras: Vec<extra::Extra>,
    pointer_on: Option<usize>,
    app_id: String,
    /// Fingers on a touch screen; see `touch.rs`.
    touch: touch::Touch,

    /// Holding the pointer still for a drag; see `lock.rs`.
    lock: lock::Lock,
    /// Keeping the screen awake; see `awake.rs`.
    awake: awake::Awake,
    /// Copy and paste; see `clipboard.rs`.
    clipboard: clipboard::Clipboard,
    /// The serial of the last key or button press: what copying must carry.
    input_serial: Option<u32>,
    /// For objects made after setup, such as a pointer hold.
    qh: QueueHandle<Platform>,
}

/// Did this error kill the connection, or is it just "not right now"?
///
/// An event loop that polls the Wayland fd itself has to notice a dead
/// compositor on its own — and `EventQueue::dispatch_pending` will not tell
/// it. wayland-client swallows the socket error there on purpose ("the
/// potential socket error will be caught in other places anyway"), and the
/// other places are exactly two: `flush` and `ReadEventsGuard::read`. Drop
/// their errors with `.ok()` and a compositor exit stops being an event at
/// all: `poll` reports the closed fd readable forever, the read fails
/// forever, nothing reports it, and the loop spins at 100% of a core.
///
/// `WouldBlock` is the ordinary case and never fatal: the socket had nothing
/// to read, or could not take the whole write. libwayland does not make it
/// sticky either. Anything else — `EPIPE` at EOF, a protocol error — is the
/// end of the connection, and the only correct response is to exit.
pub fn connection_lost(e: &WaylandError) -> bool {
    match e {
        WaylandError::Io(io) => io.kind() != std::io::ErrorKind::WouldBlock,
        WaylandError::Protocol(_) => true,
    }
}

pub struct Init {
    pub conn: Connection,
    pub queue: EventQueue<Platform>,
    pub platform: Platform,
}

/// Create a desktop window: an xdg-toplevel, decorated by the compositor
/// when it offers to. `logical` is the requested size; the compositor may
/// answer with another in its first configure.
pub fn init(title: &str, app_id: &str, logical: (u32, u32)) -> Result<Init, String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("wayland connect: {e}"))?;
    let (globals, mut queue) =
        registry_queue_init::<Platform>(&conn).map_err(|e| format!("wayland registry: {e}"))?;
    let qh = queue.handle();

    let compositor: wl_compositor::WlCompositor = globals
        .bind(&qh, 4..=6, ())
        .map_err(|e| format!("wl_compositor: {e}"))?;
    let wm_base: xdg_wm_base::XdgWmBase = globals
        .bind(&qh, 1..=6, ())
        .map_err(|e| format!("xdg_wm_base: {e}"))?;
    let seat: wl_seat::WlSeat = globals
        .bind(&qh, 1..=7, ())
        .map_err(|e| format!("wl_seat: {e}"))?;
    let shm: Option<wl_shm::WlShm> = globals.bind(&qh, 1..=1, ()).ok();
    let deco_mgr: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1> =
        globals.bind(&qh, 1..=1, ()).ok();
    let fs_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1> =
        globals.bind(&qh, 1..=1, ()).ok();
    let viewporter: Option<wp_viewporter::WpViewporter> = globals.bind(&qh, 1..=1, ()).ok();
    // v4 for per-surface feedback: the GPU the compositor composites us on.
    let dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1> = globals.bind(&qh, 4..=5, ()).ok();

    // Bind every output so we can track integer scales for the fallback chain.
    let mut outputs = Vec::new();
    for global in globals.contents().clone_list() {
        if global.interface == "wl_output" {
            let output: wl_output::WlOutput =
                globals
                    .registry()
                    .bind(global.name, global.version.min(4), &qh, ());
            outputs.push(OutputEntry {
                output,
                scale: 1,
                name: global.name,
                connector: None,
            });
        }
    }

    let surface = compositor.create_surface(&qh, ());
    let fractional = fs_mgr
        .as_ref()
        .map(|m| m.get_fractional_scale(&surface, &qh, ()));
    let viewport = viewporter
        .as_ref()
        .map(|v| v.get_viewport(&surface, &qh, ()));
    let dmabuf_feedback = dmabuf
        .as_ref()
        .map(|d| d.get_surface_feedback(&surface, &qh, ()));

    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(title.to_string());
    toplevel.set_app_id(app_id.to_string());
    let decoration = deco_mgr.as_ref().map(|m| {
        let d = m.get_toplevel_decoration(&toplevel, &qh, ());
        d.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        d
    });
    surface.commit();

    // Shapes when the compositor has them; else the app's own XCursor theme.
    let cursor_source = match globals.bind::<cursor::ShapeManager, _, _>(&qh, 1..=1, ()) {
        Ok(m) => cursor::Source::Shape(m),
        Err(_) => {
            match shm.and_then(|shm| CursorTheme::load(&conn, shm, cursor::fallback_size()).ok()) {
                Some(t) => cursor::Source::Theme(t),
                None => cursor::Source::None,
            }
        }
    };
    let cursor_surface = matches!(cursor_source, cursor::Source::Theme(_))
        .then(|| compositor.create_surface(&qh, ()));
    let gamepads = globals
        .bind::<gamepad::Manager, _, _>(&qh, 1..=2, ())
        .ok()
        .map(|m| gamepad::Pads::new(m, &seat, &surface, &qh));
    let mice = globals
        .bind::<pointers::Manager, _, _>(&qh, 1..=1, ())
        .ok()
        .map(|m| pointers::Mice::new(m, &seat, &surface, &qh));

    let clipboard = {
        let manager: Option<clipboard::Manager> = globals.bind(&qh, 1..=3, ()).ok();
        let device = manager.as_ref().map(|m| m.get_data_device(&seat, &qh, ()));
        clipboard::Clipboard::new(manager, device)
    };
    let mut platform = Platform {
        surface,
        _xdg_surface: xdg_surface,
        toplevel,
        _decoration: decoration,
        viewport,
        _fractional: fractional,
        pointer: None,
        scroll_source_finger: false,
        gestures: globals.bind(&qh, 1..=3, ()).ok(),
        pinch: None,
        pinch_last_scale: 1.0,
        keyboard: None,
        key_events: Vec::new(),
        keyboard_focus: false,
        key_releases: Vec::new(),
        _seat: seat,
        cursor_source,
        cursor_surface,
        cursor_shape_device: None,
        cursor: Cursor::Default,
        cursor_serial: None,
        outputs,
        entered: Vec::new(),
        running: true,
        suspended: false,
        fullscreen: false,
        cursor_hidden: false,
        configured: false,
        logical_size: logical,
        pending_size: None,
        resized: false,
        resizing: false,
        pending_resizing: false,
        fractional_scale: None,
        preferred_buffer_scale: None,
        output_scale: 1,
        applied_buffer_scale: 1,
        scale_changed: false,
        output_changed: false,
        _dmabuf: dmabuf,
        _dmabuf_feedback: dmabuf_feedback,
        pending_main_device: None,
        main_device: None,
        gpu_changed: false,
        pointer_state: PointerState::default(),
        lock: lock::Lock {
            constraints: globals.bind(&qh, 1..=1, ()).ok(),
            relative_manager: globals.bind(&qh, 1..=1, ()).ok(),
            ..Default::default()
        },
        awake: awake::Awake {
            manager: globals.bind(&qh, 1..=1, ()).ok(),
            held: None,
        },
        clipboard,
        input_serial: None,
        qh: qh.clone(),
        gamepads,
        mice,
        shell: extra::Shell {
            compositor: compositor.clone(),
            wm_base: wm_base.clone(),
            decorations: deco_mgr,
            fractional: fs_mgr,
            viewporter,
        },
        extras: Vec::new(),
        pointer_on: None,
        app_id: app_id.to_string(),
        touch: touch::Touch::default(),
    };

    while !platform.configured {
        queue
            .blocking_dispatch(&mut platform)
            .map_err(|e| format!("wayland dispatch: {e}"))?;
    }
    platform.apply_scale();

    Ok(Init {
        conn,
        queue,
        platform,
    })
}

impl Platform {
    /// The DRM device (`dev_t`, usually a render node) the compositor
    /// composites [`surface`](Self::surface) on — its dmabuf feedback's main
    /// device. Render there and the compositor needn't copy the frames across
    /// GPUs; [`Gfx::new_on`](crate::Gfx::new_on) /
    /// [`Gfx::retarget`](crate::Gfx::retarget) take it. `None` before any
    /// feedback, or from a compositor without linux-dmabuf v4. Watch
    /// [`gpu_changed`](Self::gpu_changed): it moves when the surface moves to
    /// an output on another GPU.
    pub fn main_device(&self) -> Option<u64> {
        self.main_device
    }

    /// The DRM connector the window is on, e.g. `"DP-4"` — the name the
    /// compositor gave the output, which every major one takes from the
    /// connector. Pass it to [`set_fullscreen`](Self::set_fullscreen) to
    /// fullscreen onto a particular output.
    ///
    /// `None` before the surface has entered any output, and on a compositor
    /// advertising `wl_output` below version 4 — there is no name event
    /// there.
    ///
    /// While a window is being dragged across a boundary it is on two
    /// outputs at once; this answers with the one entered most recently,
    /// which is the one the compositor is on its way to settling on.
    pub fn current_output(&self) -> Option<&str> {
        let output = self.entered.last()?;
        self.outputs
            .iter()
            .find(|e| &e.output == output)?
            .connector
            .as_deref()
    }

    /// Ask to go fullscreen, on `connector` if it is named and bound, or
    /// wherever the compositor likes if not.
    ///
    /// The request is a request: it may be declined, and the answer arrives
    /// as an ordinary configure, so watch `resized` rather than assuming this
    /// took. Asked once and not re-asserted — a loop that keeps re-stating it
    /// fights the compositor.
    pub fn set_fullscreen(&self, connector: Option<&str>) {
        let output = connector.and_then(|want| {
            self.outputs
                .iter()
                .find(|e| e.connector.as_deref() == Some(want))
                .map(|e| &e.output)
        });
        self.toplevel.set_fullscreen(output);
    }

    /// Give the window back its own size. The pair to
    /// [`set_fullscreen`](Self::set_fullscreen).
    pub fn unset_fullscreen(&self) {
        self.toplevel.unset_fullscreen();
    }

    /// Retitle the window.
    pub fn set_title(&self, title: &str) {
        self.toplevel.set_title(title.to_string());
    }

    /// Effective output scale: fractional protocol wins, then the
    /// compositor's preferred integer buffer scale, then the scale of the
    /// output the surface is on.
    pub fn scale(&self) -> f64 {
        if let Some(s) = self.fractional_scale {
            return s;
        }
        self.preferred_buffer_scale
            .unwrap_or(self.output_scale)
            .max(1) as f64
    }

    /// Swapchain size in physical pixels for the current scale.
    pub fn physical_extent(&self) -> (u32, u32) {
        let (w, h) = self.logical_size;
        if self.viewport.is_some() {
            let s = self.scale();
            (
                ((w as f64 * s).round() as u32).max(1),
                ((h as f64 * s).round() as u32).max(1),
            )
        } else {
            let s = self.scale() as u32;
            (w * s, h * s)
        }
    }

    /// Push the current scale/size mapping to the compositor. With a
    /// viewport, the buffer (any size) is mapped onto the logical window
    /// size 1:1; without one we can only do integer buffer scales.
    pub fn apply_scale(&mut self) {
        if let Some(vp) = &self.viewport {
            let (w, h) = self.logical_size;
            vp.set_destination(w as i32, h as i32);
        } else {
            let s = self.scale() as i32;
            if s != self.applied_buffer_scale {
                self.surface.set_buffer_scale(s);
                self.applied_buffer_scale = s;
            }
        }
    }

    /// Clear per-iteration edge flags after input has been processed.
    pub fn end_input_frame(&mut self) {
        self.pointer_state.pressed = false;
        self.pointer_state.released = false;
        self.pointer_state.middle_pressed = false;
        self.pointer_state.right_pressed = false;
        self.pointer_state.scroll_dx = 0.0;
        self.pointer_state.scroll_dy = 0.0;
        self.pointer_state.scroll_finger = false;
        self.pointer_state.pinch = 0.0;
        self.pointer_state.rel_dx = 0.0;
        self.pointer_state.rel_dy = 0.0;
    }

    /// When the next key repeat is due, if a repeating key is held.
    pub fn next_repeat_deadline(&self) -> Option<Instant> {
        self.keyboard
            .as_ref()
            .and_then(|k| k.repeat.as_ref())
            .map(|r| r.next)
    }

    /// The key presses since the last call, in order, with every repeat that
    /// has come due by now among them. Call it once per pass of the loop; a
    /// held key's repeats arrive here at the times
    /// [`Platform::next_repeat_deadline`] names.
    pub fn take_key_events(&mut self) -> Vec<KeyEvent> {
        self.emit_key_repeats(Instant::now());
        std::mem::take(&mut self.key_events)
    }

    /// Queue a synthetic key event for each repeat that has come due.
    fn emit_key_repeats(&mut self, now: Instant) {
        let Some(kb) = self.keyboard.as_mut() else {
            return;
        };
        if kb.repeat_rate == 0 {
            return;
        }
        let interval = Duration::from_micros(1_000_000 / kb.repeat_rate.max(1) as u64);
        let mut events = Vec::new();
        if let (Some(rep), Some(state)) = (kb.repeat.as_mut(), kb.state.as_ref()) {
            while rep.next <= now {
                events.push(resolve_key(state, rep.key));
                rep.next += interval;
            }
        }
        self.key_events.extend(events);
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Platform {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        // Only outputs are tracked dynamically. Everything else is bound once
        // at init.
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_output" => {
                let output: wl_output::WlOutput = registry.bind(name, version.min(4), qh, ());
                state.outputs.push(OutputEntry {
                    output,
                    scale: 1,
                    name,
                    connector: None,
                });
            }
            wl_registry::Event::GlobalRemove { name } => {
                let Some(i) = state.outputs.iter().position(|e| e.name == name) else {
                    return;
                };
                let gone = state.outputs.remove(i);
                if gone.output.version() >= 3 {
                    gone.output.release();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Platform {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Platform {
    fn event(
        state: &mut Self,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            state.configured = true;
            state.resizing = state.pending_resizing;
            if let Some(size) = state.pending_size.take() {
                if size != state.logical_size {
                    state.logical_size = size;
                    state.resized = true;
                }
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                if width > 0 && height > 0 {
                    state.pending_size = Some((width as u32, height as u32));
                }
                let has = |want: xdg_toplevel::State| {
                    states
                        .chunks_exact(4)
                        .any(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]) == want as u32)
                };
                state.pending_resizing = has(xdg_toplevel::State::Resizing);
                state.suspended = has(xdg_toplevel::State::Suspended);
                state.fullscreen = has(xdg_toplevel::State::Fullscreen);
            }
            xdg_toplevel::Event::Close => state.running = false,
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for Platform {
    fn event(
        state: &mut Self,
        surface: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Only the window's surface drives the scale: the cursor surface
        // enters outputs of its own.
        if *surface != state.surface {
            return;
        }
        match event {
            wl_surface::Event::Enter { output } => {
                if let Some(e) = state.outputs.iter().find(|e| e.output == output) {
                    if state.output_scale != e.scale {
                        state.output_scale = e.scale;
                        state.scale_changed = true;
                    }
                }
                // Pushed rather than replacing: a window being dragged across
                // a boundary is on both outputs at once, and it is the most
                // recently entered one the compositor is about to settle on.
                let was = state.current_output().map(str::to_string);
                state.entered.retain(|o| *o != output);
                state.entered.push(output);
                state.output_changed |= was.as_deref() != state.current_output();
            }
            wl_surface::Event::Leave { output } => {
                let was = state.current_output().map(str::to_string);
                state.entered.retain(|o| *o != output);
                state.output_changed |= was.as_deref() != state.current_output();
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                if state.preferred_buffer_scale != Some(factor) {
                    state.preferred_buffer_scale = Some(factor);
                    state.scale_changed = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Platform {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Scale { factor } => {
                if let Some(e) = state.outputs.iter_mut().find(|e| e.output == *output) {
                    e.scale = factor;
                }
            }
            // wl_output v4. Compositors name outputs after their DRM
            // connector, which is what makes this string comparable to
            // anything that read the connector out of sysfs.
            wl_output::Event::Name { name } => {
                if let Some(e) = state.outputs.iter_mut().find(|e| e.output == *output) {
                    e.connector = Some(name);
                }
                // The name can arrive after the surface has already entered
                // this output, in which case `current_output` has been
                // answering `None` and the app has not heard the real answer.
                if state.entered.contains(output) {
                    state.output_changed = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            let s = scale as f64 / 120.0;
            if state.fractional_scale != Some(s) {
                state.fractional_scale = Some(s);
                state.scale_changed = true;
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Platform {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            // A capability that goes away takes its device with it: the
            // compositor makes the old object inert, so when the capability
            // comes back — the last keyboard unplugged and another plugged in,
            // a virtual keyboard replacing it — only a fresh one hears anything.
            if !caps.contains(wl_seat::Capability::Pointer) {
                if let Some(p) = state.pointer.take() {
                    if let Some(g) = state.pinch.take() {
                        g.destroy();
                    }
                    if let Some(d) = state.cursor_shape_device.take() {
                        d.destroy();
                    }
                    if p.version() >= 3 {
                        p.release();
                    }
                    state.pointer_state.is_down = false;
                    state.pointer_state.middle_down = false;
                    state.pointer_state.right_down = false;
                    state.pointer_state.extra_down = 0;
                }
            }
            if !caps.contains(wl_seat::Capability::Keyboard) {
                if let Some(kb) = state.keyboard.take() {
                    if let Some(s) = kb.state.as_ref() {
                        state
                            .key_releases
                            .extend(kb.held.iter().map(|&key| resolve_key(s, key)));
                    }
                    if kb._kbd.version() >= 3 {
                        kb._kbd.release();
                    }
                }
            }
            state.follow_touch(seat, caps.contains(wl_seat::Capability::Touch), qh);
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                let pointer = seat.get_pointer(qh, ());
                if let Some(g) = &state.gestures {
                    state.pinch = Some(g.get_pinch_gesture(&pointer, qh, ()));
                }
                state.cursor_shape_device = state.pointer_shape_device(&pointer, qh);
                state.follow_relative(&pointer, qh);
                state.pointer = Some(pointer);
            }
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(Keyboard {
                    _kbd: seat.get_keyboard(qh, ()),
                    context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
                    state: None,
                    repeat_rate: 25,
                    repeat_delay_ms: 400,
                    repeat: None,
                    held: Vec::new(),
                });
            }
        }
    }
}

fn resolve_key(state: &xkb::State, key: u32) -> KeyEvent {
    let keycode = xkb::Keycode::new(key + 8);
    let keysym = state.key_get_one_sym(keycode);
    let mut utf8 = state.key_get_utf8(keycode);
    // Strip control characters (Return, Escape, ^C...) from committed text.
    utf8.retain(|c| !c.is_control());
    KeyEvent {
        code: key,
        keysym,
        utf8,
        ctrl: state.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE),
        shift: state.mod_name_is_active(xkb::MOD_NAME_SHIFT, xkb::STATE_MODS_EFFECTIVE),
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(kb) = state.keyboard.as_mut() else {
            return;
        };
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(format),
                fd,
                size,
            } => {
                if format == wl_keyboard::KeymapFormat::XkbV1 {
                    let keymap = unsafe {
                        xkb::Keymap::new_from_fd(
                            &kb.context,
                            fd,
                            size as usize,
                            xkb::KEYMAP_FORMAT_TEXT_V1,
                            xkb::KEYMAP_COMPILE_NO_FLAGS,
                        )
                    };
                    if let Ok(Some(keymap)) = keymap {
                        kb.state = Some(xkb::State::new(&keymap));
                    }
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                kb.repeat_rate = rate.max(0) as u32;
                kb.repeat_delay_ms = delay.max(0) as u32;
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(s) = kb.state.as_mut() {
                    s.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                    // Mirror Ctrl, Shift and Alt onto the pointer so click
                    // handlers can see them (modifiers otherwise only reach us
                    // on a key event).
                    state.pointer_state.ctrl =
                        s.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE);
                    state.pointer_state.shift =
                        s.mod_name_is_active(xkb::MOD_NAME_SHIFT, xkb::STATE_MODS_EFFECTIVE);
                    state.pointer_state.alt =
                        s.mod_name_is_active(xkb::MOD_NAME_ALT, xkb::STATE_MODS_EFFECTIVE);
                }
            }
            wl_keyboard::Event::Key {
                serial,
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                let Some(s) = kb.state.as_ref() else { return };
                state.input_serial = Some(serial);
                match key_state {
                    wl_keyboard::KeyState::Pressed => {
                        state.key_events.push(resolve_key(s, key));
                        if !kb.held.contains(&key) {
                            kb.held.push(key);
                        }
                        let keymap = s.get_keymap();
                        if kb.repeat_rate > 0 && keymap.key_repeats(xkb::Keycode::new(key + 8)) {
                            kb.repeat = Some(RepeatState {
                                key,
                                next: Instant::now()
                                    + Duration::from_millis(kb.repeat_delay_ms as u64),
                            });
                        }
                    }
                    wl_keyboard::KeyState::Released => {
                        if kb.repeat.as_ref().is_some_and(|r| r.key == key) {
                            kb.repeat = None;
                        }
                        kb.held.retain(|&k| k != key);
                        state.key_releases.push(resolve_key(s, key));
                    }
                    _ => {}
                }
            }
            wl_keyboard::Event::Enter { .. } => state.keyboard_focus = true,
            wl_keyboard::Event::Leave { .. } => {
                state.keyboard_focus = false;
                kb.repeat = None;
                // Nothing will say these came up, so say it here.
                let held = std::mem::take(&mut kb.held);
                if let Some(s) = kb.state.as_ref() {
                    state
                        .key_releases
                        .extend(held.into_iter().map(|key| resolve_key(s, key)));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                // Its place is in the window it entered.
                state.pointer_on = state.extra_of(&surface);
                state.pointer_state.x = surface_x;
                state.pointer_state.y = surface_y;
                state.pointer_state.over = true;
                state.cursor_serial = Some(serial);
                state.apply_cursor(serial);
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_state.x = surface_x;
                state.pointer_state.y = surface_y;
            }
            wl_pointer::Event::Button {
                serial,
                button,
                state: btn_state,
                ..
            } => {
                state.input_serial = Some(serial);
                if button == BTN_LEFT {
                    match btn_state {
                        WEnum::Value(wl_pointer::ButtonState::Pressed) => {
                            state.pointer_state.is_down = true;
                            state.pointer_state.pressed = true;
                        }
                        WEnum::Value(wl_pointer::ButtonState::Released) => {
                            state.pointer_state.is_down = false;
                            state.pointer_state.released = true;
                        }
                        _ => {}
                    }
                } else if button == BTN_MIDDLE {
                    match btn_state {
                        WEnum::Value(wl_pointer::ButtonState::Pressed) => {
                            state.pointer_state.middle_down = true;
                            state.pointer_state.middle_pressed = true;
                        }
                        WEnum::Value(wl_pointer::ButtonState::Released) => {
                            state.pointer_state.middle_down = false;
                        }
                        _ => {}
                    }
                } else if (BTN_SIDE..=BTN_TASK).contains(&button) {
                    let bit = 1u8 << (button - BTN_SIDE);
                    match btn_state {
                        WEnum::Value(wl_pointer::ButtonState::Pressed) => {
                            state.pointer_state.extra_down |= bit;
                        }
                        WEnum::Value(wl_pointer::ButtonState::Released) => {
                            state.pointer_state.extra_down &= !bit;
                        }
                        _ => {}
                    }
                } else if button == BTN_RIGHT {
                    match btn_state {
                        WEnum::Value(wl_pointer::ButtonState::Pressed) => {
                            state.pointer_state.right_pressed = true;
                            state.pointer_state.right_down = true;
                        }
                        WEnum::Value(wl_pointer::ButtonState::Released) => {
                            state.pointer_state.right_down = false;
                        }
                        _ => {}
                    }
                }
            }
            // AxisSource precedes the Axis events of a scroll frame; it tells
            // us whether the scroll is a mouse wheel or a touchpad 2-finger
            // swipe.
            wl_pointer::Event::AxisSource {
                axis_source: WEnum::Value(src),
            } => {
                state.scroll_source_finger = matches!(
                    src,
                    wl_pointer::AxisSource::Finger | wl_pointer::AxisSource::Continuous
                );
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                match axis {
                    wl_pointer::Axis::VerticalScroll => state.pointer_state.scroll_dy += value,
                    wl_pointer::Axis::HorizontalScroll => state.pointer_state.scroll_dx += value,
                    _ => {}
                }
                state.pointer_state.scroll_finger = state.scroll_source_finger;
            }
            // Reset the source at each frame boundary so a scroll with no
            // AxisSource (or the next wheel after a touchpad) defaults to wheel
            // rather than reusing the previous frame's source.
            wl_pointer::Event::Frame => {
                state.scroll_source_finger = false;
            }
            // Buttons let go outside the window are never reported, so the
            // held state ends here.
            wl_pointer::Event::Leave { .. } => {
                state.pointer_state.over = false;
                state.pointer_state.is_down = false;
                state.pointer_state.middle_down = false;
                state.pointer_state.right_down = false;
                state.pointer_state.extra_down = 0;
                // The serial goes with it: a `set_cursor` for a pointer that
                // is somewhere else is not ours to make, and the next `Enter`
                // brings a fresh one along with the cursor it asks for.
                state.cursor_serial = None;
            }
            _ => {}
        }
    }
}

delegate_noop!(Platform: ignore zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1);
delegate_noop!(Platform: ignore wl_compositor::WlCompositor);
delegate_noop!(Platform: ignore wl_shm::WlShm);
delegate_noop!(Platform: ignore wp_viewporter::WpViewporter);
delegate_noop!(Platform: ignore zwp_pointer_gestures_v1::ZwpPointerGesturesV1);

impl Dispatch<zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1,
        event: zwp_pointer_gesture_pinch_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_pointer_gesture_pinch_v1::Event;
        match event {
            Event::Begin { .. } | Event::End { .. } => state.pinch_last_scale = 1.0,
            Event::Update { scale, .. } => {
                if state.pinch_last_scale > 0.0 && scale > 0.0 {
                    let grew = scale / state.pinch_last_scale;
                    let acc = &mut state.pointer_state.pinch;
                    *acc = if *acc == 0.0 { grew } else { *acc * grew };
                }
                state.pinch_last_scale = scale;
            }
            _ => {}
        }
    }
}
delegate_noop!(Platform: ignore wp_viewport::WpViewport);
delegate_noop!(Platform: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
delegate_noop!(Platform: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
delegate_noop!(Platform: ignore zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1);

impl Dispatch<zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_linux_dmabuf_feedback_v1::Event;
        match event {
            // A dev_t, in the host's byte order.
            Event::MainDevice { device } => {
                state.pending_main_device = device
                    .get(..8)
                    .and_then(|b| b.try_into().ok())
                    .map(u64::from_ne_bytes);
            }
            // The feedback is applied as a whole once it's all arrived.
            Event::Done => {
                if state.pending_main_device != state.main_device {
                    state.main_device = state.pending_main_device;
                    state.gpu_changed = true;
                }
            }
            // The format table's fd is dropped (closed) with the event; the
            // tranches matter to an allocator, not to Vulkan's WSI.
            _ => {}
        }
    }
}
