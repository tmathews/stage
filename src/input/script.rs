//! Input from a text file instead of a player, for automated runs.
//!
//! Scripted events go through the same path as a player's, so a script
//! tests the game as played. Each line starts with the frame it happens on:
//!
//! ```text
//! # Walk right for half a second, jump, then take a picture.
//! 0   key Right down
//! 30  key Right up
//! 31  pad 0 connect playstation
//! 32  pad 0 South down
//! 33  pad 0 South up
//! 34  pad 0 axis LeftX -1
//! 35  pad 0 gyro 0 1.5 0
//! 36  pad 0 accel 0 9.8 0
//! 40  mouse 120 80
//! 41  click Left down
//! 42  text hello
//! 60  shot out/jump.png
//! 61  quit
//! ```

use std::path::PathBuf;

use super::device::{InputEvent, MouseButton};
use super::keys::Key;
use super::pad::{Axis, Button, Family, PadEvent, MAX_PADS};

/// One thing a script does.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Input(InputEvent),
    /// Save the frame as a PNG once it's drawn.
    Shot(PathBuf),
    Quit,
}

/// A parsed script, played back frame by frame.
#[derive(Clone, Debug, Default)]
pub struct Script {
    /// By frame, in file order within a frame.
    steps: Vec<(u64, Step)>,
    next: usize,
}

impl Script {
    pub fn parse(text: &str) -> Result<Script, String> {
        let mut steps = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let bad = || format!("script line {}: can't read '{line}'", i + 1);
            let mut words = line.split_whitespace();
            let frame: u64 = words.next().and_then(|w| w.parse().ok()).ok_or_else(bad)?;
            let rest: Vec<&str> = words.collect();
            let down = |w: &str| match w {
                "down" => Ok(true),
                "up" => Ok(false),
                _ => Err(bad()),
            };
            let slot = |w: &str| {
                w.parse::<usize>()
                    .ok()
                    .filter(|s| *s < MAX_PADS)
                    .ok_or_else(bad)
            };
            let num = |w: &str| w.parse::<f32>().map_err(|_| bad());
            let step = match rest.as_slice() {
                ["key", k, d] => Step::Input(InputEvent::Key {
                    key: Key::from_name(k).ok_or_else(bad)?,
                    down: down(d)?,
                }),
                ["text", ..] => {
                    // The text runs to the end of the line, spaces and all.
                    let at = line.find("text").unwrap_or(0) + 4;
                    Step::Input(InputEvent::Text(line[at..].trim_start().to_string()))
                }
                ["mouse", x, y] => Step::Input(InputEvent::MouseMove {
                    x: num(x)?,
                    y: num(y)?,
                }),
                ["paste", ..] => {
                    // Like text, to the end of the line.
                    let at = line.find("paste").unwrap_or(0) + 5;
                    Step::Input(InputEvent::Paste(line[at..].trim_start().to_string()))
                }
                ["scroll", dx, dy] => Step::Input(InputEvent::Scroll {
                    dx: num(dx)?,
                    dy: num(dy)?,
                }),
                ["swipe", dx, dy] => Step::Input(InputEvent::Swipe {
                    dx: num(dx)?,
                    dy: num(dy)?,
                }),
                ["pinch", scale] => Step::Input(InputEvent::Pinch { scale: num(scale)? }),
                ["click", b, d] => Step::Input(InputEvent::MouseButton {
                    button: MouseButton::from_name(b).ok_or_else(bad)?,
                    down: down(d)?,
                }),
                ["pad", s, "connect", more @ ..] => {
                    // Either word may come, in this order: a family, then
                    // "motion" for a pad with sensors.
                    let motion = more.last() == Some(&"motion");
                    let family = &more[..more.len() - motion as usize];
                    if family.len() > 1 {
                        return Err(bad());
                    }
                    let family = match family.first().map(|f| f.to_ascii_lowercase()) {
                        None => Family::Xbox,
                        Some(f) => [
                            Family::Xbox,
                            Family::PlayStation,
                            Family::Nintendo,
                            Family::SteamDeck,
                        ]
                        .into_iter()
                        .find(|x| x.name() == f)
                        .ok_or_else(bad)?,
                    };
                    Step::Input(InputEvent::Pad(PadEvent::Connected {
                        slot: slot(s)?,
                        name: "Scripted pad".into(),
                        family,
                        motion,
                    }))
                }
                ["pad", s, "disconnect"] => {
                    Step::Input(InputEvent::Pad(PadEvent::Disconnected { slot: slot(s)? }))
                }
                ["pad", s, "axis", a, v] => Step::Input(InputEvent::Pad(PadEvent::Axis {
                    slot: slot(s)?,
                    axis: Axis::from_name(a).ok_or_else(bad)?,
                    value: num(v)?.clamp(-1.0, 1.0),
                })),
                ["pad", s, "accel", x, y, z] => Step::Input(InputEvent::Pad(PadEvent::Accel {
                    slot: slot(s)?,
                    value: [num(x)?, num(y)?, num(z)?],
                })),
                // A reading held for one frame of a scripted run.
                ["pad", s, "gyro", x, y, z] => Step::Input(InputEvent::Pad(PadEvent::Gyro {
                    slot: slot(s)?,
                    value: [num(x)?, num(y)?, num(z)?],
                    seconds: 1.0 / 60.0,
                })),
                ["pad", s, b, d] => Step::Input(InputEvent::Pad(PadEvent::Button {
                    slot: slot(s)?,
                    button: Button::from_name(b).ok_or_else(bad)?,
                    down: down(d)?,
                })),
                ["shot", path] => Step::Shot(PathBuf::from(path)),
                ["quit"] => Step::Quit,
                _ => return Err(bad()),
            };
            steps.push((frame, step));
        }
        // Stable, so a frame's steps keep their file order.
        steps.sort_by_key(|(f, _)| *f);
        Ok(Script { steps, next: 0 })
    }

    /// The steps due by `frame` that haven't run yet.
    pub fn due(&mut self, frame: u64) -> &[(u64, Step)] {
        let start = self.next;
        while self.next < self.steps.len() && self.steps[self.next].0 <= frame {
            self.next += 1;
        }
        &self.steps[start..self.next]
    }

    pub fn finished(&self) -> bool {
        self.next >= self.steps.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paste_keeps_its_spaces() {
        let mut s = Script::parse("1 paste  two words\n").unwrap();
        assert_eq!(
            s.due(1)[0].1,
            Step::Input(InputEvent::Paste("two words".into()))
        );
    }

    #[test]
    fn touchpad_gestures_play() {
        let mut s = Script::parse("1 swipe 4 -8\n1 pinch 1.25\n").unwrap();
        let due: Vec<Step> = s.due(1).iter().map(|(_, step)| step.clone()).collect();
        assert_eq!(
            due,
            [
                Step::Input(InputEvent::Swipe { dx: 4.0, dy: -8.0 }),
                Step::Input(InputEvent::Pinch { scale: 1.25 }),
            ]
        );
    }

    #[test]
    fn a_scroll_turns_the_wheel() {
        let mut s = Script::parse("3 scroll 0 -2.5\n").unwrap();
        assert_eq!(
            s.due(3)[0].1,
            Step::Input(InputEvent::Scroll { dx: 0.0, dy: -2.5 })
        );
    }

    #[test]
    fn parses_and_plays_in_order() {
        let mut s = Script::parse(
            "# hi\n5 key Space down\n0 pad 1 connect nintendo motion\n5 text a b\n9 shot x.png\n9 quit\n",
        )
        .unwrap();
        let first: Vec<_> = s.due(0).to_vec();
        assert_eq!(first.len(), 1);
        assert!(matches!(
            first[0].1,
            Step::Input(InputEvent::Pad(PadEvent::Connected {
                slot: 1,
                family: Family::Nintendo,
                motion: true,
                ..
            }))
        ));
        assert!(s.due(4).is_empty());
        let five: Vec<_> = s.due(5).to_vec();
        assert_eq!(five[1].1, Step::Input(InputEvent::Text("a b".into())));
        assert_eq!(s.due(100).len(), 2);
        assert!(s.finished());
    }

    #[test]
    fn motion_and_extra_buttons() {
        let mut s = Script::parse(
            "0 pad 0 connect motion\n0 pad 0 gyro 0 3 0\n0 pad 0 accel 0 9.8 0\n0 pad 0 Paddle2 down",
        )
        .unwrap();
        let steps: Vec<_> = s.due(0).iter().map(|s| s.1.clone()).collect();
        assert!(matches!(
            steps[0],
            Step::Input(InputEvent::Pad(PadEvent::Connected {
                family: Family::Xbox,
                motion: true,
                ..
            }))
        ));
        assert!(matches!(
            steps[1],
            Step::Input(InputEvent::Pad(PadEvent::Gyro {
                value: [0.0, 3.0, 0.0],
                ..
            }))
        ));
        assert!(matches!(
            steps[3],
            Step::Input(InputEvent::Pad(PadEvent::Button {
                button: Button::Paddle2,
                down: true,
                ..
            }))
        ));
    }

    #[test]
    fn errors_name_the_line() {
        let e = Script::parse("0 key Space down\n1 key Nope down").unwrap_err();
        assert!(e.contains("line 2"), "{e}");
    }
}
