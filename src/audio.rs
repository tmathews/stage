//! Sound effects and looping music through rodio (WAV and Ogg Vorbis), on a
//! thread of its own: opening the output device is a server round trip that
//! has no place on the frame path.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;

use rodio::Source;

enum Msg {
    Sound(Arc<[u8]>),
    Music(Arc<[u8]>),
    StopMusic,
}

pub struct Audio {
    dir: PathBuf,
    tx: mpsc::Sender<Msg>,
    /// File contents by name, so each sound is read from disk once.
    cache: HashMap<String, Arc<[u8]>>,
    /// The music playing, so asking for it again doesn't restart it (an app
    /// that restarts asks again).
    playing: Option<String>,
}

impl Audio {
    /// `volume` scales everything played: 1.0 as mastered.
    pub fn new(dir: PathBuf, volume: f32) -> Audio {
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
        Audio {
            dir,
            tx,
            cache: HashMap::new(),
            playing: None,
        }
    }

    fn bytes(&mut self, name: &str) -> Result<Arc<[u8]>, String> {
        if let Some(bytes) = self.cache.get(name) {
            return Ok(bytes.clone());
        }
        let path = self.dir.join(name);
        let bytes: Arc<[u8]> = std::fs::read(&path)
            .map_err(|e| format!("can't read {}: {e}", path.display()))?
            .into();
        self.cache.insert(name.to_string(), bytes.clone());
        Ok(bytes)
    }

    pub fn sound(&mut self, name: &str) -> Result<(), String> {
        let bytes = self.bytes(name)?;
        let _ = self.tx.send(Msg::Sound(bytes));
        Ok(())
    }

    pub fn music(&mut self, name: &str) -> Result<(), String> {
        if self.playing.as_deref() == Some(name) {
            return Ok(());
        }
        let bytes = self.bytes(name)?;
        self.playing = Some(name.to_string());
        let _ = self.tx.send(Msg::Music(bytes));
        Ok(())
    }

    pub fn stop_music(&mut self) {
        self.playing = None;
        let _ = self.tx.send(Msg::StopMusic);
    }
}
