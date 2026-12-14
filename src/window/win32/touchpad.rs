//! Touchpad gestures, through DirectManipulation.
//!
//! A precision touchpad's scrolls and pinches reach an ordinary window only
//! as mouse wheel messages, which can't be told from a wheel's. Windows'
//! own way to read them is DirectManipulation, as browsers do: the window
//! hands each touchpad contact to a viewport, the system tracks the
//! fingers, and the viewport's content moves and scales under them. The
//! changes in that transform are the gesture: its movement a swipe, its
//! growth a pinch, as the Wayland backend reports them.
//!
//! The content is far larger than the viewport, so a pan never meets an
//! edge, and goes back where it started after each gesture. Inertia is
//! off: a gesture ends when the fingers lift. With pinch to zoom off in
//! Windows' touchpad settings, a pinch comes as a swipe, as in browsers.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;

use windows::core::{implement, Ref, Result as WinResult};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::DirectManipulation::{
    DirectManipulationManager, IDirectManipulationContent, IDirectManipulationManager,
    IDirectManipulationPrimaryContent, IDirectManipulationUpdateManager,
    IDirectManipulationViewport, IDirectManipulationViewportEventHandler,
    IDirectManipulationViewportEventHandler_Impl, DIRECTMANIPULATION_CONFIGURATION_INTERACTION,
    DIRECTMANIPULATION_CONFIGURATION_RAILS_X, DIRECTMANIPULATION_CONFIGURATION_RAILS_Y,
    DIRECTMANIPULATION_CONFIGURATION_SCALING, DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_X,
    DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_Y, DIRECTMANIPULATION_READY,
    DIRECTMANIPULATION_RUNNING, DIRECTMANIPULATION_STATUS,
    DIRECTMANIPULATION_VIEWPORT_OPTIONS_MANUALUPDATE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::UI::Input::Pointer::GetPointerType;
use windows_sys::Win32::UI::WindowsAndMessaging::PT_TOUCHPAD;

/// The viewport's size, in its own units: only the changes matter.
const VIEWPORT: f32 = 1000.0;
/// How far the content reaches past the viewport each way.
const REACH: i32 = 1_000_000;
/// A gesture is a pinch once it has scaled by this much, and a swipe until
/// then.
const PINCH_FROM: f32 = 0.02;

/// What a gesture did since the last update.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Gesture {
    /// The fingers moved this far, in physical pixels.
    Pan(f32, f32),
    /// The fingers spread by this factor.
    Pinch(f32),
}

/// One gesture's progress: the transform last seen, and what it is.
#[derive(Default)]
struct State {
    running: Cell<bool>,
    /// Scale and translation last seen; `None` until the gesture's first
    /// update, which is only the baseline.
    last: Cell<Option<(f32, f32, f32)>>,
    /// The scale at the baseline, to tell a pinch from a swipe.
    start: Cell<f32>,
    pinching: Cell<bool>,
    out: RefCell<Vec<Gesture>>,
}

impl State {
    fn begin(&self) {
        self.running.set(true);
        self.last.set(None);
        self.pinching.set(false);
    }

    /// The transform moved to scale `s` and translation `x`, `y`.
    fn moved(&self, s: f32, x: f32, y: f32) {
        if !self.running.get() || s <= 0.0 {
            return;
        }
        let Some((ls, lx, ly)) = self.last.replace(Some((s, x, y))) else {
            self.start.set(s);
            return;
        };
        if !self.pinching.get() && (s / self.start.get() - 1.0).abs() > PINCH_FROM {
            self.pinching.set(true);
        }
        let g = if self.pinching.get() {
            Gesture::Pinch(s / ls)
        } else {
            Gesture::Pan(x - lx, y - ly)
        };
        if g != Gesture::Pinch(1.0) && g != Gesture::Pan(0.0, 0.0) {
            self.out.borrow_mut().push(g);
        }
    }
}

#[implement(IDirectManipulationViewportEventHandler)]
struct Handler {
    state: Rc<State>,
}

impl IDirectManipulationViewportEventHandler_Impl for Handler_Impl {
    fn OnViewportStatusChanged(
        &self,
        viewport: Ref<IDirectManipulationViewport>,
        current: DIRECTMANIPULATION_STATUS,
        _previous: DIRECTMANIPULATION_STATUS,
    ) -> WinResult<()> {
        if current == DIRECTMANIPULATION_RUNNING {
            self.state.begin();
        } else if current == DIRECTMANIPULATION_READY && self.state.running.replace(false) {
            // Back where it started, for the next gesture.
            if let Some(v) = viewport.as_ref() {
                unsafe { v.ZoomToRect(0.0, 0.0, VIEWPORT, VIEWPORT, false)? };
            }
        }
        Ok(())
    }

    fn OnViewportUpdated(&self, _viewport: Ref<IDirectManipulationViewport>) -> WinResult<()> {
        Ok(())
    }

    fn OnContentUpdated(
        &self,
        _viewport: Ref<IDirectManipulationViewport>,
        content: Ref<IDirectManipulationContent>,
    ) -> WinResult<()> {
        let Some(content) = content.as_ref() else {
            return Ok(());
        };
        // A 2D affine transform: scale on the diagonal, then translation.
        let mut m = [0f32; 6];
        unsafe { content.GetContentTransform(&mut m)? };
        self.state.moved(m[0], m[4], m[5]);
        Ok(())
    }
}

/// What the window procedure needs: the viewport, to hand it contacts.
pub(super) struct Contacts(IDirectManipulationViewport);

impl Contacts {
    /// For `DM_POINTERHITTEST`: a touchpad's contact goes to the viewport.
    pub(super) fn hit_test(&self, wparam: usize) {
        let id = (wparam & 0xffff) as u32;
        let mut kind = 0;
        if unsafe { GetPointerType(id, &mut kind) } != 0 && kind == PT_TOUCHPAD {
            let _ = unsafe { self.0.SetContact(id) };
        }
    }
}

/// A window's touchpad gestures.
pub(super) struct Touchpad {
    /// Always there until `Drop`, which lets it go before stopping COM.
    inner: Option<Inner>,
    /// COM was started here, and must be stopped here.
    com: bool,
}

struct Inner {
    hwnd: HWND,
    manager: IDirectManipulationManager,
    updates: IDirectManipulationUpdateManager,
    viewport: IDirectManipulationViewport,
    cookie: u32,
    state: Rc<State>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        unsafe {
            let _ = self.viewport.RemoveEventHandler(self.cookie);
            let _ = self.viewport.Abandon();
            let _ = self.manager.Deactivate(self.hwnd);
        }
    }
}

impl Touchpad {
    /// Reads gestures over `hwnd`, a window of this thread.
    pub(super) fn new(hwnd: *mut c_void) -> Result<Touchpad, String> {
        // DirectManipulation lives in a single-threaded apartment, as the
        // audio already asked for on this thread; that is no error.
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let made = unsafe { Self::make(HWND(hwnd), com) };
        if made.is_err() && com {
            unsafe { CoUninitialize() };
        }
        made
    }

    unsafe fn make(hwnd: HWND, com: bool) -> Result<Touchpad, String> {
        let inner = unsafe { Self::make_inner(hwnd) }?;
        Ok(Touchpad {
            inner: Some(inner),
            com,
        })
    }

    unsafe fn make_inner(hwnd: HWND) -> Result<Inner, String> {
        // Each step's failure names the step.
        fn at<T>(step: &str, r: WinResult<T>) -> Result<T, String> {
            r.map_err(|e| format!("{step}: {}", e.message()))
        }
        unsafe {
            let manager: IDirectManipulationManager = at(
                "the manager",
                CoCreateInstance(&DirectManipulationManager, None, CLSCTX_INPROC_SERVER),
            )?;
            let updates: IDirectManipulationUpdateManager =
                at("the updates", manager.GetUpdateManager())?;
            let viewport: IDirectManipulationViewport =
                at("the viewport", manager.CreateViewport(None, hwnd))?;
            at(
                "the gestures",
                viewport.ActivateConfiguration(
                    DIRECTMANIPULATION_CONFIGURATION_INTERACTION
                        | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_X
                        | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_Y
                        | DIRECTMANIPULATION_CONFIGURATION_RAILS_X
                        | DIRECTMANIPULATION_CONFIGURATION_RAILS_Y
                        | DIRECTMANIPULATION_CONFIGURATION_SCALING,
                ),
            )?;
            at(
                "manual updates",
                viewport.SetViewportOptions(DIRECTMANIPULATION_VIEWPORT_OPTIONS_MANUALUPDATE),
            )?;
            let state = Rc::new(State::default());
            let handler: IDirectManipulationViewportEventHandler = Handler {
                state: state.clone(),
            }
            .into();
            let cookie = at(
                "the handler",
                viewport.AddEventHandler(Some(hwnd), &handler),
            )?;
            let edge = VIEWPORT as i32;
            let rect = RECT {
                left: 0,
                top: 0,
                right: edge,
                bottom: edge,
            };
            at("the viewport's size", viewport.SetViewportRect(&rect))?;
            let content: IDirectManipulationPrimaryContent =
                at("the content", viewport.GetPrimaryContent())?;
            // 0.1 is the least Windows takes; a gesture starts back at 1.
            at("the zoom's bounds", content.SetZoomBoundaries(0.1, 100.0))?;
            let content: IDirectManipulationContent =
                at("the content", viewport.GetPrimaryContent())?;
            let rect = RECT {
                left: -REACH,
                top: -REACH,
                right: REACH + edge,
                bottom: REACH + edge,
            };
            at("the content's size", content.SetContentRect(&rect))?;
            at("activation", manager.Activate(hwnd))?;
            at("enabling", viewport.Enable())?;
            at("the first update", updates.Update(None))?;
            Ok(Inner {
                hwnd,
                manager,
                updates,
                viewport,
                cookie,
                state,
            })
        }
    }

    /// For the window procedure, to hand the viewport its contacts.
    pub(super) fn contacts(&self) -> Option<Contacts> {
        self.inner.as_ref().map(|i| Contacts(i.viewport.clone()))
    }

    /// Whether a gesture is under way. It moves only as [`Self::update`]
    /// is called, so meanwhile the window mustn't wait for messages.
    pub(super) fn busy(&self) -> bool {
        self.inner.as_ref().is_some_and(|i| i.state.running.get())
    }

    /// Steps the gesture to now; what it did since the last call.
    pub(super) fn update(&mut self) -> Vec<Gesture> {
        let Some(i) = &self.inner else {
            return Vec::new();
        };
        let _ = unsafe { i.updates.Update(None) };
        i.state.out.take()
    }
}

impl Drop for Touchpad {
    fn drop(&mut self) {
        // The COM objects go first, then COM.
        drop(self.inner.take());
        if self.com {
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gestures(steps: &[(f32, f32, f32)]) -> Vec<Gesture> {
        let s = State::default();
        s.begin();
        for &(scale, x, y) in steps {
            s.moved(scale, x, y);
        }
        s.out.take()
    }

    #[test]
    fn the_first_update_is_only_the_baseline() {
        assert_eq!(gestures(&[(1.0, 30.0, 40.0)]), []);
        assert_eq!(
            gestures(&[(1.0, 30.0, 40.0), (1.0, 35.0, 38.0)]),
            [Gesture::Pan(5.0, -2.0)]
        );
    }

    #[test]
    fn a_gesture_that_scales_becomes_a_pinch_and_stays_one() {
        let g = gestures(&[
            (1.0, 0.0, 0.0),
            (1.01, 2.0, 0.0), // too little scale yet: a swipe
            (1.1, 9.0, 0.0),
            (1.1, 20.0, 0.0), // moving now is still the pinch
        ]);
        assert_eq!(g[0], Gesture::Pan(2.0, 0.0));
        assert!(matches!(g[1], Gesture::Pinch(f) if (f - 1.1 / 1.01).abs() < 1e-6));
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn nothing_counts_outside_a_gesture() {
        let s = State::default();
        s.moved(1.0, 0.0, 0.0);
        s.moved(2.0, 50.0, 0.0);
        assert!(s.out.take().is_empty());
    }
}
