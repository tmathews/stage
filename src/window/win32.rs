//! The Windows backend: a Win32 window, its keyboard and pointer.
//!
//! The window procedure only queues what arrives; [`Platform::pump`] drains
//! the queue into the same state the Wayland backend keeps (size and scale,
//! key presses and releases, the pointer), so the window above reads both
//! alike. The answers Windows wants on the spot — the cursor's shape, the
//! size for a new DPI — come from a small block the procedure shares with
//! the platform.
//!
//! Keys are reported by position, as Linux input codes, so one table maps
//! them to [`Key`](crate::Key)s everywhere. Text comes from `WM_CHAR`, so
//! the user's layout and input methods apply.
//!
//! A precision touchpad's swipes and pinches come through DirectManipulation
//! (see `touchpad.rs`); without it they arrive as wheel turns.
//!
//! Dragging or resizing the window runs Windows' own loop until the mouse
//! is let go, so the app doesn't step or draw meanwhile.

mod touchpad;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Once};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    GlobalFree, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromWindow, ScreenToClient, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, MapVirtualKeyW, ReleaseCapture, SetCapture, MAPVK_VK_TO_VSC_EX, VK_CONTROL, VK_F4,
    VK_MENU, VK_NUMLOCK, VK_PAUSE, VK_PROCESSKEY, VK_SHIFT,
};
use windows_sys::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_REMOVE, RID_INPUT, RIM_TYPEMOUSE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::cursor::Cursor;
use crate::gpu::surface::Display;
pub use crate::input::PointerState;

/// A key press (or repeat), a release, or typed text.
#[derive(Clone, Debug)]
pub struct KeyEvent {
    /// The Linux input event code for the key's position, whatever the
    /// layout; 0 for text with no key of its own.
    pub code: u32,
    /// Text typed (empty for e.g. arrows), control characters removed.
    pub utf8: String,
    pub ctrl: bool,
    pub shift: bool,
}

/// What the window procedure saw, queued for [`Platform::pump`].
#[derive(Clone, Copy, Debug)]
enum Msg {
    Close,
    /// The client area's new size in physical pixels, or minimised.
    Size(u32, u32, bool),
    Dpi(u32),
    Focus(bool),
    Key {
        code: u32,
        down: bool,
    },
    /// One UTF-16 unit of typed text.
    Char(u16),
    /// The pointer, in physical pixels from the client area's corner.
    Move(i32, i32),
    Button(Button, bool),
    /// Wheel travel in notches: right and down are positive.
    Wheel(f64, f64),
    /// Raw mouse motion, for a held pointer.
    Motion(i32, i32),
    /// Lost the mouse capture: buttons let go elsewhere won't be reported.
    CaptureLost,
    SizeMove(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    Left,
    Right,
    Middle,
    /// The thumb buttons: back is 0, forward is 1.
    Extra(u8),
}

/// What the window procedure and the platform share. It lives apart from
/// the platform, so the procedure never touches what the platform is
/// borrowing.
struct Shared {
    msgs: RefCell<Vec<Msg>>,
    /// The cursor to show over the client area; null hides it.
    cursor: Cell<HCURSOR>,
    /// Where touchpad contacts go, when there are touchpad gestures.
    contacts: Option<touchpad::Contacts>,
}

impl Shared {
    fn push(&self, m: Msg) {
        self.msgs.borrow_mut().push(m);
    }
}

/// The window itself, destroyed when the last holder lets go: the platform,
/// and the GPU context, whose swapchain and surface must go first.
pub(crate) struct OwnedWindow(HWND);

// The handle is only a number; `DestroyWindow` from another thread fails
// rather than misbehaving.
unsafe impl Send for OwnedWindow {}
unsafe impl Sync for OwnedWindow {}

impl Drop for OwnedWindow {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

pub struct Platform {
    hwnd: HWND,
    window: Arc<OwnedWindow>,
    /// From `Box::into_raw`, freed in `Drop`; only ever read through `&`.
    shared: *const Shared,

    /// The window hasn't been closed.
    pub running: bool,
    /// Minimised, so drawing is wasted.
    pub suspended: bool,
    /// The window covers its monitor, borderless.
    pub fullscreen: bool,
    /// The client area in logical pixels: physical over the scale.
    pub logical_size: (u32, u32),
    /// Set when the size changes; [`Gfx::settle`](crate::Gfx::settle) clears it.
    pub resized: bool,
    /// The user is dragging the window's edge or title.
    pub resizing: bool,
    /// Set when the DPI changes; [`Gfx::settle`](crate::Gfx::settle) clears it.
    pub scale_changed: bool,
    pub pointer_state: PointerState,
    /// Every key a press reported is released here in time, including when
    /// the window loses the keyboard with it held. Repeats have no release
    /// of their own.
    pub key_releases: Vec<KeyEvent>,
    key_events: Vec<KeyEvent>,
    held: Vec<u32>,
    /// The client area in physical pixels.
    physical: (u32, u32),
    dpi: u32,
    /// The first half of a surrogate pair, awaiting the second.
    high_surrogate: Option<u16>,
    pasted: Option<String>,
    cursor: Cursor,
    cursor_hidden: bool,
    locked: bool,
    /// The window's style and placement before going fullscreen.
    windowed: Option<(isize, WINDOWPLACEMENT)>,
    /// Touchpad gestures, where DirectManipulation is offered.
    touchpad: Option<touchpad::Touchpad>,
}

const CLASS: &str = "StageWindow";
const CF_UNICODETEXT: u32 = 13;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn lo(v: usize) -> u16 {
    (v & 0xffff) as u16
}

fn hi(v: usize) -> u16 {
    ((v >> 16) & 0xffff) as u16
}

fn held(vk: u16) -> bool {
    unsafe { GetKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

/// The Linux input code of a key, from the scancode Windows reports, its
/// extended flag, and its virtual key. The set-1 scancodes Windows uses are
/// the Linux codes for the main block; the extended ones moved.
pub fn evdev_code(scancode: u32, extended: bool, vk: u16) -> Option<u32> {
    // The two that share scancode 0x45, told apart by their virtual keys.
    match vk {
        VK_PAUSE => return Some(119),
        VK_NUMLOCK => return Some(69),
        _ => {}
    }
    if !extended {
        return match scancode {
            0x01..=0x58 => Some(scancode),
            // F13 to F23, and F24.
            0x64..=0x6e => Some(scancode - 0x64 + 183),
            0x76 => Some(194),
            _ => None,
        };
    }
    Some(match scancode {
        0x1c => 96,  // keypad Enter
        0x1d => 97,  // right Ctrl
        0x35 => 98,  // keypad /
        0x37 => 99,  // Print Screen
        0x38 => 100, // right Alt
        0x47 => 102, // Home
        0x48 => 103, // Up
        0x49 => 104, // Page Up
        0x4b => 105, // Left
        0x4d => 106, // Right
        0x4f => 107, // End
        0x50 => 108, // Down
        0x51 => 109, // Page Down
        0x52 => 110, // Insert
        0x53 => 111, // Delete
        0x5b => 125, // left Windows
        0x5c => 126, // right Windows
        0x5d => 127, // Menu
        _ => return None,
    })
}

/// The key a key message is about, as a Linux input code.
fn key_code(wparam: WPARAM, lparam: LPARAM) -> Option<u32> {
    let vk = wparam as u16;
    if vk == VK_PROCESSKEY {
        return None; // the input method has it
    }
    let mut scancode = ((lparam >> 16) & 0xff) as u32;
    let mut extended = (lparam >> 24) & 1 != 0;
    if scancode == 0 {
        let sc = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC_EX) };
        scancode = sc & 0xff;
        extended = sc & 0xff00 == 0xe000;
    }
    evdev_code(scancode, extended, vk)
}

fn cursor_handle(cursor: Cursor) -> HCURSOR {
    use Cursor::*;
    let id = match cursor {
        Default | ContextMenu | Alias | Copy | Cell | ZoomIn | ZoomOut => IDC_ARROW,
        Help => IDC_HELP,
        Pointer => IDC_HAND,
        Progress => IDC_APPSTARTING,
        Wait => IDC_WAIT,
        Crosshair => IDC_CROSS,
        Text | VerticalText => IDC_IBEAM,
        Move | AllScroll | Grab | Grabbing => IDC_SIZEALL,
        NoDrop | NotAllowed => IDC_NO,
        EResize | WResize | EwResize | ColResize => IDC_SIZEWE,
        NResize | SResize | NsResize | RowResize => IDC_SIZENS,
        NeResize | SwResize | NeswResize => IDC_SIZENESW,
        NwResize | SeResize | NwseResize => IDC_SIZENWSE,
    };
    unsafe { LoadCursorW(null_mut(), id) }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let shared = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Shared;
    if shared.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let shared = unsafe { &*shared };
    let point = || {
        (
            (lparam & 0xffff) as i16 as i32,
            ((lparam >> 16) & 0xffff) as i16 as i32,
        )
    };
    match msg {
        WM_CLOSE => {
            shared.push(Msg::Close);
            return 0;
        }
        WM_SIZE => {
            let minimised = wparam as u32 == SIZE_MINIMIZED;
            shared.push(Msg::Size(
                lo(lparam as usize) as u32,
                hi(lparam as usize) as u32,
                minimised,
            ));
        }
        WM_DPICHANGED => {
            // Take the size Windows suggests, so the window keeps its
            // logical size on the new monitor.
            let r = unsafe { &*(lparam as *const RECT) };
            unsafe {
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
            shared.push(Msg::Dpi(lo(wparam) as u32));
            return 0;
        }
        WM_ENTERSIZEMOVE => shared.push(Msg::SizeMove(true)),
        WM_EXITSIZEMOVE => shared.push(Msg::SizeMove(false)),
        WM_SETFOCUS => shared.push(Msg::Focus(true)),
        WM_KILLFOCUS => shared.push(Msg::Focus(false)),
        WM_ERASEBKGND => return 1, // Vulkan draws every pixel
        DM_POINTERHITTEST => {
            if let Some(c) = &shared.contacts {
                c.hit_test(wparam);
            }
        }
        WM_SETCURSOR if lo(lparam as usize) as u32 == HTCLIENT => {
            unsafe { SetCursor(shared.cursor.get()) };
            return 1;
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            if let Some(code) = key_code(wparam, lparam) {
                shared.push(Msg::Key { code, down });
            }
            // Alt+F4 still closes; Alt or F10 alone must not open the
            // window menu, which would stop the app until it closes.
            let is_sys = matches!(msg, WM_SYSKEYDOWN | WM_SYSKEYUP);
            if !is_sys || wparam as u16 == VK_F4 {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            return 0;
        }
        WM_CHAR => {
            shared.push(Msg::Char(wparam as u16));
            return 0;
        }
        WM_SYSCHAR => return 0, // no beep for Alt+key
        WM_SYSCOMMAND if (wparam & 0xfff0) as u32 == SC_KEYMENU && lparam >> 16 <= 0 => {
            return 0;
        }
        WM_MOUSEMOVE => {
            let (x, y) = point();
            shared.push(Msg::Move(x, y));
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
        | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let (button, down) = match msg {
                WM_LBUTTONDOWN => (Button::Left, true),
                WM_LBUTTONUP => (Button::Left, false),
                WM_RBUTTONDOWN => (Button::Right, true),
                WM_RBUTTONUP => (Button::Right, false),
                WM_MBUTTONDOWN => (Button::Middle, true),
                WM_MBUTTONUP => (Button::Middle, false),
                _ => (
                    Button::Extra(if hi(wparam) == 1 { 0 } else { 1 }),
                    msg == WM_XBUTTONDOWN,
                ),
            };
            let (x, y) = point();
            shared.push(Msg::Move(x, y));
            shared.push(Msg::Button(button, down));
            // Hold the mouse while a button is down, so its release comes
            // here even off the window.
            // MK_LBUTTON, MK_RBUTTON, MK_MBUTTON, MK_XBUTTON1, MK_XBUTTON2.
            let any = wparam & (0x01 | 0x02 | 0x10 | 0x20 | 0x40);
            unsafe {
                if down {
                    SetCapture(hwnd);
                } else if any == 0 {
                    ReleaseCapture();
                }
            }
            return if matches!(msg, WM_XBUTTONDOWN | WM_XBUTTONUP) {
                1
            } else {
                0
            };
        }
        WM_CAPTURECHANGED if lparam as HWND != hwnd => shared.push(Msg::CaptureLost),
        WM_MOUSEWHEEL => {
            let notches = hi(wparam) as i16 as f64 / WHEEL_DELTA as f64;
            shared.push(Msg::Wheel(0.0, -notches));
            return 0;
        }
        WM_MOUSEHWHEEL => {
            let notches = hi(wparam) as i16 as f64 / WHEEL_DELTA as f64;
            shared.push(Msg::Wheel(notches, 0.0));
            return 0;
        }
        WM_INPUT => {
            let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
            let mut size = size_of::<RAWINPUT>() as u32;
            let got = unsafe {
                GetRawInputData(
                    lparam as HRAWINPUT,
                    RID_INPUT,
                    (&mut raw as *mut RAWINPUT).cast(),
                    &mut size,
                    size_of::<RAWINPUTHEADER>() as u32,
                )
            };
            if got != u32::MAX && raw.header.dwType == RIM_TYPEMOUSE {
                let m = unsafe { raw.data.mouse };
                // Relative motion only; a tablet's absolute positions
                // aren't motion.
                if m.usFlags & 1 == 0 && (m.lLastX, m.lLastY) != (0, 0) {
                    shared.push(Msg::Motion(m.lLastX, m.lLastY));
                }
            }
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn register_class(hinstance: *mut c_void) -> Result<(), String> {
    static ONCE: Once = Once::new();
    static mut OK: bool = false;
    ONCE.call_once(|| {
        let name = wide(CLASS);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_OWNDC,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: unsafe { LoadIconW(hinstance, 1 as _) },
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: name.as_ptr(),
            hIconSm: null_mut(),
        };
        // The class keeps its name pointer only for the call.
        unsafe { OK = RegisterClassExW(&class) != 0 };
    });
    if unsafe { OK } {
        Ok(())
    } else {
        Err(format!(
            "register window class: {}",
            std::io::Error::last_os_error()
        ))
    }
}

/// What [`init`] made.
pub struct Init {
    pub display: Display,
    pub platform: Box<Platform>,
}

/// Opens a window titled `title`, `logical` pixels inside, at the DPI of
/// the monitor it opens on.
pub fn init(title: &str, logical: (u32, u32)) -> Result<Init, String> {
    unsafe {
        // Pixels as they are, with each monitor's own DPI; refused when the
        // app's manifest already chose, which is fine.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinstance = GetModuleHandleW(null());
        register_class(hinstance)?;
        let style = WS_OVERLAPPEDWINDOW;
        let class = wide(CLASS);
        let title_w = wide(title);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title_w.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        );
        if hwnd.is_null() {
            return Err(format!(
                "create window: {}",
                std::io::Error::last_os_error()
            ));
        }
        let window = Arc::new(OwnedWindow(hwnd));

        // Sized now its monitor, and so its DPI, is known.
        let dpi = GetDpiForWindow(hwnd).max(96);
        let scale = dpi as f64 / 96.0;
        let mut r = RECT {
            left: 0,
            top: 0,
            right: (logical.0 as f64 * scale).round() as i32,
            bottom: (logical.1 as f64 * scale).round() as i32,
        };
        AdjustWindowRectExForDpi(&mut r, style, 0, 0, dpi);
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );

        let touchpad = touchpad::Touchpad::new(hwnd)
            .inspect_err(|e| crate::log_i!("Input", "no touchpad gestures: {e}"))
            .ok();
        let shared = Box::into_raw(Box::new(Shared {
            msgs: RefCell::new(Vec::new()),
            cursor: Cell::new(cursor_handle(Cursor::Default)),
            contacts: touchpad.as_ref().and_then(|t| t.contacts()),
        }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, shared as isize);
        let mut platform = Box::new(Platform {
            hwnd,
            window,
            shared,
            running: true,
            suspended: false,
            fullscreen: false,
            logical_size: logical,
            resized: false,
            resizing: false,
            scale_changed: false,
            pointer_state: PointerState::default(),
            key_releases: Vec::new(),
            key_events: Vec::new(),
            held: Vec::new(),
            physical: (0, 0),
            dpi,
            high_surrogate: None,
            pasted: None,
            cursor: Cursor::Default,
            cursor_hidden: false,
            locked: false,
            windowed: None,
            touchpad,
        });
        ShowWindow(hwnd, SW_SHOWNORMAL);
        platform.read_client_size();
        platform.resized = false;
        platform.pump(Duration::ZERO);
        Ok(Init {
            display: Display {
                hinstance,
                window: Some(platform.window.clone()),
            },
            platform,
        })
    }
}

impl Platform {
    fn shared(&self) -> &Shared {
        unsafe { &*self.shared }
    }

    /// The window's handle.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Screen pixels per logical pixel: the window's DPI over 96.
    pub fn scale(&self) -> f64 {
        self.dpi as f64 / 96.0
    }

    /// The swapchain's size: the client area in physical pixels.
    pub fn physical_extent(&self) -> (u32, u32) {
        (self.physical.0.max(1), self.physical.1.max(1))
    }

    fn set_physical(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 || (w, h) == self.physical {
            return;
        }
        self.physical = (w, h);
        self.update_logical();
        self.resized = true;
    }

    fn update_logical(&mut self) {
        let s = self.scale();
        self.logical_size = (
            ((self.physical.0 as f64 / s).round() as u32).max(1),
            ((self.physical.1 as f64 / s).round() as u32).max(1),
        );
    }

    fn read_client_size(&mut self) {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe { GetClientRect(self.hwnd, &mut r) };
        self.set_physical((r.right - r.left) as u32, (r.bottom - r.top) as u32);
    }

    /// Dispatch the window's messages, waiting up to `wait` for some. False
    /// once the window has been closed.
    pub fn pump(&mut self, wait: Duration) -> bool {
        let wait = match &self.touchpad {
            Some(t) if t.busy() => Duration::ZERO,
            _ => wait,
        };
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            if !wait.is_zero() && PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE) == 0 {
                MsgWaitForMultipleObjectsEx(
                    0,
                    null(),
                    wait.as_millis().min(u32::MAX as u128) as u32,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
            }
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    self.running = false;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let msgs = std::mem::take(&mut *self.shared().msgs.borrow_mut());
        for m in msgs {
            self.apply(m);
        }
        let gestures = self
            .touchpad
            .as_mut()
            .map(|t| t.update())
            .unwrap_or_default();
        for g in gestures {
            self.gesture(g);
        }
        self.running
    }

    /// A touchpad gesture, as the Wayland backend reports one: a swipe is
    /// finger scrolling, in logical pixels, and a pinch its growth.
    fn gesture(&mut self, g: touchpad::Gesture) {
        crate::log_d!("Input", "touchpad {g:?}");
        let s = self.scale();
        let p = &mut self.pointer_state;
        match g {
            touchpad::Gesture::Pan(dx, dy) => {
                // The content follows the fingers; scrolling goes the other
                // way, as a wheel turned down moves the content up.
                p.scroll_dx -= dx as f64 / s;
                p.scroll_dy -= dy as f64 / s;
                p.scroll_finger = true;
            }
            touchpad::Gesture::Pinch(grew) => {
                let grew = grew as f64;
                p.pinch = if p.pinch == 0.0 { grew } else { p.pinch * grew };
            }
        }
    }

    fn apply(&mut self, m: Msg) {
        let p = &mut self.pointer_state;
        match m {
            Msg::Close => self.running = false,
            Msg::Size(w, h, minimised) => {
                self.suspended = minimised;
                if !minimised {
                    self.set_physical(w, h);
                }
            }
            Msg::Dpi(dpi) => {
                if dpi != self.dpi && dpi > 0 {
                    self.dpi = dpi;
                    self.update_logical();
                    self.scale_changed = true;
                }
            }
            Msg::SizeMove(on) => self.resizing = on,
            Msg::Focus(true) => {
                // Windows lets go of a clip when the window loses focus.
                if self.locked {
                    self.clip_to_pointer();
                }
            }
            Msg::Focus(false) => {
                for code in std::mem::take(&mut self.held) {
                    self.key_releases.push(KeyEvent {
                        code,
                        utf8: String::new(),
                        ctrl: false,
                        shift: false,
                    });
                }
            }
            Msg::Key { code, down } => {
                let (ctrl, shift) = (held(VK_CONTROL), held(VK_SHIFT));
                p.ctrl = ctrl;
                p.shift = shift;
                p.alt = held(VK_MENU);
                let ev = KeyEvent {
                    code,
                    utf8: String::new(),
                    ctrl,
                    shift,
                };
                if down {
                    if !self.held.contains(&code) {
                        self.held.push(code);
                    }
                    self.key_events.push(ev);
                } else {
                    // A key Windows reports only as it's let go (Print
                    // Screen) is pressed and released at once.
                    match self.held.iter().position(|&c| c == code) {
                        Some(i) => {
                            self.held.remove(i);
                        }
                        None => self.key_events.push(ev.clone()),
                    }
                    self.key_releases.push(ev);
                }
            }
            Msg::Char(unit) => {
                let text = match (self.high_surrogate.take(), unit) {
                    (_, 0xd800..=0xdbff) => {
                        self.high_surrogate = Some(unit);
                        return;
                    }
                    (Some(high), 0xdc00..=0xdfff) => String::from_utf16_lossy(&[high, unit]),
                    _ => String::from_utf16_lossy(&[unit]),
                };
                let utf8: String = text.chars().filter(|c| !c.is_control()).collect();
                if !utf8.is_empty() {
                    // Not marked with Ctrl: AltGr is Ctrl and Alt on
                    // Windows, and its characters are text.
                    self.key_events.push(KeyEvent {
                        code: 0,
                        utf8,
                        ctrl: false,
                        shift: false,
                    });
                }
            }
            Msg::Move(x, y) => {
                let s = self.dpi as f64 / 96.0;
                p.x = x as f64 / s;
                p.y = y as f64 / s;
            }
            Msg::Button(b, down) => match b {
                Button::Left => {
                    p.is_down = down;
                    if down {
                        p.pressed = true;
                    } else {
                        p.released = true;
                    }
                }
                Button::Middle => {
                    p.middle_down = down;
                    p.middle_pressed |= down;
                }
                Button::Right => {
                    p.right_down = down;
                    p.right_pressed |= down;
                }
                Button::Extra(bit) => {
                    if down {
                        p.extra_down |= 1 << bit;
                    } else {
                        p.extra_down &= !(1 << bit);
                    }
                }
            },
            Msg::CaptureLost => {
                p.is_down = false;
                p.middle_down = false;
                p.right_down = false;
                p.extra_down = 0;
            }
            Msg::Wheel(dx, dy) => {
                // Stage counts ten units a notch, as Wayland does.
                p.scroll_dx += dx * 10.0;
                p.scroll_dy += dy * 10.0;
                p.scroll_finger = false;
            }
            Msg::Motion(dx, dy) => {
                let s = self.dpi as f64 / 96.0;
                p.rel_dx += dx as f64 / s;
                p.rel_dy += dy as f64 / s;
            }
        }
    }

    /// Clear per-iteration edge flags after input has been processed.
    pub fn end_input_frame(&mut self) {
        let p = &mut self.pointer_state;
        p.pressed = false;
        p.released = false;
        p.middle_pressed = false;
        p.right_pressed = false;
        p.scroll_dx = 0.0;
        p.scroll_dy = 0.0;
        p.scroll_finger = false;
        p.rel_dx = 0.0;
        p.rel_dy = 0.0;
        p.pinch = 0.0;
    }

    /// The key presses, repeats and typed text since the last call, in
    /// order.
    pub fn take_key_events(&mut self) -> Vec<KeyEvent> {
        std::mem::take(&mut self.key_events)
    }

    /// Cover the monitor the window is on, borderless. The connector names
    /// a Linux output, and is ignored.
    pub fn set_fullscreen(&mut self, _connector: Option<&str>) {
        if self.windowed.is_some() {
            return;
        }
        unsafe {
            let style = GetWindowLongPtrW(self.hwnd, GWL_STYLE);
            let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
            placement.length = size_of::<WINDOWPLACEMENT>() as u32;
            GetWindowPlacement(self.hwnd, &mut placement);
            let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return;
            }
            let popup = (style & !(WS_OVERLAPPEDWINDOW as isize)) | WS_POPUP as isize;
            SetWindowLongPtrW(self.hwnd, GWL_STYLE, popup);
            let r = info.rcMonitor;
            SetWindowPos(
                self.hwnd,
                HWND_TOP,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
            );
            self.windowed = Some((style, placement));
        }
        self.fullscreen = true;
    }

    /// Give the window back its own size and border.
    pub fn unset_fullscreen(&mut self) {
        let Some((style, placement)) = self.windowed.take() else {
            return;
        };
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWL_STYLE, style);
            SetWindowPlacement(self.hwnd, &placement);
            SetWindowPos(
                self.hwnd,
                null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
            );
        }
        self.fullscreen = false;
    }

    /// Retitle the window.
    pub fn set_title(&self, title: &str) {
        let w = wide(title);
        unsafe { SetWindowTextW(self.hwnd, w.as_ptr()) };
    }

    /// Show `cursor` over the window.
    pub fn set_cursor(&mut self, cursor: Cursor) {
        if cursor != self.cursor {
            self.cursor = cursor;
            self.apply_cursor();
        }
    }

    /// Hide the cursor over the window, or show it again.
    pub fn set_cursor_hidden(&mut self, hidden: bool) {
        if hidden != self.cursor_hidden {
            self.cursor_hidden = hidden;
            self.apply_cursor();
        }
    }

    fn apply_cursor(&self) {
        let handle = if self.cursor_hidden {
            null_mut()
        } else {
            cursor_handle(self.cursor)
        };
        self.shared().cursor.set(handle);
        // Now, if the pointer is over the client area; otherwise when it
        // comes back.
        if self.pointer_inside() {
            unsafe { SetCursor(handle) };
        }
    }

    fn pointer_inside(&self) -> bool {
        unsafe {
            let mut at = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut at) == 0 || WindowFromPoint(at) != self.hwnd {
                return false;
            }
            ScreenToClient(self.hwnd, &mut at);
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(self.hwnd, &mut r);
            at.x >= r.left && at.x < r.right && at.y >= r.top && at.y < r.bottom
        }
    }

    /// Hold the pointer still where it is, reporting its motion as
    /// `rel_dx` and `rel_dy`, or let it go.
    pub fn lock_pointer(&mut self, on: bool) {
        if on == self.locked {
            return;
        }
        let device = RAWINPUTDEVICE {
            usUsagePage: 0x01, // generic desktop
            usUsage: 0x02,     // mouse
            dwFlags: if on { 0 } else { RIDEV_REMOVE },
            hwndTarget: if on { self.hwnd } else { null_mut() },
        };
        let registered =
            unsafe { RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32) };
        if on && registered == 0 {
            crate::log_w!(
                "Input",
                "can't hold the pointer: {}",
                std::io::Error::last_os_error()
            );
            return;
        }
        self.locked = on;
        if on {
            self.clip_to_pointer();
        } else {
            unsafe { ClipCursor(null()) };
        }
    }

    /// Clip the cursor to where it is, inside the window.
    fn clip_to_pointer(&self) {
        unsafe {
            let mut at = POINT { x: 0, y: 0 };
            GetCursorPos(&mut at);
            if !self.pointer_inside() {
                // Off the window: hold it at the window's centre instead.
                let (w, h) = self.physical;
                at = POINT {
                    x: (w / 2) as i32,
                    y: (h / 2) as i32,
                };
                ClientToScreen(self.hwnd, &mut at);
                SetCursorPos(at.x, at.y);
            }
            let r = RECT {
                left: at.x,
                top: at.y,
                right: at.x + 1,
                bottom: at.y + 1,
            };
            ClipCursor(&r);
        }
    }

    /// Whether the pointer is held.
    pub fn pointer_locked(&self) -> bool {
        self.locked
    }

    /// Put `text` on the clipboard.
    pub fn copy(&mut self, text: String) {
        let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
        unsafe {
            if OpenClipboard(self.hwnd) == 0 {
                return;
            }
            EmptyClipboard();
            let mem = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
            if !mem.is_null() {
                let dst = GlobalLock(mem) as *mut u16;
                if !dst.is_null() {
                    std::ptr::copy_nonoverlapping(units.as_ptr(), dst, units.len());
                    GlobalUnlock(mem);
                    if SetClipboardData(CF_UNICODETEXT, mem as HANDLE).is_null() {
                        GlobalFree(mem);
                    }
                } else {
                    GlobalFree(mem);
                }
            }
            CloseClipboard();
        }
    }

    /// Read the clipboard's text, for [`take_pasted`](Self::take_pasted).
    pub fn paste(&mut self) {
        unsafe {
            if OpenClipboard(self.hwnd) == 0 {
                return;
            }
            let mem = GetClipboardData(CF_UNICODETEXT);
            if !mem.is_null() {
                let src = GlobalLock(mem as _) as *const u16;
                if !src.is_null() {
                    let mut len = 0;
                    while *src.add(len) != 0 {
                        len += 1;
                    }
                    let text = String::from_utf16_lossy(std::slice::from_raw_parts(src, len));
                    GlobalUnlock(mem as _);
                    self.pasted = Some(text);
                }
            }
            CloseClipboard();
        }
    }

    /// The text a [`paste`](Self::paste) read, once.
    pub fn take_pasted(&mut self) -> Option<String> {
        self.pasted.take()
    }

    /// Pads come from XInput, never the window.
    pub fn has_compositor_pads(&self) -> bool {
        false
    }

    pub fn release_compositor_pads(&mut self) {}

    pub fn take_pad_events(&mut self, _out: &mut Vec<crate::input::PadEvent>) {}

    pub fn pad_rumble(&mut self, _slot: usize, _strong: f32, _weak: f32, _seconds: f32) {}

    pub fn pad_motion(&mut self, _slot: usize, _on: bool) {}
}

impl crate::gpu::SurfaceState for Platform {
    fn surface_ptr(&self) -> *mut c_void {
        self.hwnd
    }

    fn physical_extent(&self) -> (u32, u32) {
        Platform::physical_extent(self)
    }

    fn take_resized(&mut self) -> bool {
        std::mem::take(&mut self.resized)
    }

    fn take_scale_changed(&mut self) -> bool {
        std::mem::take(&mut self.scale_changed)
    }

    fn resizing(&self) -> bool {
        self.resizing
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        unsafe {
            if self.locked {
                ClipCursor(null());
            }
            // The window may outlive this (the GPU context holds it too):
            // stop its procedure reaching what is freed here, and hide it.
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            ShowWindow(self.hwnd, SW_HIDE);
            drop(Box::from_raw(self.shared as *mut Shared));
        }
        // After the procedure's copy of its viewport, and while the window
        // is still there to let go of.
        drop(self.touchpad.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Key;

    fn key(scancode: u32, extended: bool) -> Option<Key> {
        evdev_code(scancode, extended, 0).and_then(Key::from_evdev)
    }

    #[test]
    fn the_main_block_is_the_linux_codes() {
        assert_eq!(key(0x11, false), Some(Key::W));
        assert_eq!(key(0x1e, false), Some(Key::A));
        assert_eq!(key(0x01, false), Some(Key::Escape));
        assert_eq!(key(0x39, false), Some(Key::Space));
        assert_eq!(key(0x57, false), Some(Key::F11));
    }

    #[test]
    fn extended_keys_move() {
        assert_eq!(key(0x4b, true), Some(Key::Left));
        assert_eq!(key(0x4d, true), Some(Key::Right));
        assert_eq!(key(0x48, true), Some(Key::Up));
        assert_eq!(key(0x50, true), Some(Key::Down));
        // Without the flag, the same scancodes are the keypad's.
        assert_ne!(key(0x4b, false), Some(Key::Left));
    }

    #[test]
    fn pause_and_num_lock_are_told_apart_by_their_virtual_keys() {
        assert_eq!(evdev_code(0x45, false, VK_PAUSE), Some(119));
        assert_eq!(evdev_code(0x45, true, VK_NUMLOCK), Some(69));
    }
}
