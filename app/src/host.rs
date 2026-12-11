//! The host role: the platform's agent served by host-core, with the
//! settings the host window changes applied live, and a snapshot of the
//! host (PIN, clients, windows with their content hints, live streams)
//! refreshed once a second for the window to show.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use windowcast_host::{FrameSource, HostConfig, HostControl, WindowSource};
use windowcast_protocol::selection;
use windowcast_protocol::{
    BackendKind, HostState, InputEvent, PrivateSession, VideoCodec, WindowId, WindowInfo,
};

use crate::config::{HostSettings, Store};
use crate::platform::{self, Agent};

/// The agent, with the host's RemoteApps beside its windows, and input and
/// clipboard sharing switched by the host's settings.
struct Gated {
    /// The platform's agent itself, for its settings.
    agent: Arc<Agent>,
    /// The agent's windows and the host's RemoteApps' (`WithRemoteApps`).
    windows: Arc<dyn WindowSource>,
    input: Arc<AtomicBool>,
    clipboard: AtomicBool,
    microphone: Arc<AtomicBool>,
}

/// A virtual microphone that stays silent while the host does not allow
/// clients' microphones.
struct GatedMicrophone {
    sink: Box<dyn windowcast_host::audio::MicrophoneSink>,
    allowed: Arc<AtomicBool>,
}

impl windowcast_host::audio::MicrophoneSink for GatedMicrophone {
    fn play(&mut self, samples: &[i16]) {
        if self.allowed.load(Ordering::SeqCst) {
            self.sink.play(samples);
        }
    }
}

/// A session's pads, driven only while the host lets clients drive it;
/// switched off, a pad is unplugged rather than left holding its buttons.
struct GatedPads {
    sink: Box<dyn windowcast_host::gamepad::GamepadSink>,
    allowed: Arc<AtomicBool>,
}

impl windowcast_host::gamepad::GamepadSink for GatedPads {
    fn set(&mut self, pad: u8, state: &windowcast_protocol::GamepadState) {
        if self.allowed.load(Ordering::SeqCst) {
            self.sink.set(pad, state);
        } else {
            self.sink.remove(pad);
        }
    }

    fn remove(&mut self, pad: u8) {
        self.sink.remove(pad);
    }
}

impl WindowSource for Gated {
    fn list_windows(&self) -> Vec<WindowInfo> {
        self.windows.list_windows()
    }

    fn encoders(&self) -> Vec<VideoCodec> {
        self.windows.encoders()
    }

    fn backends(&self) -> Vec<BackendKind> {
        self.windows.backends()
    }

    fn open(&self, window: WindowId, codec: VideoCodec) -> Result<Box<dyn FrameSource>, String> {
        self.windows.open(window, codec)
    }

    fn open_desktop(
        &self,
        window: WindowId,
        codec: VideoCodec,
    ) -> Result<Box<dyn FrameSource>, String> {
        self.windows.open_desktop(window, codec)
    }

    fn open_pictures(
        &self,
        window: WindowId,
    ) -> Option<Result<Box<dyn windowcast_host::PictureSource>, String>> {
        self.windows.open_pictures(window)
    }

    fn input(&self, event: &InputEvent, focus: Option<WindowId>) {
        if self.input.load(Ordering::SeqCst) {
            self.windows.input(event, focus);
        }
    }
    fn cursor(&self) -> Option<windowcast_host::CursorState> {
        self.windows.cursor()
    }
    fn cursor_image(&self, shape: u64) -> Option<windowcast_protocol::CursorImage> {
        self.windows.cursor_image(shape)
    }

    fn gamepads(&self) -> Option<Result<Box<dyn windowcast_host::gamepad::GamepadSink>, String>> {
        Some(self.windows.gamepads()?.map(|sink| {
            Box::new(GatedPads {
                sink,
                allowed: Arc::clone(&self.input),
            }) as _
        }))
    }

    fn clipboard(&self) -> Option<(u64, String)> {
        // While sharing is off the host reports a clipboard that never
        // changes, so turning it on mid-session shares from then on.
        if self.clipboard.load(Ordering::SeqCst) {
            self.windows.clipboard()
        } else {
            Some((0, String::new()))
        }
    }

    fn set_clipboard(&self, text: &str) {
        if self.clipboard.load(Ordering::SeqCst) {
            self.windows.set_clipboard(text);
        }
    }

    fn host_state(&self) -> HostState {
        self.windows.host_state()
    }

    fn set_private_session(
        &self,
        start: bool,
        password: Option<&str>,
    ) -> Result<(), windowcast_host::PrivateRefusal> {
        self.windows.set_private_session(start, password)
    }

    fn open_audio(
        &self,
        window: WindowId,
    ) -> Option<Result<Box<dyn windowcast_host::audio::AudioSource>, String>> {
        self.windows.open_audio(window)
    }

    fn microphone(
        &self,
    ) -> Option<Result<Box<dyn windowcast_host::audio::MicrophoneSink>, String>> {
        if !self.microphone.load(Ordering::SeqCst) {
            return Some(Err("this host does not take clients' microphones".into()));
        }
        Some(self.windows.microphone()?.map(|sink| {
            Box::new(GatedMicrophone {
                sink,
                allowed: Arc::clone(&self.microphone),
            }) as _
        }))
    }
}

/// One of the host's windows, as the host window lists it.
#[derive(Clone)]
pub struct HostWindow {
    pub info: WindowInfo,
    /// What the default rules ask for, by the window's content.
    pub default_backend: BackendKind,
    /// What this host would serve for that.
    pub served: BackendKind,
}

#[derive(Clone)]
pub struct HostStream {
    pub client: String,
    pub title: String,
    pub requested: BackendKind,
    pub backend: BackendKind,
    pub codec: VideoCodec,
    pub encoder: String,
    pub size: Option<(u32, u32)>,
    pub fps: f64,
    pub mbps: f64,
    pub keyframes: u64,
    pub keyframe_requests: u64,
    /// Opus packets sent, when the stream has sound.
    pub audio_packets: Option<u64>,
    /// What adaptive quality holds it to, and the network it sees.
    pub quality: windowcast_protocol::StreamQuality,
    pub seconds: u64,
}

#[derive(Clone)]
pub struct HostClient {
    pub peer: String,
    pub address: String,
    pub seconds: u64,
    /// The account it acts for, as "name (method via provider)".
    pub account: Option<String>,
}

/// Account sign-in as the host window shows it.
#[derive(Clone)]
pub struct HostAccounts {
    /// The host's own accounts: name and groups.
    pub local: Vec<(String, Vec<String>)>,
    pub registered: Vec<HostRegistration>,
}

/// A device registered by an account sign-in.
#[derive(Clone)]
pub struct HostRegistration {
    pub peer: String,
    pub account: String,
    pub days_left: u64,
}

/// Everything the host window shows.
#[derive(Clone, Default)]
pub struct HostSnapshot {
    pub pin: Option<String>,
    pub identity: String,
    /// Hardware addresses to wake this computer with (`aa:bb:cc:dd:ee:ff`).
    pub wake_addresses: Vec<String>,
    pub offered: Vec<VideoCodec>,
    pub windows: Vec<HostWindow>,
    pub streams: Vec<HostStream>,
    pub clients: Vec<HostClient>,
    pub trusted: Vec<String>,
    /// Account sign-in on, with the host's local accounts (name and
    /// groups) and the devices sign-ins registered.
    pub accounts: Option<HostAccounts>,
    /// Away from the LAN: off, or what the rendezvous knows.
    pub away: Option<windowcast_host::remote::RemoteStatus>,
    /// RemoteApp launches here: what Remote Desktop allows, or why that
    /// could not be read (not Windows).
    pub remote_apps: Option<Result<windowcast_rdp::remoteapp_host::Status, String>>,
    /// The private session as the agent says it: off (not offered), why
    /// this computer cannot have one, offered, or on.
    pub private_session: PrivateSession,
    /// Windows in compatibility mode: the window, its title, how
    /// third-party clients reach it, and whether the owner turned it on.
    pub compatibility: Vec<(WindowId, String, Vec<String>, bool)>,
    /// Moonlight clients waiting for their PIN to be typed here.
    pub gamestream_pairing: Vec<String>,
}

/// Counters at the last rate sample of one stream.
struct Sample {
    at: Instant,
    frames: u64,
    bytes: u64,
    fps: f64,
    mbps: f64,
}

pub struct HostRole {
    runtime: Handle,
    control: Arc<HostControl>,
    source: Arc<Gated>,
    /// What sessions are served: the agent's windows, also over RDP.
    served: Arc<windowcast_rdp::host::WithRdp>,
    /// Launches as RemoteApps of this computer's Remote Desktop.
    remote_apps: Arc<windowcast_rdp::remoteapp_host::WindowsRemoteApps>,
    /// Compatibility mode's GameStream endpoint, for Moonlight's pairing.
    gamestream: Arc<windowcast_gamestream::compat::GameStreamCompat>,
    store: Arc<Store>,
    pub listen: String,
    /// This computer's hardware addresses, read once at start, for a person to wake it with
    /// (Wake-on-LAN); empty where the system does not say.
    wake_addresses: Vec<String>,
    /// Each encoder option and the codecs it has on this machine.
    pub encoders: Vec<(&'static str, Vec<VideoCodec>)>,
    samples: Mutex<HashMap<(String, u64, Instant), Sample>>,
    snapshot: Mutex<HostSnapshot>,
    /// The rendezvous task while the host is reachable away, and its port.
    away: Mutex<Option<(tokio::task::AbortHandle, u16)>>,
    away_status: Arc<Mutex<windowcast_host::remote::RemoteStatus>>,
    /// While sharing: the switch that stops it and ends its sessions.
    serving: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
    /// Why sharing could not start the last time it was turned on.
    sharing_error: Mutex<Option<String>>,
}

impl HostRole {
    /// Starts the host on `runtime`: opens the agent with the saved
    /// settings and, when `sharing`, serves on `listen` ([`Self::set_sharing`]).
    /// Its snapshot is refreshed once a second from then on.
    pub fn start(
        runtime: Handle,
        store: Arc<Store>,
        data_dir: &std::path::Path,
        listen: String,
        sharing: bool,
    ) -> Result<Arc<Self>, String> {
        let settings = store.get().host;
        let agent = platform::open_agent(&settings)?;
        let encoders = platform::encoders(&settings);
        let config = HostConfig {
            listen: listen.clone(),
            pairing: settings.pairing,
            data_dir: data_dir.join("host"),
        };
        let control = HostControl::open(&config).map_err(|e| e.to_string())?;
        control
            .set_accounts(settings.accounts.clone())
            .map_err(|e| format!("account sign-in: {e}"))?;
        let agent = Arc::new(agent);
        let remote_app_windows =
            Arc::new(windowcast_rdp::remoteapp_windows::RemoteAppWindows::default());
        let source = Arc::new(Gated {
            windows: Arc::new(windowcast_rdp::remoteapp_windows::WithRemoteApps::new(
                Arc::clone(&agent) as Arc<dyn WindowSource>,
                Arc::clone(&remote_app_windows),
            )),
            agent,
            input: Arc::new(AtomicBool::new(settings.input)),
            clipboard: AtomicBool::new(settings.clipboard),
            microphone: Arc::new(AtomicBool::new(settings.microphone)),
        });
        // RDP servers listen where the host does, on a port per stream.
        let bind = listen
            .rsplit_once(':')
            .and_then(|(host, _)| host.trim_matches(['[', ']']).parse().ok())
            .unwrap_or(std::net::IpAddr::from([0, 0, 0, 0]));
        let served = Arc::new(
            windowcast_rdp::host::WithRdp::new(Arc::clone(&source) as Arc<dyn WindowSource>, bind)
                .map_err(|e| e.to_string())?,
        );
        served.set_enabled(settings.rdp);
        control.set_announce(settings.announce.then(computer_name));
        let remote_apps = Arc::new(windowcast_rdp::remoteapp_host::WindowsRemoteApps::new(
            config.data_dir.clone(),
            settings.remote_apps.setting(),
            remote_app_windows,
        ));
        control.set_remote_apps(Some(Arc::clone(&remote_apps) as _));
        // Compatibility mode: each window in it is also an RDP desktop, a
        // GameStream app and a VNC server, for third-party clients, with
        // their input under the host's input setting (`Gated`).
        let gated = Arc::clone(&source) as Arc<dyn WindowSource>;
        let gamestream = Arc::new(windowcast_gamestream::compat::GameStreamCompat::new(
            &format!("windowcast on {}", platform::NAME),
            Arc::clone(&gated),
            config.data_dir.join("gamestream"),
            bind,
            runtime.clone(),
        ));
        control.compatibility().set_providers(vec![
            Arc::clone(&served) as Arc<dyn windowcast_host::compat::CompatProvider>,
            Arc::clone(&gamestream) as _,
            Arc::new(windowcast_vnc::VncCompat::new(gated, bind)),
        ]);
        let role = Arc::new(HostRole {
            runtime,
            control,
            source,
            served,
            remote_apps,
            gamestream,
            store,
            listen,
            wake_addresses: windowcast_discovery::macs::local()
                .into_iter()
                .map(windowcast_discovery::macs::format)
                .collect(),
            encoders,
            samples: Mutex::new(HashMap::new()),
            snapshot: Mutex::new(HostSnapshot::default()),
            away: Mutex::new(None),
            away_status: Arc::default(),
            serving: Mutex::new(None),
            sharing_error: Mutex::new(None),
        });
        role.set_away(settings.away, settings.away_port);
        if sharing {
            // A failure is kept for the window to show; connecting out works on.
            if let Err(e) = role.set_sharing(true) {
                eprintln!("{e}");
            }
        }
        let refresher = Arc::clone(&role);
        std::thread::spawn(move || loop {
            let snapshot = refresher.take_snapshot();
            *refresher.snapshot.lock().expect("snapshot") = snapshot;
            std::thread::sleep(Duration::from_secs(1));
        });
        Ok(role)
    }

    /// Starts sharing: listens on the host's address and serves paired
    /// devices. Off stops taking connections and ends the sessions running.
    pub fn set_sharing(&self, on: bool) -> Result<(), String> {
        let mut serving = self.serving.lock().expect("serving");
        if !on {
            if let Some(stop) = serving.take() {
                let _ = stop.send(true);
                println!("sharing paused");
            }
            *self.sharing_error.lock().expect("sharing error") = None;
            return Ok(());
        }
        if serving.is_some() {
            return Ok(());
        }
        let listen = &self.listen;
        let listener = self
            .runtime
            .block_on(tokio::net::TcpListener::bind(listen))
            .map_err(|e| {
                let why = if e.kind() == std::io::ErrorKind::AddrInUse {
                    format!("another program is using {listen}")
                } else {
                    format!("cannot listen on {listen}: {e}")
                };
                *self.sharing_error.lock().expect("sharing error") = Some(why.clone());
                why
            })?;
        println!("host listening on {listen}");
        let (stop, stopped) = tokio::sync::watch::channel(false);
        self.runtime.spawn(windowcast_host::serve_until(
            listener,
            Arc::clone(&self.control),
            Arc::clone(&self.served) as Arc<dyn WindowSource>,
            stopped,
        ));
        *serving = Some(stop);
        *self.sharing_error.lock().expect("sharing error") = None;
        Ok(())
    }

    /// Whether this computer is being shared, or why sharing could not
    /// start.
    pub fn sharing(&self) -> Result<bool, String> {
        if let Some(why) = self.sharing_error.lock().expect("sharing error").clone() {
            return Err(why);
        }
        Ok(self.serving.lock().expect("serving").is_some())
    }

    pub fn snapshot(&self) -> HostSnapshot {
        self.snapshot.lock().expect("snapshot").clone()
    }

    pub fn settings(&self) -> HostSettings {
        self.store.get().host
    }

    fn take_snapshot(&self) -> HostSnapshot {
        let windows = self.source.list_windows();
        let available = self.served.backends();
        let titles: HashMap<u64, String> = windows
            .iter()
            .map(|window| (window.id.0, window.title.clone()))
            .collect();
        let windows: Vec<HostWindow> = windows
            .into_iter()
            .map(|info| {
                let default_backend = selection::choose_backend(&info, &[]);
                HostWindow {
                    served: selection::serve(default_backend, &available),
                    default_backend,
                    info,
                }
            })
            .collect();
        let clients = self
            .control
            .clients()
            .iter()
            .map(|client| HostClient {
                peer: client.peer.to_hex(),
                address: client.address.clone(),
                seconds: client.since.elapsed().as_secs(),
                account: client.account.as_ref().map(describe),
            })
            .collect();
        let accounts = self.control.accounts().map(|accounts| {
            let mut local: Vec<(String, Vec<String>)> = accounts
                .local()
                .list()
                .filter(|a| !a.revoked)
                .map(|a| (a.username.clone(), a.groups.clone()))
                .collect();
            local.sort();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let registered = self
                .control
                .registered()
                .into_iter()
                .map(|(peer, registration)| HostRegistration {
                    peer: peer.to_hex(),
                    account: describe(&registration.account),
                    days_left: registration.expires.saturating_sub(now) / 86_400,
                })
                .collect();
            HostAccounts { local, registered }
        });
        let (pin, trusted) = self
            .runtime
            .block_on(async { (self.control.pin().await, self.control.trusted().await) });
        let private_session = self.source.windows.host_state().private_session;
        let host = self
            .listen
            .rsplit_once(':')
            .map_or("this computer", |(host, _)| host)
            .replace("0.0.0.0", "this computer's address");
        let compatibility = self
            .control
            .compatibility()
            .list()
            .into_iter()
            .map(|(window, endpoints, by_host)| {
                let title = windows
                    .iter()
                    .find(|w| w.info.id == window)
                    .map_or_else(|| format!("window {}", window.0), |w| w.info.title.clone());
                let described = endpoints.iter().map(|e| e.describe(&host)).collect();
                (window, title, described, by_host)
            })
            .collect();
        let gamestream_pairing = self
            .gamestream
            .server()
            .map(|server| {
                server
                    .pairing_requests()
                    .into_iter()
                    .map(|r| format!("{} ({})", r.device_name, r.address))
                    .collect()
            })
            .unwrap_or_default();
        HostSnapshot {
            private_session,
            compatibility,
            gamestream_pairing,
            pin,
            identity: self.control.peer_id().to_hex(),
            wake_addresses: self.wake_addresses.clone(),
            offered: self.source.encoders(),
            windows,
            streams: self.streams(&titles),
            clients,
            trusted: trusted.iter().map(|peer| peer.to_hex()).collect(),
            accounts,
            away: self
                .away
                .lock()
                .expect("away")
                .is_some()
                .then(|| self.away_status.lock().expect("away status").clone()),
            remote_apps: Some(windowcast_rdp::remoteapp_host::WindowsRemoteApps::status()),
        }
    }

    /// Starts or stops being reachable away from the LAN (on `port`).
    fn set_away(&self, on: bool, port: u16) {
        let mut away = self.away.lock().expect("away");
        if away.as_ref().map(|(_, p)| *p) == on.then_some(port) {
            return;
        }
        if let Some((task, _)) = away.take() {
            task.abort();
        }
        *self.away_status.lock().expect("away status") = Default::default();
        if !on {
            return;
        }
        let config = windowcast_transport::remote::RemoteConfig::default();
        let directory = match self.control.directory(&config.servers) {
            Ok(directory) => directory,
            Err(e) => {
                eprintln!("cannot be reachable away: {e}");
                return;
            }
        };
        let task = self.runtime.spawn(windowcast_host::remote::serve_remote(
            Arc::clone(&self.control),
            Arc::clone(&self.served) as Arc<dyn WindowSource>,
            windowcast_host::remote::RemoteAccess {
                port,
                config,
                directory,
            },
            Arc::clone(&self.away_status),
        ));
        let watched = task.abort_handle();
        self.runtime.spawn(async move {
            if let Ok(Err(e)) = task.await {
                eprintln!("away from the LAN: {e}");
            }
        });
        *away = Some((watched, port));
    }

    /// One row per live stream, with its rates since the last snapshot.
    fn streams(&self, titles: &HashMap<u64, String>) -> Vec<HostStream> {
        let streams = self.control.streams();
        let mut samples = self.samples.lock().expect("samples");
        let now = Instant::now();
        let mut live = Vec::new();
        let rows = streams
            .iter()
            .map(|stream| {
                let key = (stream.peer.to_hex(), stream.window.0, stream.since);
                live.push(key.clone());
                let sample = samples.entry(key).or_insert(Sample {
                    at: stream.since,
                    frames: 0,
                    bytes: 0,
                    fps: 0.0,
                    mbps: 0.0,
                });
                let elapsed = now.duration_since(sample.at).as_secs_f64();
                if elapsed >= 0.9 {
                    sample.fps =
                        (stream.frames - sample.frames.min(stream.frames)) as f64 / elapsed;
                    sample.mbps = (stream.bytes - sample.bytes.min(stream.bytes)) as f64 * 8.0
                        / 1_000_000.0
                        / elapsed;
                    sample.at = now;
                    sample.frames = stream.frames;
                    sample.bytes = stream.bytes;
                }
                HostStream {
                    client: stream.peer.to_hex(),
                    title: titles
                        .get(&stream.window.0)
                        .cloned()
                        .unwrap_or_else(|| format!("window {}", stream.window.0)),
                    requested: stream.requested,
                    backend: stream.backend,
                    codec: stream.codec,
                    encoder: stream.encoder.clone(),
                    size: stream.size,
                    fps: sample.fps,
                    mbps: sample.mbps,
                    keyframes: stream.keyframes,
                    keyframe_requests: stream.keyframe_requests,
                    audio_packets: stream.audio_packets,
                    quality: stream.quality,
                    seconds: stream.since.elapsed().as_secs(),
                }
            })
            .collect();
        samples.retain(|key, _| live.contains(key));
        rows
    }

    /// Applies new settings: the encoder, codec, frame rate and bitrate go
    /// to the agent (running streams follow at their next picture), input
    /// and clipboard sharing switch at once.
    pub fn apply(&self, settings: HostSettings) -> Result<(), String> {
        platform::configure(&self.source.agent, &settings)?;
        if settings.accounts != self.store.get().host.accounts {
            self.control
                .set_accounts(settings.accounts.clone())
                .map_err(|e| format!("account sign-in: {e}"))?;
        }
        self.source.input.store(settings.input, Ordering::SeqCst);
        self.source
            .clipboard
            .store(settings.clipboard, Ordering::SeqCst);
        self.source
            .microphone
            .store(settings.microphone, Ordering::SeqCst);
        self.served.set_enabled(settings.rdp);
        self.control
            .set_announce(settings.announce.then(computer_name));
        self.remote_apps.set(settings.remote_apps.setting());
        self.set_away(settings.away, settings.away_port);
        self.store.update(|config| config.host = settings);
        Ok(())
    }

    /// Puts `window` in compatibility mode on the owner's behalf (until
    /// the owner takes it out), or takes it out.
    pub fn set_compatibility(&self, window: WindowId, title: &str, on: bool) -> Result<(), String> {
        let compat = self.control.compatibility();
        if on {
            compat.turn_on(window, title, windowcast_host::compat::Owner::Host)?;
        } else {
            compat.turn_off(window, windowcast_host::compat::Owner::Host);
        }
        Ok(())
    }

    /// The owner typed the PIN a Moonlight client shows. False when no
    /// client was waiting for one.
    pub fn enter_gamestream_pin(&self, pin: &str) -> bool {
        self.gamestream
            .server()
            .is_some_and(|server| server.enter_pin(pin, None))
    }

    pub fn pairing(&self, open: bool) {
        self.runtime.block_on(async {
            if open {
                self.control.open_pairing().await;
            } else {
                self.control.close_pairing().await;
            }
        });
    }

    /// Makes a local account (sign-in must be on).
    pub fn add_account(&self, name: &str, password: &str, groups: &[String]) -> Result<(), String> {
        let accounts = self
            .control
            .accounts()
            .ok_or("turn account sign-in on first")?;
        if name.trim().is_empty() || password.is_empty() {
            return Err("an account needs a name and a password".into());
        }
        accounts
            .local()
            .create(name.trim(), password, groups)
            .map_err(|e| e.to_string())?;
        accounts.save_local().map_err(|e| e.to_string())
    }

    /// Removes a local account; the devices it registered stop at their
    /// next connection.
    pub fn remove_account(&self, name: &str) -> Result<(), String> {
        let accounts = self.control.accounts().ok_or("account sign-in is off")?;
        accounts.local().remove(name).map_err(|e| e.to_string())?;
        accounts.save_local().map_err(|e| e.to_string())
    }

    /// Forgets a device registered by a sign-in.
    pub fn unregister(&self, peer: &str) -> Result<(), String> {
        let peer = windowcast_identity::PeerId::from_hex(peer).map_err(|e| e.to_string())?;
        self.control.unregister(&peer).map_err(|e| e.to_string())
    }

    pub fn forget(&self, peer: &str) -> Result<(), String> {
        let peer = windowcast_identity::PeerId::from_hex(peer).map_err(|e| e.to_string())?;
        self.runtime
            .block_on(self.control.forget(&peer))
            .map_err(|e| e.to_string())
    }
}

/// An account as the host window shows it.
fn describe(account: &windowcast_accounts::Account) -> String {
    format!(
        "{} ({} via {})",
        account.name,
        account.method.name(),
        account.provider
    )
}

/// The name this computer announces itself by on the local network: its own name for itself, or
/// a plain one when the system will not say.
pub fn computer_name() -> String {
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .filter(|name| !name.trim().is_empty())
        })
        .unwrap_or_else(|| "windowcast host".to_string())
}
