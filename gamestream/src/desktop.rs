//! Linux playback for an explicitly selected GameStream desktop endpoint.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::net::IpAddr;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use openh264::{decoder::Decoder, formats::YUVSource};

use windowcast_protocol::PointerButton;

use crate::client::{GameStreamClient, Host, HTTP_PORT};
use crate::crypto::Credentials;
use crate::input::Input;
use crate::session::{Stream, StreamRequest};

pub struct Picture {
    pub size: [usize; 2],
    pub rgb: Vec<u8>,
}

pub struct Desktop {
    stream: Stream,
    decoder: Decoder,
    audio: Option<Child>,
    muted: Arc<AtomicBool>,
    keys: HashSet<u32>,
    buttons: HashSet<PointerButton>,
    audio_error: Arc<Mutex<Option<String>>>,
}

/// A desktop target proved against the pinned TLS endpoint.
pub struct PreparedDesktop {
    client: GameStreamClient,
    host: Host,
    app: u32,
}

impl PreparedDesktop {
    pub fn verify(
        data: &Path,
        address: IpAddr,
        allow_pairing: bool,
        show_pin: impl FnOnce(&str),
    ) -> Result<Self, String> {
        let data = data.join("gamestream");
        let credentials =
            Credentials::load_or_generate(&data, "windowcast").map_err(|e| e.to_string())?;
        let client = GameStreamClient::new(credentials);
        let pin_path = data.join(format!(
            "host-{}.der",
            address.to_string().replace(':', "_")
        ));
        let cert = match fs::read(&pin_path) {
            Ok(cert) => Some(cert),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        let mut host = Host {
            address: address.to_string(),
            http_port: HTTP_PORT,
            https_port: 47984,
            cert,
        };
        host.https_port = client
            .server_info(&host)
            .map_err(|e| e.to_string())?
            .https_port;
        if host.cert.is_none() {
            if !allow_pairing {
                return Err(
                    "GameStream endpoint is unpaired. Pair explicitly before opening Desktop."
                        .into(),
                );
            }
            let pin = crate::pairing::new_pin();
            show_pin(&pin);
            host = client
                .pair(&host, &pin, "windowcast")
                .map_err(|e| e.to_string())?;
            if let Some(cert) = &host.cert {
                fs::write(pin_path, cert).map_err(|e| e.to_string())?;
            }
        }
        let apps = client.apps(&host).map_err(|e| e.to_string())?;
        let mut desktops = apps
            .iter()
            .filter(|app| app.title.trim().eq_ignore_ascii_case("Desktop"));
        let app = desktops
            .next()
            .ok_or("This host does not publish a Desktop entry.")?
            .id;
        if desktops.next().is_some() {
            return Err("This host publishes more than one Desktop entry.".into());
        }
        let prepared = Self { client, host, app };
        prepared.verify_video()?;
        Ok(prepared)
    }

    /// The installed decoder and GameStream receiver currently support H.264.
    pub fn verify_video(&self) -> Result<(), String> {
        let info = self
            .client
            .trusted_server_info(&self.host)
            .map_err(|e| e.to_string())?;
        if info.codec_modes & 1 == 0 {
            return Err(
                "The host and installed GameStream viewer have no common video codec.".into(),
            );
        }
        if info.current_game != 0 && info.current_game != self.app {
            return Err("Another application is active on this host.".into());
        }
        Ok(())
    }

    pub fn audio_available() -> bool {
        std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|directory| {
                use std::os::unix::fs::PermissionsExt;
                fs::metadata(directory.join("pw-cat"))
                    .is_ok_and(|entry| entry.is_file() && entry.permissions().mode() & 0o111 != 0)
            })
        })
    }

    pub fn open(&self, play_audio: bool) -> Result<Desktop, String> {
        let decoder = Decoder::new().map_err(|e| e.to_string())?;
        let request = StreamRequest {
            encrypt_video: true,
            ..StreamRequest::default()
        };
        let mut stream = self
            .client
            .stream_desktop(&self.host, self.app, &request)
            .map_err(|e| e.to_string())?;
        let audio_error = Arc::new(Mutex::new(None));
        let muted = Arc::new(AtomicBool::new(false));
        let (_, empty) = mpsc::channel();
        let packets = std::mem::replace(&mut stream.audio, empty);
        let audio = if play_audio {
            Some(
                start_audio(packets, Arc::clone(&audio_error), Arc::clone(&muted))
                    .map_err(|error| format!("Could not start PipeWire playback: {error}"))?,
            )
        } else {
            thread::spawn(move || for _ in packets {});
            None
        };
        Ok(Desktop {
            stream,
            decoder,
            audio,
            audio_error,
            muted,
            keys: HashSet::new(),
            buttons: HashSet::new(),
        })
    }
}

impl Desktop {
    pub fn next_picture(&mut self) -> Result<Option<Picture>, openh264::Error> {
        let Ok(frame) = self.stream.frames.try_recv() else {
            return Ok(None);
        };
        let Some(frame) = self.decoder.decode(&frame.data)? else {
            return Ok(None);
        };
        let (width, height) = frame.dimensions();
        let mut rgb = vec![0; width * height * 3];
        frame.write_rgb8(&mut rgb);
        Ok(Some(Picture {
            size: [width, height],
            rgb,
        }))
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn audio_error(&self) -> Option<String> {
        self.audio_error.lock().expect("audio status").clone()
    }

    pub fn ended(&self) -> bool {
        self.stream.ended.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn input(&mut self, event: &Input) {
        match *event {
            Input::Key {
                keycode,
                pressed: true,
            } => {
                self.keys.insert(keycode);
            }
            Input::Key {
                keycode,
                pressed: false,
            } if !self.keys.remove(&keycode) => return,
            Input::Button {
                button,
                pressed: true,
            } => {
                self.buttons.insert(button);
            }
            Input::Button {
                button,
                pressed: false,
            } if !self.buttons.remove(&button) => return,
            _ => {}
        }
        self.stream.input(event);
    }

    pub fn release_input(&mut self) {
        for keycode in self.keys.drain() {
            self.stream.input(&Input::Key {
                keycode,
                pressed: false,
            });
        }
        for button in self.buttons.drain() {
            self.stream.input(&Input::Button {
                button,
                pressed: false,
            });
        }
    }

    pub fn disconnect(&mut self) {
        self.release_input();
        self.stream.stop();
        if let Some(mut child) = self.audio.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.disconnect();
    }
}

fn start_audio(
    packets: mpsc::Receiver<Vec<u8>>,
    error: Arc<Mutex<Option<String>>>,
    muted: Arc<AtomicBool>,
) -> io::Result<Child> {
    let mut decoder =
        opus::Decoder::new(48_000, opus::Channels::Stereo).map_err(io::Error::other)?;
    let mut child = Command::new("pw-cat")
        .args([
            "--playback",
            "--rate",
            "48000",
            "--channels",
            "2",
            "--format",
            "s16",
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let result = thread::Builder::new()
        .name("desktop audio".into())
        .spawn(move || {
            let mut samples = [0i16; 5760 * 2];
            let mut bytes = [0u8; 5760 * 4];
            for packet in packets {
                let Ok(count) = decoder.decode(&packet, &mut samples, false) else {
                    continue;
                };
                if muted.load(Ordering::Relaxed) {
                    bytes[..count * 4].fill(0);
                } else {
                    for (out, sample) in bytes.chunks_exact_mut(2).zip(&samples[..count * 2]) {
                        out.copy_from_slice(&sample.to_ne_bytes());
                    }
                }
                if let Err(failure) = stdin.write_all(&bytes[..count * 4]) {
                    *error.lock().expect("audio status") = Some(failure.to_string());
                    break;
                }
            }
        });
    if let Err(error) = result {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(child)
}
