//! Prints gamepad events as they happen, and rumbles a pad when its bottom
//! face button is pressed. Ctrl-C quits.

use std::time::Duration;

use stage::gamepad::Pads;
use stage::input::{Button, PadEvent};

fn main() {
    stage::log::init();
    let mut pads = Pads::open();
    let mut events = Vec::new();
    println!("watching for pads; Ctrl-C to quit");
    pads.poll(&mut events);
    if events.is_empty() {
        println!("no pads yet");
    }
    loop {
        for event in events.drain(..) {
            println!("{event:?}");
            if let PadEvent::Button {
                slot,
                button: Button::South,
                down: true,
            } = event
            {
                pads.rumble(slot, 0.8, 0.4, 0.25);
            }
        }
        std::thread::sleep(Duration::from_micros(16_667));
        pads.poll(&mut events);
    }
}
