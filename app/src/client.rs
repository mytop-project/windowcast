//! The client role: client-core's Rust API, one session at a time. Each
//! streamed window opens a native stream window of its own (on Windows,
//! client-windows: hardware decoding and a flip-model swap chain); the
//! client window shows the controls and each stream's statistics.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windowcast_client::{Client, ClientError, ClientSession, Event, SignIn, SignInOptions};
use windowcast_client_windows::{Placement, Shared, StreamSource, StreamStats};
use windowcast_protocol::selection::{self, BackendRule, WindowMatch};
use windowcast_protocol::{
    BackendKind, OidcProviderInfo, StreamLimits, StreamQuality, VideoCodec, WindowId, WindowInfo,
};

use crate::config::{AppLimits, SavedHost, Store};

/// How many recent session events the client window shows.
const LOG_LINES: usize = 30;

struct Stream {
    requested: Option<BackendKind>,
    backend: Option<BackendKind>,
    codec: Option<VideoCodec>,
    refused: Option<String>,
    shared: Arc<Shared>,
    /// The host's last quality report.
    quality: Option<StreamQuality>,
    /// Compatibility mode: how third-party clients reach the window, or
    /// why it was refused; `None` while off.
    compatibility: Option<(Vec<String>, Option<String>)>,
    #[cfg(any(windows, target_os = "linux"))]
    window: Option<windowcast_client_windows::StreamWindow>,
}

impl Stream {
    fn new(requested: Option<BackendKind>) -> Self {
        Stream {
            requested,
            backend: None,
            codec: None,
            refused: None,
            shared: Arc::default(),
            quality: None,
            compatibility: None,
            #[cfg(any(windows, target_os = "linux"))]
            window: None,
        }
    }

    fn close_window(&mut self) {
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(mut window) = self.window.take() {
            window.close();
        }
    }
}

/// Where a window another owns goes on screen: its rectangle against its
/// owner's stream window, and that window.
// Read by the Windows stream window only.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
struct Against {
    rect: (i32, i32, i32, i32),
    owner: isize,
}

/// A popup's, menu's or dialog's place, from its and its owner's positions
/// on the host and how its owner's stream window shows the owner.
fn against_owner(state: &State, window: u64) -> Option<Against> {
    let info = state.windows.iter().find(|w| w.id.0 == window)?;
    let owner_id = info.owner?;
    let owner = state.windows.iter().find(|w| w.id == owner_id)?;
    let (px, py) = info.position?;
    let (ox, oy) = owner.position?;
    let view = (*state
        .streams
        .get(&owner_id.0)?
        .shared
        .view
        .lock()
        .expect("view"))?;
    Some(Against {
        rect: (
            view.origin.0 + ((px - ox) as f32 * view.scale.0).round() as i32,
            view.origin.1 + ((py - oy) as f32 * view.scale.1).round() as i32,
            ((info.width as f32 * view.scale.0).round() as i32).max(1),
            ((info.height as f32 * view.scale.1).round() as i32).max(1),
        ),
        owner: view.hwnd,
    })
}

#[derive(Default)]
struct State {
    session: Option<Arc<ClientSession>>,
    /// Bumped per connection, so the event thread of an old session stops.
    generation: u64,
    address: Option<String>,
    connecting: bool,
    error: Option<String>,
    /// The host said it is locked (its windows keep streaming).
    host_locked: bool,
    remote_input_blocked: bool,
    /// The host's private session ("off", "unavailable", "available",
    /// "active") and why it is unavailable; and why one did not start.
    private_session: (String, Option<String>),
    private_refused: Option<(String, bool)>,
    windows: Vec<WindowInfo>,
    streams: HashMap<u64, Stream>,
    log: VecDeque<String>,
    clipboard: Option<String>,
    /// What the host at an address offers for signing in, when asked.
    sign_in_options: Option<(String, SignInOptions)>,
    /// A sign-in waiting for the user to confirm the host's identity.
    pending_trust: Option<PendingTrust>,
}

/// A sign-in stopped because this client does not know the host yet: the
/// user compares the fingerprint with the one the host shows, then signs
/// in again trusting it.
#[derive(Clone)]
pub struct PendingTrust {
    pub address: String,
    pub host_id: String,
    pub fingerprint: String,
    sign_in: SignIn,
}

/// One of the host's windows, as the client window lists it.
#[derive(Clone)]
pub struct ClientWindow {
    pub info: WindowInfo,
    pub default_backend: BackendKind,
    /// The user's rule for this app, if any.
    pub rule: Option<BackendKind>,
    pub streaming: bool,
    pub refused: Option<String>,
}

#[derive(Clone)]
pub struct ClientStream {
    pub window: u64,
    pub title: String,
    pub requested: Option<BackendKind>,
    pub backend: Option<BackendKind>,
    pub codec: Option<VideoCodec>,
    pub stats: StreamStats,
    /// What the host sends it at and the network it sees.
    pub quality: Option<StreamQuality>,
    /// The user's ceilings for this window's app.
    pub limits: StreamLimits,
    /// Compatibility mode: how third-party clients reach the window, or
    /// why it was refused; `None` while off.
    pub compatibility: Option<(Vec<String>, Option<String>)>,
}

/// Everything the client window shows.
#[derive(Clone, Default)]
pub struct ClientSnapshot {
    pub identity: String,
    pub address: Option<String>,
    pub host_id: Option<String>,
    pub paired: bool,
    /// What the host's older Windowcast leaves out of this session
    /// (mytop-project/tracker#1035), empty when it speaks this build's newest.
    pub features_off: Vec<&'static str>,
    pub rtt_ms: Option<f64>,
    pub connecting: bool,
    pub error: Option<String>,
    /// The host is locked: its windows keep streaming, and input reaches
    /// them as window messages.
    pub host_locked: bool,
    pub remote_input_blocked: bool,
    /// The host's private session: "off" (not offered), "unavailable"
    /// (with why), "available" or "active".
    pub private_session: (String, Option<String>),
    /// Why a private session did not start, and whether the Windows
    /// password may help.
    pub private_refused: Option<(String, bool)>,
    pub windows: Vec<ClientWindow>,
    pub streams: Vec<ClientStream>,
    pub log: Vec<String>,
    pub clipboard: Option<String>,
    pub sign_in_options: Option<(String, SignInOptions)>,
    pub pending_trust: Option<PendingTrust>,
}

/// Stream window settings for this run only (command-line options), over
/// the saved ones.
#[derive(Clone, Default)]
pub struct Overrides {
    pub fullscreen: Option<bool>,
    pub display: Option<usize>,
    pub codec: Option<String>,
    pub guest: bool,
    /// A guest window's sound and input, only as the user asked on the
    /// command line; never on by default.
    pub requested: crate::guest::Requested,
}

pub struct ClientRole {
    client: Client,
    store: Arc<Store>,
    state: Mutex<State>,
    overrides: Mutex<Overrides>,
    #[cfg(windows)]
    microphone: Mutex<Option<windowcast_client_windows::Microphone>>,
    microphone_error: Mutex<Option<String>>,
    terminals: crate::terminal::Terminals,
}

impl ClientRole {
    pub fn start(store: Arc<Store>, data_dir: &std::path::Path) -> Result<Arc<Self>, String> {
        let client = Client::new(&data_dir.join("client")).map_err(|e| e.to_string())?;
        Ok(Arc::new(ClientRole {
            client,
            store,
            state: Mutex::new(State::default()),
            overrides: Mutex::default(),
            #[cfg(windows)]
            microphone: Mutex::new(None),
            microphone_error: Mutex::new(None),
            terminals: Default::default(),
        }))
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn set_overrides(&self, overrides: Overrides) {
        *self.overrides.lock().expect("overrides") = overrides;
    }

    /// The saved client settings with this run's overrides applied.
    fn settings(&self) -> crate::config::ClientSettings {
        let mut settings = self.store.get().client;
        let overrides = self.overrides.lock().expect("overrides").clone();
        if overrides.guest {
            // Fails closed: a guest window's input is switched on by
            // `guest_sends_input` once the user asked and the host has not
            // refused it, never by the saved setting.
            settings.send_input = false;
            settings.follow_popups = false;
        }
        if let Some(fullscreen) = overrides.fullscreen {
            settings.fullscreen = fullscreen;
        }
        if let Some(display) = overrides.display {
            settings.display = display;
        }
        if let Some(codec) = overrides.codec {
            settings.codec = codec;
        }
        settings
    }

    fn session(&self) -> Result<Arc<ClientSession>, String> {
        self.state
            .lock()
            .expect("state")
            .session
            .clone()
            .ok_or_else(|| "not connected to a host".to_owned())
    }

    pub(crate) fn log(&self, line: String) {
        let mut state = self.state.lock().expect("state");
        state.log.push_back(line);
        while state.log.len() > LOG_LINES {
            state.log.pop_front();
        }
    }

    /// The open terminals and the state of the SSH form.
    pub fn terminals(&self) -> &crate::terminal::Terminals {
        &self.terminals
    }

    /// Opens a shell on the connected host, on a thread of its own.
    pub fn open_host_terminal_in_background(self: &Arc<Self>) {
        let role = Arc::clone(self);
        std::thread::spawn(move || {
            let result = role.session().and_then(|session| {
                let host = role
                    .state
                    .lock()
                    .expect("state")
                    .address
                    .clone()
                    .unwrap_or_default();
                role.terminals
                    .open_host(&session, &host)
                    .map_err(|e| e.to_string())
            });
            if let Err(e) = result {
                role.log(format!("terminal: {e}"));
                role.state.lock().expect("state").error = Some(e);
            }
        });
    }

    /// Starts an application on the connected host, on a thread of its own.
    pub fn launch_in_background(self: &Arc<Self>, command_line: String, password: Option<String>) {
        let role = Arc::clone(self);
        std::thread::spawn(move || match role.session() {
            Ok(session) => role.terminals.launch(&session, &command_line, password),
            Err(e) => role.state.lock().expect("state").error = Some(e),
        });
    }

    /// Logs in to an SSH server and opens a shell, on a thread of its own.
    pub fn open_ssh_in_background(
        self: &Arc<Self>,
        request: crate::terminal::SshRequest,
        trust: Option<String>,
    ) {
        let role = Arc::clone(self);
        std::thread::spawn(move || role.terminals.open_ssh(&role.client, &request, trust));
    }

    /// Connects on a thread of its own: pairs with `pin` if given, else
    /// resumes with the pinned identity. Replaces any current session.
    pub fn connect_in_background(self: &Arc<Self>, address: String, pin: Option<String>) {
        let role = Arc::clone(self);
        std::thread::spawn(move || {
            let _ = role.connect(&address, pin.as_deref());
        });
    }

    /// Resume directly, without enrollment, account fallback or relay discovery.
    #[cfg(target_os = "linux")]
    pub fn connect_guest(
        self: &Arc<Self>,
        address: &str,
        requested: crate::guest::Requested,
    ) -> Result<(), String> {
        self.set_overrides(Overrides {
            guest: true,
            requested,
            ..Default::default()
        });
        self.connected(address, self.client.connect(address, None))
    }

    /// Whether a guest window sends input now: asked for, and not refused
    /// by the host. Always false outside guest mode (the saved setting
    /// rules there, as before).
    fn guest_sends_input(&self, blocked_by_host: bool) -> bool {
        let overrides = self.overrides.lock().expect("overrides");
        overrides.guest && crate::guest::sends_input(overrides.requested, blocked_by_host)
    }

    /// What a guest window's input and sound are, against what was asked.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn guest_status(&self) -> (crate::guest::InputState, crate::guest::AudioState) {
        let requested = self.overrides.lock().expect("overrides").requested;
        let state = self.state.lock().expect("state");
        let (mut packets, mut error) = (0, None);
        for stream in state.streams.values() {
            let stats = stream.shared.stats.lock().expect("stats");
            packets += stats.audio_packets;
            error = error.or_else(|| stats.audio_error.clone());
        }
        (
            crate::guest::input_state(requested, state.remote_input_blocked),
            crate::guest::audio_state(requested, packets, error.as_deref()),
        )
    }

    /// Connects (blocking).
    pub fn connect(self: &Arc<Self>, address: &str, pin: Option<&str>) -> Result<(), String> {
        self.disconnect();
        self.state.lock().expect("state").connecting = true;
        let mut result = self.client.connect(address, pin);
        // A paired host that does not answer on the LAN may be away.
        if result.is_err() && pin.is_none() && !self.store.get().client.lan_only {
            let saved = self.store.get().client.saved;
            if let Some(host) = saved.iter().find(|h| h.address == address) {
                if self.client.reachable_away(&host.host_id) {
                    self.log(format!(
                        "{address} does not answer on the LAN; looking for it away (up to a minute and a half)"
                    ));
                    result = self.client.connect_away(
                        &host.host_id,
                        &windowcast_transport::remote::RemoteConfig::default(),
                    );
                }
            }
        }
        self.connected(address, result)
    }

    /// Asks the host at `address` what it offers for signing in, on a
    /// thread of its own; the answer shows in the snapshot.
    pub fn ask_sign_in_options(self: &Arc<Self>, address: String) {
        let role = Arc::clone(self);
        std::thread::spawn(move || match role.client.sign_in_options(&address) {
            Ok(options) => {
                role.state.lock().expect("state").sign_in_options = Some((address, options));
            }
            Err(e) => {
                role.state.lock().expect("state").error =
                    Some(format!("could not ask {address} about signing in: {e}"))
            }
        });
    }

    /// Signs in with an account on a thread of its own, trusting the host
    /// `accept` (hex) if the user confirmed it. A host this client does
    /// not know yet stops the sign-in for the user to confirm it
    /// ([`PendingTrust`]). Replaces any current session.
    pub fn sign_in_in_background(
        self: &Arc<Self>,
        address: String,
        sign_in: SignIn,
        accept: Option<String>,
    ) {
        let role = Arc::clone(self);
        std::thread::spawn(move || {
            let _ = role.sign_in(&address, sign_in, accept.as_deref());
        });
    }

    /// Signs in with an OpenID Connect provider in the browser, then with
    /// its ID token, on a thread of its own.
    pub fn sign_in_with_provider(
        self: &Arc<Self>,
        address: String,
        provider: OidcProviderInfo,
        accept: Option<String>,
    ) {
        let role = Arc::clone(self);
        std::thread::spawn(move || {
            let browser = match role.client.oidc_browser(&provider) {
                Ok(browser) => browser,
                Err(e) => {
                    role.state.lock().expect("state").error = Some(e.to_string());
                    return;
                }
            };
            role.log(format!(
                "sign in with {} at {}",
                provider.name,
                browser.url()
            ));
            open_in_browser(browser.url());
            match browser.finish(Duration::from_secs(300)) {
                Ok(id_token) => {
                    let sign_in = SignIn::Oidc {
                        provider: provider.name.clone(),
                        id_token,
                    };
                    let _ = role.sign_in(&address, sign_in, accept.as_deref());
                }
                Err(e) => {
                    role.state.lock().expect("state").error =
                        Some(format!("{}: {e}", provider.name));
                }
            }
        });
    }

    /// Signs in (blocking).
    pub fn sign_in(
        self: &Arc<Self>,
        address: &str,
        sign_in: SignIn,
        accept: Option<&str>,
    ) -> Result<(), String> {
        self.disconnect();
        {
            let mut state = self.state.lock().expect("state");
            state.connecting = true;
            state.pending_trust = None;
        }
        let result = self.client.connect_account(address, &sign_in, accept);
        if let Err(ClientError::HostNotTrusted(host_id)) = &result {
            let mut state = self.state.lock().expect("state");
            state.connecting = false;
            state.pending_trust = Some(PendingTrust {
                address: address.to_owned(),
                fingerprint: windowcast_client::fingerprint(host_id),
                host_id: host_id.clone(),
                sign_in,
            });
            return Err("the host is not trusted yet".into());
        }
        self.connected(address, result)
    }

    /// Signs in again with what stopped at an unknown host, trusting it.
    pub fn trust_and_sign_in(self: &Arc<Self>, pending: PendingTrust) {
        self.sign_in_in_background(pending.address, pending.sign_in, Some(pending.host_id));
    }

    /// Takes over a session that just connected (or the error).
    fn connected(
        self: &Arc<Self>,
        address: &str,
        result: Result<ClientSession, ClientError>,
    ) -> Result<(), String> {
        let mut state = self.state.lock().expect("state");
        state.connecting = false;
        let session = match result {
            Ok(session) => Arc::new(session),
            Err(e) => {
                let message = format!("could not connect to {address}: {e}");
                state.error = Some(message.clone());
                return Err(message);
            }
        };
        session.set_rules(self.store.get().client.rules);
        session.set_follow_popups(self.settings().follow_popups);
        session.set_auto_switch(self.store.get().client.auto_switch);
        // The Windows stream window shows RDP windows' pictures.
        session.accept_pictures(cfg!(windows));
        state.generation += 1;
        state.session = Some(Arc::clone(&session));
        state.address = Some(address.to_owned());
        state.error = None;
        state.host_locked = false;
        state.remote_input_blocked = false;
        state.private_session = Default::default();
        state.private_refused = None;
        state.windows.clear();
        let generation = state.generation;
        drop(state);

        let host_id = session.host_id().to_owned();
        self.log(format!(
            "{} {address} (host {})",
            if session.paired() {
                "paired with"
            } else {
                "resumed with"
            },
            &host_id[..12.min(host_id.len())]
        ));
        if !self.overrides.lock().expect("overrides").guest {
            self.store.update(|config| {
                let saved = &mut config.client.saved;
                saved.retain(|host| host.host_id != host_id);
                saved.insert(
                    0,
                    SavedHost {
                        address: address.to_owned(),
                        host_id: host_id.clone(),
                    },
                );
            });
        }
        let _ = session.request_windows();
        let role = Arc::clone(self);
        std::thread::spawn(move || role.pump_events(session, generation));
        Ok(())
    }

    pub fn disconnect(&self) {
        #[cfg(windows)]
        self.microphone.lock().expect("microphone").take();
        let (session, mut streams) = {
            let mut state = self.state.lock().expect("state");
            state.generation += 1;
            state.address = None;
            (state.session.take(), std::mem::take(&mut state.streams))
        };
        for stream in streams.values_mut() {
            stream.close_window();
        }
        if let Some(session) = session {
            session.close();
            self.log("disconnected".into());
        }
    }

    pub fn forget(&self, host_id: &str) -> Result<(), String> {
        self.client.forget(host_id).map_err(|e| e.to_string())?;
        self.store
            .update(|config| config.client.saved.retain(|host| host.host_id != host_id));
        Ok(())
    }

    /// The session's events and round-trip pings, until it closes or is
    /// replaced; also stops streams whose window the user closed.
    fn pump_events(self: Arc<Self>, session: Arc<ClientSession>, generation: u64) {
        let mut last_ping = Instant::now() - Duration::from_secs(5);
        loop {
            if self.state.lock().expect("state").generation != generation {
                return;
            }
            if last_ping.elapsed() >= Duration::from_secs(1) {
                let _ = session.ping();
                last_ping = Instant::now();
            }
            self.stop_closed_windows(&session);
            let Some(event) = session.next_event(Duration::from_millis(250)) else {
                continue;
            };
            let mut state = self.state.lock().expect("state");
            if state.generation != generation {
                return;
            }
            match event {
                Event::Windows { windows } => state.windows = windows,
                Event::StreamStarted {
                    window,
                    backend,
                    codec,
                } => self.on_stream_started(state, &session, window, backend, codec),
                Event::CarrierStarted {
                    window,
                    generation,
                    backend,
                    codec,
                } => self.on_carrier_started(state, window, generation, backend, codec),
                Event::CarrierRefused {
                    window,
                    generation,
                    reason,
                } => self.on_carrier_refused(state, window, generation, &reason),
                Event::StreamRefused { window, reason } => {
                    if let Some(stream) = state.streams.get_mut(&window) {
                        stream.refused = Some(reason.clone());
                    }
                    drop(state);
                    self.log(format!("window {window}: refused: {reason}"));
                }
                Event::StreamStopped { window } => {
                    let stream = state.streams.remove(&window);
                    drop(state);
                    if let Some(mut stream) = stream {
                        stream.close_window();
                    }
                    self.log(format!("window {window}: stream stopped"));
                }
                // Each stream window takes the host's pointer from the
                // session itself (client-windows' cursor).
                Event::WindowResized { .. }
                | Event::WindowFocused { .. }
                | Event::Cursor { .. } => {}
                Event::HostState {
                    locked,
                    remote_input_blocked,
                    private_session,
                    private_session_reason,
                } => self.on_host_state(
                    state,
                    locked,
                    remote_input_blocked,
                    private_session,
                    private_session_reason,
                ),
                Event::PrivateSessionRefused {
                    reason,
                    password_needed,
                } => {
                    state.private_refused = Some((reason.clone(), password_needed));
                    drop(state);
                    self.log(format!("no private session: {reason}"));
                }
                Event::Clipboard { text } => state.clipboard = Some(text),
                Event::GamepadRumble {
                    pad,
                    strong,
                    weak,
                    duration_ms,
                } => windowcast_client_windows::gamepad::rumble(pad, strong, weak, duration_ms),
                Event::Compatibility {
                    window,
                    described,
                    refused,
                    ..
                } => self.on_compatibility(state, window, described, refused),
                // This app asks for no SSH certificates.
                Event::SshCertificate { .. } => {}
                Event::StreamQuality { window, quality } => {
                    if let Some(stream) = state.streams.get_mut(&window) {
                        stream.quality = Some(quality);
                    }
                }
                Event::Closed => {
                    windowcast_client_windows::gamepad::stop_rumble();
                    state.session = None;
                    state.host_locked = false;
                    state.remote_input_blocked = false;
                    let mut streams = std::mem::take(&mut state.streams);
                    state.error = Some("the host closed the session".into());
                    drop(state);
                    for stream in streams.values_mut() {
                        stream.close_window();
                    }
                    self.log("session closed".into());
                    return;
                }
            }
        }
    }

    fn on_stream_started(
        &self,
        mut state: MutexGuard<'_, State>,
        session: &Arc<ClientSession>,
        window: u64,
        backend: BackendKind,
        codec: Option<VideoCodec>,
    ) {
        let title = state
            .windows
            .iter()
            .find(|info| info.id.0 == window)
            .map_or_else(|| format!("window {window}"), |info| info.title.clone());
        let against = against_owner(&state, window);
        let guest_input = self.guest_sends_input(state.remote_input_blocked);
        let stream = state
            .streams
            .entry(window)
            .or_insert_with(|| Stream::new(None));
        stream.backend = Some(backend);
        stream.codec = codec;
        stream.refused = None;
        let line = format!(
            "{title}: streaming over {backend:?}{}",
            codec.map(|c| format!(" in {c:?}")).unwrap_or_default()
        );
        if backend == BackendKind::Rdp {
            self.open_window(
                session,
                stream,
                window,
                StreamSource::Pictures,
                (title, against),
            );
        } else if let Some(codec) = codec {
            self.open_window(
                session,
                stream,
                window,
                StreamSource::Video(codec),
                (title, against),
            );
        }
        if guest_input {
            stream.shared.send_input.store(true, Ordering::SeqCst);
        }
        drop(state);
        self.log(line);
    }

    fn on_carrier_started(
        &self,
        mut state: MutexGuard<'_, State>,
        window: u64,
        generation: u32,
        backend: BackendKind,
        codec: Option<VideoCodec>,
    ) {
        // The stream window shows it beside the current carrier
        // and swaps on its first picture.
        let source = match (backend, codec) {
            (BackendKind::Rdp, _) => Some(StreamSource::Pictures),
            (_, Some(codec)) => Some(StreamSource::Video(codec)),
            _ => None,
        };
        if let (Some(stream), Some(source)) = (state.streams.get_mut(&window), source) {
            #[cfg(windows)]
            if let Some(view) = &stream.window {
                view.switch_to(source, generation);
            }
            #[cfg(not(windows))]
            let _ = (source, generation);
            stream.backend = Some(backend);
            stream.codec = codec;
        }
        drop(state);
        self.log(format!("window {window}: switching to {backend:?}"));
    }

    fn on_carrier_refused(
        &self,
        state: MutexGuard<'_, State>,
        window: u64,
        generation: u32,
        reason: &str,
    ) {
        #[cfg(windows)]
        if let Some(view) = state.streams.get(&window).and_then(|s| s.window.as_ref()) {
            view.cancel_switch(generation);
        }
        #[cfg(not(windows))]
        let _ = generation;
        drop(state);
        self.log(format!("window {window}: no switch: {reason}"));
    }

    fn on_host_state(
        &self,
        mut state: MutexGuard<'_, State>,
        locked: bool,
        remote_input_blocked: bool,
        private_session: String,
        private_session_reason: Option<String>,
    ) {
        let lock_changed = state.host_locked != locked;
        state.host_locked = locked;
        state.remote_input_blocked = remote_input_blocked;
        // A guest window's input follows the host's word at once, both ways.
        if self.overrides.lock().expect("overrides").guest {
            let sends = self.guest_sends_input(remote_input_blocked);
            for stream in state.streams.values() {
                stream.shared.send_input.store(sends, Ordering::SeqCst);
            }
        }
        if private_session == "active" {
            state.private_refused = None;
        }
        let private_changed = state.private_session.0 != private_session;
        state.private_session = (private_session.clone(), private_session_reason);
        drop(state);
        if lock_changed {
            self.log(
                if locked {
                    "the host is locked; its windows keep streaming"
                } else {
                    "the host is unlocked"
                }
                .into(),
            );
        }
        if private_changed {
            self.log(format!("the host's private session: {private_session}"));
        }
    }

    fn on_compatibility(
        &self,
        mut state: MutexGuard<'_, State>,
        window: u64,
        described: Vec<String>,
        refused: Option<String>,
    ) {
        let on = !described.is_empty() || refused.is_some();
        if let Some(stream) = state.streams.get_mut(&window) {
            stream.compatibility = on.then(|| (described.clone(), refused.clone()));
        }
        drop(state);
        self.log(match (&refused, described.is_empty()) {
            (Some(reason), _) => {
                format!("window {window}: no compatibility mode: {reason}")
            }
            (None, true) => format!("window {window}: compatibility mode off"),
            (None, false) => format!(
                "window {window}: compatibility mode on: {}",
                described.join("; ")
            ),
        });
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn open_window(
        &self,
        session: &Arc<ClientSession>,
        stream: &mut Stream,
        window: u64,
        source: StreamSource,
        (title, against): (String, Option<Against>),
    ) {
        let config = self.settings();
        stream.close_window();
        stream.shared = Arc::default();
        stream
            .shared
            .send_input
            .store(config.send_input, Ordering::SeqCst);
        // Sound plays on Linux only for a guest window the user asked it
        // for (Windows plays what the host sends, as before).
        {
            let overrides = self.overrides.lock().expect("overrides");
            stream.shared.play_audio.store(
                overrides.guest && overrides.requested.audio,
                Ordering::SeqCst,
            );
        }
        // A popup, menu or dialog sits where it is on the host against its
        // owner's stream window; any other window by the settings.
        let placement = match against {
            Some(against) => Placement {
                fullscreen: false,
                display: None,
                at: Some(against.rect),
                owner: Some(against.owner),
            },
            None => Placement {
                fullscreen: config.fullscreen,
                display: (config.display > 0).then_some(config.display as u32),
                at: None,
                owner: None,
            },
        };
        stream.window = Some(windowcast_client_windows::open(
            Arc::clone(session),
            WindowId(window),
            source,
            title,
            placement,
            Arc::clone(&stream.shared),
        ));
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    fn open_window(
        &self,
        _: &Arc<ClientSession>,
        stream: &mut Stream,
        _: u64,
        _: StreamSource,
        _: (String, Option<Against>),
    ) {
        let _ = (Placement::default(), Ordering::SeqCst);
        let mut stats = stream.shared.stats.lock().expect("stats");
        stats.error = Some("this platform has no native stream window yet".into());
        stats.closed = true;
    }

    /// A stream whose window was closed (by the user, or an error) is
    /// stopped on the host.
    fn stop_closed_windows(&self, session: &ClientSession) {
        let closed: Vec<u64> = {
            let state = self.state.lock().expect("state");
            state
                .streams
                .iter()
                .filter(|(_, stream)| {
                    stream.backend.is_some() && stream.shared.stats.lock().expect("stats").closed
                })
                .map(|(window, _)| *window)
                .collect()
        };
        for window in closed {
            let stream = self.state.lock().expect("state").streams.remove(&window);
            if let Some(mut stream) = stream {
                if let Some(error) = stream.shared.stats.lock().expect("stats").error.clone() {
                    self.log(format!("window {window}: {error}"));
                }
                stream.close_window();
            }
            let _ = session.stop_window(WindowId(window));
        }
    }

    pub fn refresh(&self) -> Result<(), String> {
        self.session()?.request_windows().map_err(|e| e.to_string())
    }

    /// The codecs to ask for: the user's choice, or every codec this PC
    /// decodes, best first.
    pub fn codecs(&self) -> Vec<VideoCodec> {
        let decodable = windowcast_client_windows::decodable();
        match self.settings().codec.as_str() {
            "H264" => vec![VideoCodec::H264],
            "H265" => vec![VideoCodec::H265],
            "Av1" => vec![VideoCodec::Av1],
            _ if decodable.is_empty() => vec![VideoCodec::H264],
            _ => decodable,
        }
    }

    /// Streams `window`. The backend comes from the user's rules, then the
    /// defaults.
    pub fn start_stream(&self, window: u64) -> Result<(), String> {
        let session = self.session()?;
        {
            let mut state = self.state.lock().expect("state");
            let rules = self.store.get().client.rules;
            let requested = state
                .windows
                .iter()
                .find(|info| info.id.0 == window)
                .map(|info| selection::choose_backend(info, &rules));
            if let Some(mut old) = state.streams.insert(window, Stream::new(requested)) {
                old.close_window();
            }
        }
        let limits = self.limits_for(window);
        if limits != StreamLimits::default() {
            session
                .set_stream_limits(WindowId(window), limits)
                .map_err(|e| e.to_string())?;
        }
        session
            .start_window(WindowId(window), &self.codecs())
            .map_err(|e| e.to_string())
    }

    fn app_id(&self, window: u64) -> Option<String> {
        let state = self.state.lock().expect("state");
        state
            .windows
            .iter()
            .find(|info| info.id.0 == window)
            .map(|info| info.app_id.clone())
    }

    /// The user's ceilings for `window`'s app.
    fn limits_for(&self, window: u64) -> StreamLimits {
        let Some(app_id) = self.app_id(window) else {
            return StreamLimits::default();
        };
        self.store
            .get()
            .client
            .limits
            .iter()
            .find(|l| l.app_id == app_id)
            .map(|l| l.limits)
            .unwrap_or_default()
    }

    /// Sets the user's ceilings for `window`'s app: saved, and sent to the
    /// running stream at once.
    pub fn set_limits(&self, window: u64, limits: StreamLimits) {
        if let Some(app_id) = self.app_id(window) {
            self.store.update(|config| {
                let saved = &mut config.client.limits;
                saved.retain(|l| l.app_id != app_id);
                if limits != StreamLimits::default() {
                    saved.push(AppLimits { app_id, limits });
                }
            });
        }
        if let Ok(session) = self.session() {
            let _ = session.set_stream_limits(WindowId(window), limits);
        }
    }

    /// Switches a streaming window to `backend` without closing its
    /// window (docs/BACKENDS.md, "One window, any carrier").
    pub fn switch_stream(&self, window: u64, backend: BackendKind) -> Result<(), String> {
        let codecs = self.codecs();
        self.session()?
            .switch_window(WindowId(window), backend, &codecs)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn stop_stream(&self, window: u64) -> Result<(), String> {
        let stream = self.state.lock().expect("state").streams.remove(&window);
        if let Some(mut stream) = stream {
            stream.close_window();
        }
        self.session()?
            .stop_window(WindowId(window))
            .map_err(|e| e.to_string())
    }

    /// Sets (or with `None` clears) the user's backend rule for one app.
    pub fn set_rule(&self, app_id: &str, backend: Option<BackendKind>) {
        self.store.update(|config| {
            let rules = &mut config.client.rules;
            rules.retain(|rule| {
                !rule
                    .when
                    .app_id
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(app_id))
            });
            if let Some(backend) = backend {
                rules.push(BackendRule {
                    when: WindowMatch {
                        app_id: Some(app_id.to_owned()),
                        ..Default::default()
                    },
                    backend,
                });
            }
        });
        if let Ok(session) = self.session() {
            session.set_rules(self.store.get().client.rules);
        }
    }

    /// Whether a streamed window's dialogs, popups and menus open in
    /// windows of their own as they appear: kept, and applied now.
    pub fn set_follow_popups(&self, on: bool) {
        self.store.update(|config| config.client.follow_popups = on);
        if let Ok(session) = self.session() {
            session.set_follow_popups(on);
        }
    }

    /// Whether carriers switch by themselves: kept, and applied now.
    pub fn set_auto_switch(&self, on: bool) {
        self.store.update(|config| config.client.auto_switch = on);
        if let Ok(session) = self.session() {
            session.set_auto_switch(on);
        }
    }

    pub fn auto_switch(&self) -> bool {
        self.store.get().client.auto_switch
    }

    pub fn follow_popups(&self) -> bool {
        self.store.get().client.follow_popups
    }

    /// Whether this client sends its microphone.
    pub fn microphone_on(&self) -> bool {
        #[cfg(windows)]
        {
            self.microphone.lock().expect("microphone").is_some()
        }
        #[cfg(not(windows))]
        false
    }

    /// Starts or stops sending this PC's microphone to the host.
    pub fn set_microphone(&self, on: bool) {
        *self.microphone_error.lock().expect("microphone error") = None;
        #[cfg(windows)]
        {
            let mut microphone = self.microphone.lock().expect("microphone");
            if !on {
                microphone.take();
                return;
            }
            let started = self
                .session()
                .and_then(windowcast_client_windows::Microphone::start);
            match started {
                Ok(started) => *microphone = Some(started),
                Err(e) => *self.microphone_error.lock().expect("microphone error") = Some(e),
            }
        }
        #[cfg(not(windows))]
        if on {
            *self.microphone_error.lock().expect("microphone error") =
                Some("this platform cannot send its microphone yet".into());
        }
    }

    pub fn microphone_error(&self) -> Option<String> {
        #[cfg(windows)]
        {
            let mut microphone = self.microphone.lock().expect("microphone");
            if let Some(e) = microphone.as_mut().and_then(|m| m.failed()) {
                *self.microphone_error.lock().expect("microphone error") = Some(e);
                microphone.take();
            }
        }
        self.microphone_error
            .lock()
            .expect("microphone error")
            .clone()
    }

    pub fn muted(&self, window: u64) -> bool {
        self.state
            .lock()
            .expect("state")
            .streams
            .get(&window)
            .is_some_and(|stream| stream.shared.muted.load(Ordering::SeqCst))
    }

    pub fn set_muted(&self, window: u64, muted: bool) {
        if let Some(stream) = self.state.lock().expect("state").streams.get(&window) {
            stream.shared.muted.store(muted, Ordering::SeqCst);
        }
    }

    pub fn set_send_input(&self, on: bool) {
        self.store.update(|config| config.client.send_input = on);
        for stream in self.state.lock().expect("state").streams.values() {
            stream.shared.send_input.store(on, Ordering::SeqCst);
        }
    }

    /// Puts a streamed window in compatibility mode, or takes it out.
    pub fn set_compatibility(&self, window: u64, on: bool) -> Result<(), String> {
        self.session()?
            .set_compatibility(windowcast_protocol::WindowId(window), on)
            .map_err(|e| e.to_string())
    }

    /// Starts or ends a private session on the host, with the host user's
    /// Windows password when the host asked for it.
    pub fn private_session(&self, start: bool, password: Option<&str>) -> Result<(), String> {
        self.state.lock().expect("state").private_refused = None;
        self.session()?
            .private_session(start, password)
            .map_err(|e| e.to_string())
    }

    pub fn set_clipboard(&self, text: &str) -> Result<(), String> {
        self.session()?
            .set_clipboard(text)
            .map_err(|e| e.to_string())
    }

    pub fn snapshot(&self) -> ClientSnapshot {
        let client = self.store.get().client;
        let (rules, saved_limits) = (client.rules, client.limits);
        let state = self.state.lock().expect("state");
        let session = state.session.as_ref();
        let windows = state
            .windows
            .iter()
            .map(|info| {
                let stream = state.streams.get(&info.id.0);
                ClientWindow {
                    default_backend: selection::choose_backend(info, &[]),
                    rule: rules
                        .iter()
                        .find(|rule| rule.when.app_id.is_some() && rule.when.matches(info))
                        .map(|rule| rule.backend),
                    streaming: stream.is_some_and(|s| s.refused.is_none()),
                    refused: stream.and_then(|s| s.refused.clone()),
                    info: info.clone(),
                }
            })
            .collect();
        let streams = state
            .streams
            .iter()
            .map(|(window, stream)| ClientStream {
                window: *window,
                title: state
                    .windows
                    .iter()
                    .find(|info| info.id.0 == *window)
                    .map_or_else(|| format!("window {window}"), |info| info.title.clone()),
                requested: stream.requested,
                backend: stream.backend,
                codec: stream.codec,
                stats: stream.shared.stats.lock().expect("stats").clone(),
                quality: stream.quality,
                compatibility: stream.compatibility.clone(),
                limits: state
                    .windows
                    .iter()
                    .find(|info| info.id.0 == *window)
                    .and_then(|info| saved_limits.iter().find(|l| l.app_id == info.app_id))
                    .map(|l| l.limits)
                    .unwrap_or_default(),
            })
            .collect();
        ClientSnapshot {
            identity: self.client.peer_id(),
            address: state.address.clone(),
            host_id: session.map(|s| s.host_id().to_owned()),
            paired: session.is_some_and(|s| s.paired()),
            features_off: session.map(|s| s.features_off()).unwrap_or_default(),
            rtt_ms: session
                .and_then(|s| s.round_trip())
                .map(|d| d.as_secs_f64() * 1000.0),
            connecting: state.connecting,
            error: state.error.clone(),
            host_locked: state.host_locked,
            remote_input_blocked: state.remote_input_blocked,
            private_session: state.private_session.clone(),
            private_refused: state.private_refused.clone(),
            windows,
            streams,
            log: state.log.iter().cloned().collect(),
            clipboard: state.clipboard.clone(),
            sign_in_options: state.sign_in_options.clone(),
            pending_trust: state.pending_trust.clone(),
        }
    }

    /// Whether a stream is live, for a command-line stream that ends when
    /// its window closes.
    pub fn streaming(&self) -> bool {
        self.state
            .lock()
            .expect("state")
            .streams
            .values()
            .any(|stream| stream.refused.is_none())
    }

    /// Waits up to `timeout` for the host's window list and returns it.
    pub fn wait_for_windows(&self, timeout: Duration) -> Vec<WindowInfo> {
        let start = Instant::now();
        loop {
            let windows = self.state.lock().expect("state").windows.clone();
            if !windows.is_empty() || start.elapsed() >= timeout {
                return windows;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Opens `url` in the user's browser.
fn open_in_browser(url: &str) {
    #[cfg(windows)]
    let opened = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(not(windows))]
    let opened = std::process::Command::new("xdg-open").arg(url).spawn();
    if let Err(e) = opened {
        eprintln!("could not open a browser ({e}); open {url}");
    }
}
