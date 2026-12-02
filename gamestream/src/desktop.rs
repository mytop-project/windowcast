//! Linux playback for an explicitly selected GameStream desktop endpoint.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::net::{IpAddr, ToSocketAddrs};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use openh264::{decoder::Decoder, formats::YUVSource};
use sha2::{Digest, Sha256};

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
    audio: Option<PlaybackChild>,
    muted: Arc<AtomicBool>,
    keys: HashSet<u32>,
    buttons: HashSet<PointerButton>,
    audio_error: Arc<Mutex<Option<String>>>,
    audio_received: Arc<AtomicBool>,
}

/// A desktop target proved against the pinned TLS endpoint.
pub struct PreparedDesktop {
    client: Arc<GameStreamClient>,
    host: Host,
    target: String,
    app: u32,
}

impl PreparedDesktop {
    pub fn verify(
        data: &Path,
        endpoint: &str,
        allow_pairing: bool,
        show_pin: impl FnOnce(&str),
    ) -> Result<Self, String> {
        let (target, pin_name) = desktop_endpoint(endpoint)?;
        let data = data.join("gamestream");
        let credentials =
            Credentials::load_or_generate(&data, "windowcast").map_err(|e| e.to_string())?;
        let client = Arc::new(GameStreamClient::new(credentials));
        let pin_path = data.join(pin_name);
        let cert = match fs::read(&pin_path) {
            Ok(cert) => Some(cert),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        if let Some(cert) = cert {
            let (host, app) = find_pinned_desktop(&client, &target, &cert, None)?;
            return Ok(Self {
                client,
                host,
                target,
                app,
            });
        }
        if !allow_pairing {
            return Err(
                "GameStream endpoint is unpaired. Pair explicitly before opening Desktop.".into(),
            );
        }
        let address = endpoint_addresses(&target)?[0];
        let host = Host {
            address: address.to_string(),
            http_port: HTTP_PORT,
            https_port: 47984,
            cert: None,
        };
        // One PIN belongs to one endpoint. Only saved pins may be tried
        // against more than one DNS address.
        client
            .server_info(&host)
            .map_err(|error| error.to_string())?;
        let pin = crate::pairing::new_pin();
        show_pin(&pin);
        let host = client
            .pair(&host, &pin, "windowcast")
            .map_err(|error| error.to_string())?;
        let app = desktop_entry(&client, &host)?;
        verify_desktop_video(&client, &host, app)?;
        let cert = host
            .cert
            .as_ref()
            .ok_or("The paired host supplied no certificate.")?;
        save_pin(&pin_path, cert).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                "Another viewer saved a pairing for this host. Reopen Desktop to verify the saved identity.".into()
            } else {
                format!("Could not save the host identity: {error}")
            }
        })?;
        Ok(Self {
            client,
            host,
            target,
            app,
        })
    }

    /// Re-resolves a named endpoint and rechecks the original certificate
    /// and Desktop entry before the caller detaches the old session.
    pub fn verify_target(&mut self) -> Result<(), String> {
        let cert = self.host.cert.as_deref().ok_or("The host is unpaired.")?;
        let (host, _) = find_pinned_desktop(&self.client, &self.target, cert, Some(self.app))?;
        self.host = host;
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

    /// Prepare local decoding and playback before interrupting an existing session.
    pub fn prepare_open(
        &self,
        play_audio: bool,
    ) -> Result<impl FnOnce() -> Result<Desktop, String> + Send + 'static, String> {
        let decoder = Decoder::new().map_err(|error| error.to_string())?;
        let playback = play_audio
            .then(PreparedPlayback::new)
            .transpose()
            .map_err(|error| format!("Could not start PipeWire playback: {error}"))?;
        let client = Arc::clone(&self.client);
        let host = self.host.clone();
        let app = self.app;
        Ok(move || Self::open_stream(&client, &host, app, decoder, playback))
    }

    fn open_stream(
        client: &GameStreamClient,
        host: &Host,
        app: u32,
        decoder: Decoder,
        playback: Option<PreparedPlayback>,
    ) -> Result<Desktop, String> {
        let request = StreamRequest {
            encrypt_video: true,
            ..StreamRequest::default()
        };
        let mut stream = client
            .stream_desktop(host, app, &request)
            .map_err(|e| e.to_string())?;
        let audio_error = Arc::new(Mutex::new(None));
        let audio_received = Arc::new(AtomicBool::new(false));
        let muted = Arc::new(AtomicBool::new(false));
        let (_, empty) = mpsc::channel();
        let packets = std::mem::replace(&mut stream.audio, empty);
        let audio = if let Some(playback) = playback {
            Some(
                playback
                    .start(
                        packets,
                        Arc::clone(&audio_error),
                        Arc::clone(&audio_received),
                        Arc::clone(&muted),
                    )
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
            audio_received,
            muted,
            keys: HashSet::new(),
            buttons: HashSet::new(),
        })
    }
}

fn save_pin(path: &Path, certificate: &[u8]) -> io::Result<()> {
    let suffix = crate::xml::encode_hex(&crate::crypto::random::<16>());
    let staging = path.with_file_name(format!(".pending-host-{suffix}"));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)?;
    let result = (|| {
        file.write_all(certificate)?;
        file.sync_all()?;
        // Publish the complete file atomically without replacing an existing pin.
        fs::hard_link(&staging, path)
    })();
    let _ = fs::remove_file(staging);
    result
}

fn endpoint_addresses(target: &str) -> Result<Vec<IpAddr>, String> {
    if let Ok(ip) = target.parse::<IpAddr>() {
        return Ok(vec![ip]);
    }
    let mut addresses = (target, HTTP_PORT)
        .to_socket_addrs()
        .map_err(|error| format!("Could not resolve {target}: {error}"))?
        .map(|address| address.ip())
        .collect::<Vec<_>>();
    addresses.sort_unstable_by_key(|ip| (ip.is_ipv6(), *ip));
    addresses.dedup();
    if addresses.is_empty() {
        return Err(format!("No IP address found for {target}."));
    }
    Ok(addresses)
}

fn find_pinned_desktop(
    client: &GameStreamClient,
    target: &str,
    certificate: &[u8],
    expected_app: Option<u32>,
) -> Result<(Host, u32), String> {
    let mut errors = Vec::new();
    for address in endpoint_addresses(target)?.into_iter().take(4) {
        let candidate: Result<(Host, u32), String> = (|| {
            let mut host = Host {
                address: address.to_string(),
                http_port: HTTP_PORT,
                https_port: 47984,
                cert: Some(certificate.to_vec()),
            };
            host.https_port = client
                .server_info(&host)
                .map_err(|error| error.to_string())?
                .https_port;
            let app = desktop_entry(client, &host)?;
            if expected_app.is_some_and(|expected| expected != app) {
                return Err("The paired host now publishes a different Desktop target.".into());
            }
            verify_desktop_video(client, &host, app)?;
            Ok((host, app))
        })();
        match candidate {
            Ok(candidate) => return Ok(candidate),
            Err(error) => errors.push(format!("{address}: {error}")),
        }
    }
    Err(format!(
        "No matching paired Desktop for {target}. {}",
        errors.join("; ")
    ))
}

fn verify_desktop_video(client: &GameStreamClient, host: &Host, app: u32) -> Result<(), String> {
    let info = client
        .trusted_server_info(host)
        .map_err(|error| error.to_string())?;
    if info.codec_modes & 1 == 0 {
        return Err("The host and installed GameStream viewer have no common video codec.".into());
    }
    if info.current_game != 0 && info.current_game != app {
        return Err("Another application is active on this host.".into());
    }
    Ok(())
}

fn desktop_endpoint(endpoint: &str) -> Result<(String, String), String> {
    let endpoint = endpoint.trim();
    let ip = endpoint
        .strip_prefix('[')
        .and_then(|ip| ip.strip_suffix(']'))
        .unwrap_or(endpoint);
    if let Ok(ip) = ip.parse::<IpAddr>() {
        let ip = ip.to_string();
        let pin = format!("host-{}.der", ip.replace(':', "_"));
        return Ok((ip, pin));
    }
    let name = endpoint
        .strip_suffix('.')
        .unwrap_or(endpoint)
        .to_ascii_lowercase();
    if name.len() > 253
        || !name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err("Enter a hostname or IP address without a port.".into());
    }
    let digest = crate::xml::encode_hex(&Sha256::digest(name.as_bytes()));
    let pin = format!("host-dns-{digest}.der");
    let target = if endpoint.ends_with('.') {
        format!("{name}.")
    } else {
        name
    };
    Ok((target, pin))
}

fn desktop_entry(client: &GameStreamClient, host: &Host) -> Result<u32, String> {
    let apps = client.apps(host).map_err(|error| error.to_string())?;
    let mut desktops = apps
        .iter()
        .filter(|app| app.title.trim().eq_ignore_ascii_case("Desktop"));
    let desktop = desktops
        .next()
        .ok_or("This host does not publish a Desktop entry.")?;
    if desktops.next().is_some() {
        return Err("This host publishes more than one Desktop entry.".into());
    }
    Ok(desktop.id)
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

    /// At least one decoded packet was accepted by the playback pipe.
    pub fn audio_received(&self) -> bool {
        self.audio_received.load(Ordering::Relaxed)
    }

    pub fn audio_error(&mut self) -> Option<String> {
        if let Some(player) = &mut self.audio {
            match player.0.try_wait() {
                Ok(Some(status)) => return Some(format!("PipeWire player exited with {status}")),
                Err(error) => return Some(format!("Could not check PipeWire player: {error}")),
                Ok(None) => {}
            }
        }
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
        self.stream.stop_and_join();
        self.audio.take();
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.disconnect();
    }
}

struct PlaybackChild(Child);

impl Drop for PlaybackChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct PreparedPlayback {
    child: PlaybackChild,
    decoder: opus::Decoder,
}

impl PreparedPlayback {
    fn new() -> io::Result<Self> {
        let decoder =
            opus::Decoder::new(48_000, opus::Channels::Stereo).map_err(io::Error::other)?;
        let help = Command::new("pw-cat").arg("--help").output()?;
        let supports_raw = [&help.stdout, &help.stderr]
            .iter()
            .any(|text| text.windows(b"--raw".len()).any(|word| word == b"--raw"));
        let mut player = Command::new("pw-cat");
        // Current PipeWire needs explicit raw mode. Older pw-cat versions
        // treat PCM on stdin as raw without this option.
        if supports_raw {
            player.arg("--raw");
        }
        let child = player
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
        let mut child = PlaybackChild(child);
        if let Some(status) = child.0.try_wait()? {
            return Err(io::Error::other(format!("pw-cat exited with {status}")));
        }
        Ok(Self { child, decoder })
    }

    fn start(
        self,
        packets: mpsc::Receiver<Vec<u8>>,
        error: Arc<Mutex<Option<String>>>,
        received: Arc<AtomicBool>,
        muted: Arc<AtomicBool>,
    ) -> io::Result<PlaybackChild> {
        let Self {
            mut child,
            mut decoder,
        } = self;
        let mut stdin = child.0.stdin.take().expect("piped stdin");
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
                    if count > 0 {
                        received.store(true, Ordering::Relaxed);
                    }
                }
            });
        result?;
        Ok(child)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishing_a_pin_keeps_the_existing_certificate() {
        let suffix = crate::xml::encode_hex(&crate::crypto::random::<16>());
        let directory = std::env::temp_dir().join(format!("windowcast-pin-{suffix}"));
        fs::create_dir(&directory).unwrap();
        let pin = directory.join("host.der");
        save_pin(&pin, b"original").unwrap();
        let refusal = save_pin(&pin, b"replacement").unwrap_err();
        assert_eq!(refusal.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(pin).unwrap(), b"original");
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn hostname_pairings_use_the_normalized_name() {
        let (target, pin) = desktop_endpoint(" Gaming-Host.Local. ").unwrap();
        assert_eq!(target, "gaming-host.local.");
        assert_eq!(pin, desktop_endpoint("gaming-host.local").unwrap().1);
        assert_eq!(
            desktop_endpoint("127.0.0.1").unwrap().1,
            "host-127.0.0.1.der"
        );
        assert!(desktop_endpoint("../host").is_err());
        assert!(desktop_endpoint("host.example:47989").is_err());
    }
}
