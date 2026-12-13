//! Sound effects and looping music through rodio (WAV and Ogg Vorbis), on a
//! thread of its own: opening the output device is a server round trip that
//! has no place on the frame path.

use std::io::Cursor;
use std::sync::mpsc;
use std::sync::Arc;

use rodio::Source;

enum Msg {
    Sound(Arc<[u8]>),
    Music(Arc<[u8]>),
    StopMusic,
}

pub struct Audio {
    tx: mpsc::Sender<Msg>,
    /// The music playing, so asking for it again doesn't restart it (an app
    /// that restarts asks again).
    playing: Option<String>,
}

impl Audio {
    /// `volume` scales everything played: 1.0 as mastered.
    pub fn new(volume: f32) -> Audio {
        let (tx, rx) = mpsc::channel::<Msg>();
        std::thread::spawn(move || {
            let mut sink: Option<rodio::MixerDeviceSink> = None;
            let mut music: Option<rodio::Player> = None;
            for msg in rx {
                if sink.is_none() {
                    sink = match rodio::DeviceSinkBuilder::from_default_device()
                        .and_then(|b| b.open_stream())
                    {
                        Ok(s) => Some(s),
                        Err(e) => {
                            crate::log_w!("Audio", "no output: {e}");
                            continue;
                        }
                    };
                }
                let Some(out) = &sink else { continue };
                match msg {
                    Msg::Sound(bytes) => match rodio::Decoder::new(Cursor::new(bytes)) {
                        Ok(decoded) => out.mixer().add(decoded.amplify(volume)),
                        Err(e) => crate::log_w!("Audio", "decode: {e}"),
                    },
                    Msg::Music(bytes) => {
                        if let Some(old) = music.take() {
                            old.stop();
                        }
                        match rodio::Decoder::new(Cursor::new(bytes)) {
                            Ok(decoded) => {
                                let player = rodio::Player::connect_new(out.mixer());
                                player.append(decoded.amplify(volume).repeat_infinite());
                                music = Some(player);
                            }
                            Err(e) => crate::log_w!("Audio", "decode: {e}"),
                        }
                    }
                    Msg::StopMusic => {
                        if let Some(old) = music.take() {
                            old.stop();
                        }
                    }
                }
            }
        });
        Audio { tx, playing: None }
    }

    pub fn sound(&mut self, _name: &str, bytes: Arc<[u8]>) {
        let _ = self.tx.send(Msg::Sound(bytes));
    }

    pub fn music(&mut self, name: &str, bytes: Arc<[u8]>) {
        if self.playing.as_deref() == Some(name) {
            return;
        }
        self.playing = Some(name.to_string());
        let _ = self.tx.send(Msg::Music(bytes));
    }

    pub fn stop_music(&mut self) {
        self.playing = None;
        let _ = self.tx.send(Msg::StopMusic);
    }
}
