//! Copy and paste of text (`wl_data_device`).
//!
//! On Wayland the clipboard holds no data, only an offer from whichever app
//! copied last. Copying makes this app that offer: it keeps the text and
//! writes it down a pipe each time another app asks. Pasting asks the
//! current offer for text down a pipe, which the other app fills when it
//! gets round to it, so the text arrives a little later rather than at once.
//!
//! The pipe is read on a thread of its own. When this app pastes what it
//! copied itself, the main thread is the one that must write the text, and
//! it could not do that while waiting to read it.

use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Mutex;

use wayland_client::protocol::{
    wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source,
};
use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};

use super::Platform;

pub(super) type Manager = wl_data_device_manager::WlDataDeviceManager;
pub(super) type Device = wl_data_device::WlDataDevice;
type Offer = wl_data_offer::WlDataOffer;
type Source = wl_data_source::WlDataSource;

/// The names text goes by, the one asked for first.
const TEXT_TYPES: &[&str] = &[
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];

#[derive(Default)]
pub(super) struct Clipboard {
    pub manager: Option<Manager>,
    pub device: Option<Device>,
    /// What's on the clipboard, offered by whichever app copied last.
    selection: Option<Offer>,
    /// What this app copied, while it's still on the clipboard.
    copied: Option<(Source, String)>,
    /// Pastes on their way, each read on its own thread.
    pasting: Vec<Receiver<String>>,
}

impl Clipboard {
    /// The clipboard on `manager` for the seat's `device`.
    pub fn new(manager: Option<Manager>, device: Option<Device>) -> Clipboard {
        Clipboard {
            manager,
            device,
            ..Default::default()
        }
    }
}

impl Platform {
    /// Put `text` on the clipboard. It needs the serial of a recent key or
    /// button press, as the desktop only lets an app copy when asked to.
    pub fn copy(&mut self, text: String) {
        let (Some(manager), Some(device), Some(serial)) = (
            &self.clipboard.manager,
            &self.clipboard.device,
            self.input_serial,
        ) else {
            return;
        };
        let source = manager.create_data_source(&self.qh, ());
        for t in TEXT_TYPES {
            source.offer(t.to_string());
        }
        device.set_selection(Some(&source), serial);
        if let Some((old, _)) = self.clipboard.copied.replace((source, text)) {
            old.destroy();
        }
    }

    /// Ask for the clipboard's text. It arrives later, from
    /// [`Platform::take_pasted`]; nothing does when the clipboard holds no
    /// text.
    pub fn paste(&mut self) {
        let Some(offer) = &self.clipboard.selection else {
            return;
        };
        let offered = offer
            .data::<Mutex<Vec<String>>>()
            .map(|m| m.lock().map(|v| v.clone()).unwrap_or_default())
            .unwrap_or_default();
        let Some(mime) = TEXT_TYPES.iter().find(|t| offered.iter().any(|o| o == *t)) else {
            return;
        };
        let mut fds = [0; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return;
        }
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        // The request carries a copy of the write end; this one closes, so
        // the read ends when the other app closes its copy.
        offer.receive(mime.to_string(), write.as_fd());
        drop(write);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = std::fs::File::from(read).read_to_end(&mut bytes);
            let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        self.clipboard.pasting.push(rx);
    }

    /// Text a paste has brought, once it has.
    pub fn take_pasted(&mut self) -> Option<String> {
        let mut got = None;
        self.clipboard.pasting.retain(|rx| match rx.try_recv() {
            Ok(text) => {
                got.get_or_insert(text);
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => false,
        });
        got
    }
}

impl Dispatch<Device, ()> for Platform {
    fn event(
        state: &mut Self,
        _: &Device,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Selection { id } => {
                if let Some(old) = std::mem::replace(&mut state.clipboard.selection, id) {
                    old.destroy();
                }
            }
            // Things dragged in from other apps aren't taken.
            wl_data_device::Event::Enter {
                id: Some(offer), ..
            } => offer.destroy(),
            _ => {}
        }
    }

    event_created_child!(Platform, Device, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (Offer, Mutex::new(Vec::<String>::new())),
    ]);
}

impl Dispatch<Offer, Mutex<Vec<String>>> for Platform {
    fn event(
        _: &mut Self,
        _: &Offer,
        event: wl_data_offer::Event,
        offered: &Mutex<Vec<String>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            if let Ok(mut v) = offered.lock() {
                v.push(mime_type);
            }
        }
    }
}

impl Dispatch<Source, ()> for Platform {
    fn event(
        state: &mut Self,
        source: &Source,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { fd, .. } => {
                if let Some((_, text)) = &state.clipboard.copied {
                    let _ = std::fs::File::from(fd).write_all(text.as_bytes());
                }
            }
            // Another app copied since: this text is off the clipboard.
            wl_data_source::Event::Cancelled => {
                if state
                    .clipboard
                    .copied
                    .as_ref()
                    .is_some_and(|(s, _)| s.id() == source.id())
                {
                    state.clipboard.copied = None;
                }
                source.destroy();
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(Platform: ignore Manager);
