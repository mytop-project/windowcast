//! The host side of the windowcast library: everything a host agent does
//! that is not specific to its operating system. An agent implements
//! [`WindowSource`] (list windows, capture and encode one) and calls
//! [`run`]; this crate does the rest: listening, pairing by PIN and the
//! PIN lockout, the trusted-client list, answering window lists, choosing
//! each stream's backend and codec, attaching window tracks and feeding
//! them frames, and keyframe requests. A host application watches and
//! steers a running host through [`HostControl`]: the PIN, the trusted
//! clients, account sign-in and the devices registered by it
//! (docs/ACCOUNTS.md), who is connected and what each stream is doing.

mod admission;
pub mod audio;

/// The start-up check of the shared identity library every host program links (mytop-project/tracker#1035).
pub use onii_windowcast_rs::library_problem;
pub mod chat;
pub mod command;
pub mod compat;
pub mod files;
pub mod gamepad;
pub mod quality;
pub mod remote;
pub mod video;
pub mod watch;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use admission::{Admission, AdmissionLease};
pub use admission::{GrantValidator, StreamGrant};
use bytes::Bytes;
use onii_windowcast_rs::{Identity, PeerId, TrustStore};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use windowcast_accounts::{Account, Accounts, Decision, Registration, Registrations};
use windowcast_protocol::selection;
use windowcast_protocol::{AccountCredential, OidcProviderInfo, SignInMethod};
use windowcast_protocol::{
    BackendKind, ControlMessage, HostState, InputEvent, PointerButton, StreamBackend, StreamLimits,
    StreamOptions, StreamQuality, StreamTarget, TouchPhase, VideoCodec, WindowId, WindowInfo,
};
use windowcast_transport::remote::RemotePeers;
use windowcast_transport::{
    accept, is_keyframe, AccountGate, AudioTrack, HostCredential, Session, TransportError,
    WindowTrack,
};

/// The default signaling address.
pub const DEFAULT_LISTEN: &str = "0.0.0.0:47100";

/// Failed pairing attempts before the PIN is withdrawn, and how long the
/// host waits before it shows a new one. SPAKE2 allows one PIN guess per
/// connection; this caps the rate too, so a LAN peer cannot walk the PIN
/// space (three guesses a minute at most).
const MAX_PAIRING_FAILURES: u32 = 3;
const PAIRING_LOCKOUT: Duration = Duration::from_secs(60);

/// Failed account sign-ins within [`SIGN_IN_LOCKOUT`] before the host
/// refuses every sign-in for that long: a password guesser gets a handful
/// of tries a minute, whoever they try.
const MAX_SIGN_IN_FAILURES: u32 = 5;
const SIGN_IN_LOCKOUT: Duration = Duration::from_secs(60);

/// Why a private session did not start or end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateRefusal {
    pub reason: String,
    /// Asking again with the user's Windows password may work.
    pub password_needed: bool,
}

impl PrivateRefusal {
    pub fn new(reason: impl Into<String>) -> Self {
        PrivateRefusal {
            reason: reason.into(),
            password_needed: false,
        }
    }
}

/// Lets go of the compatibility mode a session held when it ends.
struct CompatSession {
    compat: Arc<compat::Compatibility>,
    serial: u64,
}

impl Drop for CompatSession {
    fn drop(&mut self) {
        self.compat.session_ended(self.serial);
    }
}

/// Ends the private session a client started when its session ends.
struct EndPrivate {
    source: Arc<dyn WindowSource>,
    started: Arc<AtomicBool>,
}

impl Drop for EndPrivate {
    fn drop(&mut self) {
        if self.started.swap(false, Ordering::SeqCst) {
            let source = Arc::clone(&self.source);
            std::thread::spawn(move || {
                if let Err(e) = source.set_private_session(false, None) {
                    eprintln!("could not end the private session: {}", e.reason);
                }
            });
        }
    }
}

/// The host's pointer at one moment ([`WindowSource::cursor`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorState {
    pub position: (i32, i32),
    pub visible: bool,
    pub shape: u64,
}

/// One encoded access unit from a [`FrameSource`].
pub struct EncodedFrame {
    /// Annex-B for H.264/H.265, low-overhead OBUs for AV1.
    pub data: Vec<u8>,
    /// How long the frame is shown.
    pub duration: Duration,
    /// Set on the first frame at a new picture size (and on the first
    /// frame of all); the client is told before the frame is sent.
    pub size: Option<(u32, u32)>,
}

/// What an agent provides: its windows, and a capture-plus-encoder per
/// streamed window.
pub trait WindowSource: Send + Sync + 'static {
    /// The windows open right now. Each carries its content hint
    /// ([`selection::classify`]).
    fn list_windows(&self) -> Vec<WindowInfo>;

    /// Codecs this host can encode, most preferred first.
    fn encoders(&self) -> Vec<VideoCodec>;

    /// Backends this host can serve. Native is always available.
    fn backends(&self) -> Vec<BackendKind> {
        vec![BackendKind::Native]
    }

    /// Starts capturing and encoding `window` in `codec`. The error text is
    /// passed to the client as the refusal reason.
    fn open(&self, window: WindowId, codec: VideoCodec) -> Result<Box<dyn FrameSource>, String>;

    /// The desktop backend: `window` cut out of a capture of the whole
    /// screen it is on, so whatever covers it shows too. Only asked of
    /// hosts that list [`BackendKind::Desktop`] in [`Self::backends`].
    fn open_desktop(
        &self,
        _window: WindowId,
        _codec: VideoCodec,
    ) -> Result<Box<dyn FrameSource>, String> {
        Err("this host does not capture whole screens".into())
    }

    /// Hands `window` to a backend with its own connection (RDP): starts
    /// serving it for one client and says where and how to log in. Only
    /// asked for kinds in [`Self::backends`] that send nothing on the
    /// session. Dropping the [`Handoff`] stops serving.
    fn handoff(&self, _kind: BackendKind, _window: WindowId) -> Option<Result<Handoff, String>> {
        None
    }

    /// `window`'s pictures as captured, unencoded, for backends that
    /// encode their own way (RDP's bitmap codecs). `None` when this host
    /// cannot hand out raw pictures.
    fn open_pictures(&self, _window: WindowId) -> Option<Result<Box<dyn PictureSource>, String>> {
        None
    }

    /// The sound `window` makes (its application's), streamed beside its
    /// picture. `None` when this host captures no window audio.
    fn open_audio(&self, _window: WindowId) -> Option<Result<Box<dyn audio::AudioSource>, String>> {
        None
    }

    /// Mixed playback for an explicitly admitted whole display. Separate
    /// from window audio so a restricted game grant cannot select it.
    fn open_display_audio(
        &self,
        _display: WindowId,
    ) -> Option<Result<Box<dyn audio::AudioSource>, String>> {
        None
    }

    /// The host's virtual microphone, which a client's microphone plays
    /// into. `None` when this host has none.
    fn microphone(&self) -> Option<Result<Box<dyn audio::MicrophoneSink>, String>> {
        None
    }

    /// Delivers one input event. `focus` is the session's input focus: the
    /// last streamed window an event named, where keys and text go. Called
    /// on the session's input thread, in order. Gamepad events go to
    /// [`WindowSource::gamepads`] instead.
    fn input(&self, _event: &InputEvent, _focus: Option<WindowId>) {}

    /// Whether this source allows the host to enqueue remote input events.
    fn accepts_remote_input(&self) -> bool {
        true
    }

    /// Whether a window may be put in compatibility mode, which hands its
    /// input to other programs. Never while remote input is refused.
    fn allows_compatibility(&self) -> bool {
        self.accepts_remote_input()
    }

    /// Virtual gamepads for one session, made on its input thread when its
    /// first gamepad event arrives. `None` when this host has none.
    fn gamepads(&self) -> Option<Result<Box<dyn gamepad::GamepadSink>, String>> {
        None
    }

    /// The clipboard's text and a counter that changes whenever the
    /// clipboard does; `None` when this host does not share its clipboard.
    fn clipboard(&self) -> Option<(u64, String)> {
        None
    }

    /// The pointer now: where it is on the host's desktop (the pixels
    /// window positions use), whether it shows, and its shape's id. `None`
    /// when this host does not hand out its pointer (its captures then
    /// draw it).
    fn cursor(&self) -> Option<CursorState> {
        None
    }

    /// The pointer shape `shape` names ([`Self::cursor`]).
    fn cursor_image(&self, _shape: u64) -> Option<windowcast_protocol::CursorImage> {
        None
    }

    /// Replaces the clipboard's text with the client's.
    fn set_clipboard(&self, _text: &str) {}

    /// The host computer's state (locked or not, its private session),
    /// sent to clients when it changes. Asked every [`WINDOWS_POLL`] on a
    /// blocking thread.
    fn host_state(&self) -> HostState {
        HostState::default()
    }

    /// Starts or ends a private session (docs/BACKENDS.md, "A private
    /// session"), on a blocking thread. `password` is the Windows password
    /// of the user the host runs as, when the client gave one. The new
    /// state reaches clients through [`Self::host_state`].
    fn set_private_session(
        &self,
        _start: bool,
        _password: Option<&str>,
    ) -> Result<(), PrivateRefusal> {
        Err(PrivateRefusal::new("this host has no private session"))
    }
}

/// A window being served by a backend with its own connection: where the
/// client logs in ([`HandoffTarget`], its address left empty for "the
/// host's"), and whatever keeps the serving going until dropped.
pub struct Handoff {
    pub target: windowcast_protocol::HandoffTarget,
    pub guard: Box<dyn Send>,
}

/// One captured picture: BGRA, rows from the top, `stride` bytes apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub data: Vec<u8>,
}

/// A running capture of one window's pictures. Runs on its own thread.
pub trait PictureSource: Send {
    /// Blocks until the next picture, paced by the source. `None` ends the
    /// capture (the window went away).
    fn next_picture(&mut self) -> Option<Picture>;
}

/// A running capture and encoder for one window. Runs on its own thread.
pub trait FrameSource: Send {
    /// Blocks until the next frame is encoded, paced by the source. With
    /// `keyframe` set, that frame must be a keyframe with its parameter
    /// sets. `None` ends the stream (the window closed).
    fn next_frame(&mut self, keyframe: bool) -> Option<EncodedFrame>;

    /// Like `next_frame`, with a stop signal for backends that poll for pictures.
    fn next_frame_until(&mut self, keyframe: bool, _stop: &AtomicBool) -> Option<EncodedFrame> {
        self.next_frame(keyframe)
    }

    /// The encoder in use, for people watching the host (e.g. "NVIDIA
    /// HEVC Encoder MFT"). Asked again whenever the picture size changes.
    fn describe(&self) -> String {
        String::new()
    }

    /// The frame rate the host's settings give this stream.
    fn frame_rate(&self) -> u32 {
        30
    }

    /// Holds the encoder to `quality` from the next picture on (adaptive
    /// quality, [`quality`]): below its own bitrate and frame rate, and
    /// the picture scaled down. A source that cannot adapt ignores it.
    fn set_quality(&mut self, _quality: quality::Quality) {}
}

pub struct HostConfig {
    /// Signaling address, `ADDR:PORT`.
    pub listen: String,
    /// Whether a PIN is shown for new clients to pair.
    pub pairing: bool,
    /// Where the host's identity and trusted-client list live.
    pub data_dir: PathBuf,
}

/// The host's pairing PIN, withdrawn after repeated failures and re-issued
/// after the lockout. Shown on standard output, the one place a host shows
/// it today; a tray app (#116) will read it from here.
struct Pairing {
    pin: Mutex<Option<String>>,
    failures: AtomicU32,
}

impl Pairing {
    fn new(open: bool) -> Arc<Self> {
        let pairing = Arc::new(Pairing {
            pin: Mutex::new(None),
            failures: AtomicU32::new(0),
        });
        if open {
            let pin = onii_windowcast_rs::generate_pin();
            show_pin(&pin);
            *pairing.pin.try_lock().expect("new pairing state") = Some(pin);
        } else {
            println!("pairing closed; only clients paired earlier can connect");
        }
        pairing
    }

    async fn current(&self) -> Option<String> {
        self.pin.lock().await.clone()
    }

    /// Shows a new PIN, replacing any current one.
    async fn reopen(&self) -> String {
        let pin = onii_windowcast_rs::generate_pin();
        show_pin(&pin);
        *self.pin.lock().await = Some(pin.clone());
        self.failures.store(0, Ordering::SeqCst);
        pin
    }

    async fn paired(&self) {
        *self.pin.lock().await = None;
        self.failures.store(0, Ordering::SeqCst);
    }

    /// Counts a failed attempt; the third withdraws the PIN, and a new one
    /// is shown after [`PAIRING_LOCKOUT`].
    async fn failed(self: &Arc<Self>) {
        let mut pin = self.pin.lock().await;
        if pin.is_none() {
            return;
        }
        let failures = self.failures.fetch_add(1, Ordering::SeqCst) + 1;
        if failures < MAX_PAIRING_FAILURES {
            return;
        }
        *pin = None;
        eprintln!(
            "pairing paused after {failures} failed attempts; a new PIN follows in {} s",
            PAIRING_LOCKOUT.as_secs()
        );
        let pairing = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(PAIRING_LOCKOUT).await;
            let new_pin = onii_windowcast_rs::generate_pin();
            show_pin(&new_pin);
            *pairing.pin.lock().await = Some(new_pin);
            pairing.failures.store(0, Ordering::SeqCst);
        });
    }
}

fn show_pin(pin: &str) {
    println!("pairing PIN (enter this on the client): {pin}");
}

/// A connected client, as a host application shows it.
#[derive(Debug, Clone)]
pub struct ClientStatus {
    pub peer: PeerId,
    pub address: String,
    pub since: Instant,
    /// The account the device acts for; `None` for a PIN-paired device.
    pub account: Option<Account>,
}

/// One live stream and its counters since it started. Rates are the
/// watcher's to work out: sample twice and divide by the time between.
#[derive(Debug, Clone)]
pub struct StreamStatus {
    pub peer: PeerId,
    pub window: WindowId,
    /// The backend the client asked for.
    pub requested: BackendKind,
    /// The backend serving it.
    pub backend: BackendKind,
    pub codec: VideoCodec,
    /// [`FrameSource::describe`].
    pub encoder: String,
    pub size: Option<(u32, u32)>,
    pub frames: u64,
    pub keyframes: u64,
    pub bytes: u64,
    /// Keyframes the client asked for (lost packets, a decoder behind).
    pub keyframe_requests: u64,
    /// Opus packets sent; `None` when the stream has no audio.
    pub audio_packets: Option<u64>,
    /// What adaptive quality holds the stream to, and the network it sees.
    pub quality: StreamQuality,
    pub since: Instant,
}

/// A running host, seen and steered by the application around it: its
/// identity, the pairing PIN, the clients it trusts, who is connected and
/// what each stream is doing. [`run`] and [`serve`] make one of their own;
/// an application opens one with [`HostControl::open`] and passes it to
/// [`serve_with`].
pub struct HostControl {
    identity: Identity,
    trust: Mutex<TrustStore>,
    trust_path: PathBuf,
    pairing: Arc<Pairing>,
    admission: std::sync::Mutex<Admission>,
    streams: std::sync::Mutex<HashMap<u64, StreamStatus>>,
    commands: command::StatusMap,
    command_authorizer: std::sync::RwLock<Arc<dyn command::CommandAuthorizer>>,
    /// Serves launches as RemoteApps; `None` starts every launch here.
    remote_apps: std::sync::RwLock<Option<Arc<dyn command::RemoteApps>>>,
    /// The folders clients may transfer files in; none until the
    /// application sets them.
    file_shares: std::sync::RwLock<Arc<files::Shares>>,
    /// Chat and notices; none until the application sets a hub.
    chat: std::sync::RwLock<Option<Arc<chat::ChatHub>>>,
    /// The name this host announces itself with on the local network; `None` (the
    /// default) announces nothing.
    announce: std::sync::RwLock<Option<String>>,
    /// Windows in compatibility mode and the endpoints the host has.
    compat: Arc<compat::Compatibility>,
    serial: AtomicU64,
    command_serial: Arc<AtomicU64>,
    /// The clients' discovery IDs, for reaching them away from the LAN.
    remote_peers: RemotePeers,
    /// This host's own; `None` if its certificate could not be made.
    discovery_id: Option<String>,
    /// Account sign-in; `None` while it is off.
    accounts: std::sync::RwLock<Option<Arc<Accounts>>>,
    registrations: std::sync::Mutex<Registrations>,
    /// The application's window limits per device ([`Self::limit_device`]).
    device_limits: std::sync::Mutex<HashMap<PeerId, Vec<String>>>,
    data_dir: PathBuf,
    sign_ins: Arc<SignInThrottle>,
}

/// Counts failed sign-ins and shuts sign-in for a while after too many.
#[derive(Default)]
struct SignInThrottle {
    state: std::sync::Mutex<(u32, Option<Instant>, Option<Instant>)>,
}

impl SignInThrottle {
    fn locked(&self) -> bool {
        let state = self.state.lock().expect("sign-in throttle");
        state.2.is_some_and(|until| Instant::now() < until)
    }

    fn failed(&self) {
        let mut state = self.state.lock().expect("sign-in throttle");
        let now = Instant::now();
        let (count, since, until) = &mut *state;
        if since.is_none_or(|since| now.duration_since(since) > SIGN_IN_LOCKOUT) {
            *count = 0;
            *since = Some(now);
        }
        *count += 1;
        if *count >= MAX_SIGN_IN_FAILURES {
            eprintln!(
                "sign-in paused for {} s after {count} failures",
                SIGN_IN_LOCKOUT.as_secs()
            );
            *until = Some(now + SIGN_IN_LOCKOUT);
            *count = 0;
            *since = None;
        }
    }
}

/// The host's account checks as signaling asks for them: blocking checks
/// (PAM, LDAP, an OIDC provider's keys) on a blocking thread, then the
/// host's policy, with every failure counted.
struct Gate {
    accounts: Arc<Accounts>,
    throttle: Arc<SignInThrottle>,
}

#[async_trait::async_trait]
impl AccountGate for Gate {
    fn offer(&self) -> (Vec<SignInMethod>, Vec<OidcProviderInfo>, Option<String>) {
        self.accounts.offer()
    }

    async fn check(&self, client: PeerId, credential: AccountCredential) -> Option<Account> {
        if self.throttle.locked() {
            eprintln!("{client}: sign-in refused while paused");
            return None;
        }
        let accounts = Arc::clone(&self.accounts);
        let checked = tokio::task::spawn_blocking(move || {
            let account = accounts
                .check(&credential, &client)
                .map_err(|e| e.to_string())?;
            if accounts.admits(Some(&account)) {
                Ok(account)
            } else {
                Err(format!("policy does not admit {}", account.name))
            }
        })
        .await;
        match checked {
            Ok(Ok(account)) => Some(account),
            Ok(Err(reason)) => {
                eprintln!("{client}: sign-in refused: {reason}");
                self.throttle.failed();
                None
            }
            Err(_) => None,
        }
    }
}

impl HostControl {
    /// Loads (or creates) the host's identity and trusted-client list from
    /// `config.data_dir`, and opens pairing if `config.pairing` says so.
    pub fn open(config: &HostConfig) -> std::io::Result<Arc<Self>> {
        std::fs::create_dir_all(&config.data_dir)?;
        let identity = Identity::load_or_generate(
            &config.data_dir.join(onii_windowcast_rs::HOST_IDENTITY_FILE),
        )
        .map_err(std::io::Error::other)?;
        let trust_path = config.data_dir.join(onii_windowcast_rs::HOST_TRUST_FILE);
        let trust = TrustStore::load(&trust_path).map_err(std::io::Error::other)?;
        println!("host identity: {}", identity.peer_id());
        let discovery_id = windowcast_transport::remote::discovery_id(&identity).ok();
        Ok(Arc::new(HostControl {
            identity,
            trust: Mutex::new(trust),
            trust_path,
            pairing: Pairing::new(config.pairing),
            admission: Default::default(),
            streams: Default::default(),
            commands: Default::default(),
            command_authorizer: std::sync::RwLock::new(Arc::new(command::PairedDevices)),
            remote_apps: std::sync::RwLock::new(None),
            file_shares: std::sync::RwLock::new(Arc::new(files::Shares::default())),
            chat: std::sync::RwLock::new(None),
            announce: std::sync::RwLock::new(None),
            compat: Arc::default(),
            serial: AtomicU64::new(1),
            command_serial: Arc::new(AtomicU64::new(1)),
            remote_peers: RemotePeers::load(&config.data_dir.join("remote-peers.json")),
            discovery_id,
            accounts: std::sync::RwLock::new(None),
            registrations: std::sync::Mutex::new(Registrations::load(
                &config.data_dir.join("agent-registrations.json"),
            )),
            data_dir: config.data_dir.clone(),
            sign_ins: Arc::default(),
            device_limits: std::sync::Mutex::default(),
        }))
    }

    /// Turns account sign-in on with `config` (local accounts kept in the
    /// host's data folder), or off with `None`. Devices registered earlier
    /// stay registered, and connect while sign-in is on.
    pub fn set_accounts(&self, config: Option<windowcast_accounts::Config>) -> std::io::Result<()> {
        let accounts = match config {
            Some(config) => Some(Arc::new(
                Accounts::open(config, &self.data_dir).map_err(std::io::Error::other)?,
            )),
            None => None,
        };
        *self.accounts.write().expect("accounts") = accounts;
        Ok(())
    }

    /// The host's accounts while sign-in is on: its local accounts, its
    /// configuration and policy.
    pub fn accounts(&self) -> Option<Arc<Accounts>> {
        self.accounts.read().expect("accounts").clone()
    }

    /// The devices registered by account sign-ins, unexpired.
    pub fn registered(&self) -> Vec<(PeerId, Registration)> {
        self.registrations
            .lock()
            .expect("registrations")
            .active()
            .map(|(peer, registration)| (peer, registration.clone()))
            .collect()
    }

    /// Forgets a registered device: it has to sign in again.
    pub fn unregister(&self, peer: &PeerId) -> std::io::Result<()> {
        self.registrations
            .lock()
            .expect("registrations")
            .remove(peer)
    }

    /// The account a device acts for: its registration, while sign-in is
    /// on and the account still exists. `None` for a PIN-paired device (or
    /// one whose account is gone). The command stream's authorizer
    /// (mytop-project/tracker#444) asks this for a session's peer.
    pub fn account_of(&self, peer: &PeerId) -> Option<Account> {
        let accounts = self.accounts()?;
        let account = self
            .registrations
            .lock()
            .expect("registrations")
            .get(peer)?
            .account
            .clone();
        (account.provider != "local" || accounts.local().active(&account.name)).then_some(account)
    }

    /// What policy lets the device `peer` do on this host, with the
    /// application's own limit for that device ([`Self::limit_device`]).
    pub fn decision(&self, peer: &PeerId) -> Decision {
        self.decision_for(peer, self.account_of(peer).as_ref())
    }

    fn decision_for(&self, peer: &PeerId, account: Option<&Account>) -> Decision {
        let decided = match self.accounts() {
            Some(accounts) => accounts.decide(account),
            None => windowcast_accounts::Policy::default().decide(None, ""),
        };
        let limit = self
            .device_limits
            .lock()
            .expect("device limits")
            .get(peer)
            .cloned();
        match limit {
            Some(globs) => decided.limited_to(&globs),
            None => decided,
        }
    }

    /// Limits the device `peer` to the windows `globs` match (app id or
    /// title), on top of the policy (mytop-project/tracker#116): a host
    /// application lets a handheld see only the game it started. Empty
    /// takes the limit away. Sessions that start after it use it.
    pub fn limit_device(&self, peer: PeerId, globs: Vec<String>) {
        let mut limits = self.device_limits.lock().expect("device limits");
        if globs.is_empty() {
            limits.remove(&peer);
        } else {
            limits.insert(peer, globs);
        }
    }

    /// Set the embedding application's *streaming* grants, independently of device
    /// pairing and account permissions. `None` preserves standalone behavior;
    /// `Some(empty)` admits nobody. Apply the initial map before starting a listener.
    /// Replacing/removing a grant disconnects that device's existing sessions.
    /// The grants are in memory for this host instance only and never modify shared
    /// trust. Restricted sessions offer native window streaming and its input/audio,
    /// not command channels, clipboard, microphone or compatibility handoffs.
    pub fn set_stream_grants(&self, grants: Option<HashMap<PeerId, StreamGrant>>) {
        self.admission.lock().expect("admission").set_grants(grants);
    }

    /// Replace the embedded map and its persisted-consent check together.
    /// The validator must be bounded and must not call back into HostControl.
    /// Admission checks it both before and after authenticating a viewer.
    pub fn set_validated_stream_grants(
        &self,
        grants: HashMap<PeerId, StreamGrant>,
        validator: GrantValidator,
    ) {
        self.admission
            .lock()
            .expect("admission")
            .set_validated_grants(Some(grants), Some(validator));
    }

    fn admits_stream_peer(&self, peer: &PeerId) -> bool {
        self.admission
            .lock()
            .expect("admission")
            .scope(peer)
            .is_some()
    }

    /// The devices that may resume: pinned by PIN pairing, or registered
    /// to an account that still exists while sign-in is on; either way
    /// admitted by the host's policy.
    async fn admitted(&self) -> TrustStore {
        let mut admitted = TrustStore::default();
        let pinned: Vec<PeerId> = self.reload_trust().await.peers();
        let registered: Vec<PeerId> = match self.accounts() {
            Some(_) => self
                .registered()
                .into_iter()
                .map(|(peer, _)| peer)
                .collect(),
            None => Vec::new(),
        };
        for peer in pinned {
            if self.admits_stream_peer(&peer) && self.decision(&peer).allow {
                admitted.pin(peer);
            }
        }
        // A registration whose account is gone (a revoked local account)
        // lets nothing in.
        for peer in registered {
            if self.admits_stream_peer(&peer)
                && self.account_of(&peer).is_some()
                && self.decision(&peer).allow
            {
                admitted.pin(peer);
            }
        }
        admitted
    }

    /// Signs an SSH user certificate for the account `peer` acts for
    /// (docs/ACCOUNTS.md, "SSH and the command stream").
    fn ssh_certificate(&self, peer: &PeerId, public_key: &str) -> Result<String, String> {
        let accounts = self.accounts().ok_or("sign-in is off on this host")?;
        let config = accounts.config();
        let ca = config
            .ssh_ca
            .as_deref()
            .ok_or("this host signs no SSH certificates")?;
        let account = self
            .account_of(peer)
            .ok_or("only a device signed in with an account gets an SSH certificate")?;
        if self.decision(peer).commands == Some(false) {
            return Err("policy does not allow commands".into());
        }
        let authority = windowcast_accounts::ssh::CertificateAuthority::load_or_generate(
            &self.data_dir.join(ca),
        )
        .map_err(|e| e.to_string())?;
        authority
            .issue(
                public_key,
                &account,
                Duration::from_secs(u64::from(config.ssh_certificate_minutes) * 60),
            )
            .map_err(|e| e.to_string())
    }

    pub fn peer_id(&self) -> PeerId {
        self.identity.peer_id()
    }

    /// Syncthing's global discovery as this host announces itself there
    /// (`servers` as Syncthing writes them), for [`remote::serve_remote`].
    pub fn directory(
        &self,
        servers: &[String],
    ) -> Result<Arc<dyn windowcast_transport::remote::Directory>, String> {
        Ok(Arc::new(windowcast_transport::remote::Syncthing::new(
            &self.identity,
            servers,
        )?))
    }

    /// The PIN a new client pairs with; `None` while pairing is closed.
    pub async fn pin(&self) -> Option<String> {
        self.pairing.current().await
    }

    /// Opens pairing with a new PIN (replacing any current one).
    pub async fn open_pairing(&self) -> String {
        self.pairing.reopen().await
    }

    /// Closes pairing: only clients paired earlier can connect.
    pub async fn close_pairing(&self) {
        self.pairing.paired().await;
    }

    /// The clients this host trusts.
    pub async fn trusted(&self) -> Vec<PeerId> {
        self.reload_trust().await.peers()
    }

    /// The trusted-client list as it is on disk now: droidtop-agent, on a
    /// computer running both, pins and revokes in the same list
    /// (`onii_windowcast_rs::computer_dir`).
    async fn reload_trust(&self) -> TrustStore {
        let mut trust = self.trust.lock().await;
        match TrustStore::load(&self.trust_path) {
            Ok(on_disk) => *trust = on_disk,
            Err(e) => eprintln!("could not read the trusted-client list: {e}"),
        }
        trust.clone()
    }

    /// Stops trusting `peer`: it has to pair again. A session it has open
    /// now is not cut.
    pub async fn forget(&self, peer: &PeerId) -> std::io::Result<()> {
        let mut trust = self.trust.lock().await;
        TrustStore::update(&self.trust_path, peer, false).map_err(std::io::Error::other)?;
        *trust = TrustStore::load(&self.trust_path).map_err(std::io::Error::other)?;
        Ok(())
    }

    /// The clients connected now.
    pub fn clients(&self) -> Vec<ClientStatus> {
        self.admission.lock().expect("admission").clients()
    }

    /// The streams live now.
    pub fn streams(&self) -> Vec<StreamStatus> {
        self.streams
            .lock()
            .expect("streams")
            .values()
            .cloned()
            .collect()
    }

    /// The shells, commands and launches clients have open now.
    pub fn commands(&self) -> Vec<command::CommandStatus> {
        self.commands
            .lock()
            .expect("commands")
            .values()
            .cloned()
            .collect()
    }

    /// Replaces the host's own check of command channels (by default any
    /// paired device may open them). Sessions that start later use it.
    /// While account sign-in is on, the account policy is asked first and
    /// this check decides only what policy leaves open
    /// ([`command::AccountPolicy`]).
    pub fn set_command_authorizer(&self, authorizer: Arc<dyn command::CommandAuthorizer>) {
        *self.command_authorizer.write().expect("authorizer") = authorizer;
    }

    /// Serves launches that ask for it as RemoteApps of this host's Remote
    /// Desktop from now on (`None`: every launch starts in the host's own
    /// session). Sessions starting later use it.
    /// Compatibility mode: the endpoints the host has, and its windows in
    /// it (the host's owner turns a window on or off here).
    pub fn compatibility(&self) -> &Arc<compat::Compatibility> {
        &self.compat
    }

    /// Shares these folders for file transfer from now on (docs/COMMAND-STREAM.md,
    /// "Files"). The application decides the scope; a client can only name
    /// a share and a path inside it. Sessions starting later use it. A
    /// host that never calls this shares nothing.
    pub fn set_file_shares(&self, shares: files::Shares) {
        *self.file_shares.write().expect("file shares") = Arc::new(shares);
    }

    /// Turns chat and notices on from now on with this hub (docs/COMMAND-STREAM.md, "Files"),
    /// or off with `None`. The application keeps the hub to speak to clients with. A host that
    /// never calls this refuses chat channels.
    pub fn set_chat(&self, hub: Option<Arc<chat::ChatHub>>) {
        *self.chat.write().expect("chat") = hub;
    }

    /// Starts (`Some(name)`) or stops (`None`) announcing this host on the local network, so a
    /// client on the same network can list it (windowcast-discovery, mytop-project/tracker#113). Off
    /// until the application turns it on: a host that is not asked says nothing. The beacon
    /// carries the name, the device id and the port, and is only a hint; clients still pair and
    /// resume by identity.
    pub fn set_announce(&self, name: Option<String>) {
        *self.announce.write().expect("announce") = name;
    }

    /// The beacon to send now for a host listening on `port`, or `None` while announcing is off.
    fn beacon(&self, port: u16) -> Option<windowcast_discovery::Beacon> {
        let name = self.announce.read().expect("announce").clone()?;
        Some(windowcast_discovery::Beacon::new(
            self.identity.peer_id().0,
            port,
            &name,
        ))
    }

    pub fn set_remote_apps(&self, remote_apps: Option<Arc<dyn command::RemoteApps>>) {
        *self.remote_apps.write().expect("remote apps") = remote_apps;
    }

    /// The check a session starting now gives its command channels: the
    /// host's own, behind the account policy while sign-in is on.
    fn session_authorizer(&self) -> Arc<dyn command::CommandAuthorizer> {
        let own = Arc::clone(&self.command_authorizer.read().expect("authorizer"));
        match self.accounts() {
            Some(accounts) => Arc::new(command::AccountPolicy::new(accounts, own)),
            None => own,
        }
    }

    fn next_serial(&self) -> u64 {
        self.serial.fetch_add(1, Ordering::SeqCst)
    }

    fn update_stream(&self, serial: u64, update: impl FnOnce(&mut StreamStatus)) {
        if let Some(status) = self.streams.lock().expect("streams").get_mut(&serial) {
            update(status);
        }
    }
}

/// Removes a status entry when its session or stream ends, however it ends.
struct Listed<'a> {
    map: &'a std::sync::Mutex<Admission>,
    serial: u64,
}

impl Drop for Listed<'_> {
    fn drop(&mut self) {
        self.map.lock().expect("admission").remove(self.serial);
    }
}

struct Host {
    control: Arc<HostControl>,
    source: Arc<dyn WindowSource>,
    /// Turns true when the application stops sharing ([`serve_until`]):
    /// every session closes.
    stop: Option<tokio::sync::watch::Receiver<bool>>,
}

/// Runs a host on `config.listen` until the listener fails.
pub async fn run(config: HostConfig, source: Arc<dyn WindowSource>) -> std::io::Result<()> {
    let listener = TcpListener::bind(&config.listen).await?;
    println!("listening on {}", config.listen);
    serve(listener, config, source).await
}

/// Runs a host on an already bound listener (`config.listen` is unused).
pub async fn serve(
    listener: TcpListener,
    config: HostConfig,
    source: Arc<dyn WindowSource>,
) -> std::io::Result<()> {
    let control = HostControl::open(&config)?;
    serve_with(listener, control, source).await
}

/// Serves one client over a signaling stream another program carries, with
/// the session's datagrams through `conduit` (mytop-project/tracker#113): droidtop-
/// agent's WireGuard tunnel, its side link for the signaling and its datagrams
/// for the media, so the agent's tunnel is also the streaming tunnel. Only a
/// client the host already trusts gets in: no PIN pairing over it. Ends when
/// the session does.
pub async fn serve_over<S>(
    stream: S,
    address: String,
    control: Arc<HostControl>,
    source: Arc<dyn WindowSource>,
    conduit: windowcast_transport::conduit::Conduit,
) -> Result<(), TransportError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let host = Arc::new(Host {
        control,
        source,
        stop: None,
    });
    let session = Session::over_conduit(conduit).await?;
    host.serve_session(stream, address, session, false, None)
        .await
}

/// Serves an embedded viewer over a carrier authenticated to a particular
/// paired device. The caller resolves that pairing to the expected viewer
/// identity; a different trusted viewer cannot use this carrier.
pub async fn serve_over_for_peer<S>(
    stream: S,
    address: String,
    control: Arc<HostControl>,
    source: Arc<dyn WindowSource>,
    conduit: windowcast_transport::conduit::Conduit,
    expected_peer: PeerId,
) -> Result<(), TransportError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let host = Arc::new(Host {
        control,
        source,
        stop: None,
    });
    let session = Session::over_conduit(conduit).await?;
    host.serve_session(stream, address, session, false, Some(expected_peer))
        .await
}

/// Runs a host on an already bound listener, watched and steered through
/// `control`.
pub async fn serve_with(
    listener: TcpListener,
    control: Arc<HostControl>,
    source: Arc<dyn WindowSource>,
) -> std::io::Result<()> {
    let (_keep, stop) = tokio::sync::watch::channel(false);
    serve_until(listener, control, source, stop).await
}

/// [`serve_with`] until `stop` turns true: then it stops taking
/// connections and ends every session it started, so an application can
/// pause sharing and start it again later on a new listener.
pub async fn serve_until(
    listener: TcpListener,
    control: Arc<HostControl>,
    source: Arc<dyn WindowSource>,
    stop: tokio::sync::watch::Receiver<bool>,
) -> std::io::Result<()> {
    let announcer = listener.local_addr().ok().map(|local| {
        AbortOnDrop(tokio::spawn(announce_loop(
            Arc::clone(&control),
            local.port(),
        )))
    });
    let host = Arc::new(Host {
        control,
        source,
        stop: Some(stop.clone()),
    });
    let _announcer = announcer;
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = stopped(stop.clone()) => return Ok(()),
        };
        let (stream, address) = match accepted {
            Ok(accepted) => accepted,
            Err(e) => {
                eprintln!("accept failed: {e}");
                continue;
            }
        };
        let host = Arc::clone(&host);
        tokio::spawn(async move {
            match host.serve(stream, address.to_string()).await {
                Ok(()) | Err(TransportError::Closed) => println!("{address}: session ended"),
                Err(TransportError::AuthenticationFailed) => {
                    eprintln!("{address}: authentication failed");
                    host.control.pairing.failed().await;
                }
                Err(e) => eprintln!("{address}: {e}"),
            }
        });
    }
}

/// Returns once `stop` is true; never, if its sender is gone while false.
async fn stopped(mut stop: tokio::sync::watch::Receiver<bool>) {
    loop {
        if *stop.borrow_and_update() {
            return;
        }
        if stop.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

/// How often a host that announces itself broadcasts its beacon.
const ANNOUNCE_EVERY: Duration = Duration::from_secs(3);

/// Broadcasts the host's beacon every [`ANNOUNCE_EVERY`] while the application has announcing on
/// ([`HostControl::set_announce`]); reads the setting each time, so it can be turned on and off
/// while the host runs. A network that will not take a broadcast is not an error worth more than
/// a skipped beat.
async fn announce_loop(control: Arc<HostControl>, port: u16) {
    loop {
        if let Some(beacon) = control.beacon(port) {
            let _ =
                tokio::task::spawn_blocking(move || windowcast_discovery::announce(&beacon)).await;
        }
        tokio::time::sleep(ANNOUNCE_EVERY).await;
    }
}

/// One stream being fed: dropping it stops its frame thread.
struct Stream {
    stop: Arc<AtomicBool>,
    /// The client's ceilings, which it may change while it watches.
    limits: Arc<std::sync::Mutex<StreamLimits>>,
    /// The backend serving it, for a handoff; dropped with the stream.
    _handoff: Option<Box<dyn Send>>,
}

// Feed threads can report completion, but only their owning session may remove tracks.
struct FinishedFeed {
    window: WindowId,
    stop: Arc<AtomicBool>,
}

struct FeedLifetime {
    stop: Arc<AtomicBool>,
    finished: tokio::sync::mpsc::UnboundedSender<FinishedFeed>,
}

/// The carriers of one window's stream (docs/BACKENDS.md, "One window,
/// any carrier"), by generation, and its sound, which goes on whatever
/// carries the picture.
#[derive(Default)]
struct WindowStreams {
    carriers: std::collections::HashMap<u32, (BackendKind, Stream)>,
    /// Stops the window's sound when dropped.
    audio: Option<Stream>,
}

impl WindowStreams {
    fn generation_for(&self, stop: &Arc<AtomicBool>) -> Option<u32> {
        self.carriers.iter().find_map(|(generation, (_, carrier))| {
            Arc::ptr_eq(&carrier.stop, stop).then_some(*generation)
        })
    }
}

/// A started stream: on the session (a track), or handed off.
struct Started {
    /// Its row in the host's stream list, for one on the session.
    serial: Option<u64>,
    stream: Stream,
    backend: StreamBackend,
    track_id: Option<String>,
    handoff: Option<windowcast_protocol::HandoffTarget>,
}

/// The session's round trip, from the host's own pings.
#[derive(Default)]
struct RoundTrip {
    sent: std::sync::Mutex<Option<Instant>>,
    last: std::sync::Mutex<Option<Duration>>,
}

impl RoundTrip {
    fn answered(&self) {
        if let Some(sent) = self.sent.lock().expect("ping").take() {
            *self.last.lock().expect("round trip") = Some(sent.elapsed());
        }
    }

    fn last(&self) -> Option<Duration> {
        *self.last.lock().expect("round trip")
    }
}

/// Pings the client once a second for [`RoundTrip`]. A ping still
/// unanswered after a second is not resent: the round trip then reads as
/// at least that long, which is what congestion looks like. A client that
/// never answers (one from before hosts pinged) leaves it unknown.
async fn ping(session: Arc<Session>, rtt: Arc<RoundTrip>) {
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let sent = *rtt.sent.lock().expect("ping");
        match sent {
            Some(_) if rtt.last().is_none() => {}
            Some(at) => {
                let waited = at.elapsed();
                let mut last = rtt.last.lock().expect("round trip");
                if last.is_none_or(|l| l < waited) {
                    *last = Some(waited);
                }
            }
            None => {
                *rtt.sent.lock().expect("ping") = Some(Instant::now());
                if session.send_control(&ControlMessage::Ping).await.is_err() {
                    return;
                }
            }
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// What ends with a session, in the order it lets go.
struct Guards<'a> {
    _listed: Listed<'a>,
    _microphone: StopFlag,
    _tasks: Vec<AbortOnDrop>,
    _compat: CompatSession,
    _cursor: StopFlag,
}

/// One admitted client's session: what the host keeps for it, and a method
/// for each message it can send.
struct Serving<'a> {
    // Revoke queued input before releasing the streams and private compositor.
    input: SessionInput,
    host: &'a Arc<Host>,
    session: Arc<Session>,
    peer: PeerId,
    /// This session's number in the host's client list.
    serial: u64,
    decision: Decision,
    grant: Option<StreamGrant>,
    revoked: tokio::sync::watch::Receiver<bool>,
    channels: command::Channels,
    streams: std::collections::HashMap<WindowId, WindowStreams>,
    feed_finished: tokio::sync::mpsc::UnboundedSender<FinishedFeed>,
    finished_feeds: tokio::sync::mpsc::UnboundedReceiver<FinishedFeed>,
    /// The window the client's input is going to.
    focus: Option<WindowId>,
    clipboard: Arc<std::sync::Mutex<Option<String>>>,
    /// The window list as last sent; `None` until the client asks for it.
    listed: Arc<tokio::sync::Mutex<Option<Vec<WindowInfo>>>>,
    /// The windows this session streams, for following the pointer.
    streamed: Arc<std::sync::Mutex<Vec<WindowId>>>,
    private: EndPrivate,
    rtt: Arc<RoundTrip>,
    _guards: Guards<'a>,
}

impl<'a> Serving<'a> {
    /// Admits the client (pairing, sign-in or trust), lists it, and starts
    /// the tasks that push to it for as long as the session lives.
    async fn open<S>(
        host: &'a Arc<Host>,
        stream: S,
        address: String,
        session: Session,
        pairing: bool,
        expected_peer: Option<PeerId>,
    ) -> Result<Serving<'a>, TransportError>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let control = &host.control;
        let mut trusted = control.admitted().await;
        if let Some(expected) = expected_peer {
            // Authentication must use the viewer assigned to this carrier,
            // not any other device the standalone trust store happens to pin.
            let allowed = trusted.is_pinned(&expected);
            trusted = TrustStore::default();
            if allowed {
                trusted.pin(expected);
            }
        }
        let pin = if pairing {
            control.pairing.current().await
        } else {
            None
        };
        // Sign-in, like pairing, only on the LAN.
        let gate = control.accounts().filter(|_| pairing).map(|accounts| Gate {
            accounts,
            throttle: Arc::clone(&control.sign_ins),
        });
        let established = accept(
            stream,
            session,
            &control.identity,
            HostCredential {
                pin: pin.as_deref(),
                trusted: &trusted,
                accounts: gate.as_ref().map(|g| g as &dyn AccountGate),
            },
        )
        .await?;

        let peer = established.peer;
        let session = Arc::new(established.session);
        if expected_peer.is_some_and(|expected| expected != peer) {
            let _ = session.close().await;
            return Err(TransportError::AuthenticationFailed);
        }
        // The handshake's trust snapshot may be older than an application's
        // consent change. Register the authenticated identity atomically against
        // the current grant *before* pairing/registration side effects or tasks.
        let account = established
            .account
            .clone()
            .or_else(|| control.account_of(&peer));
        let decision = control.decision_for(&peer, account.as_ref());
        let serial = control.next_serial();
        let lease = if decision.allow {
            control.admission.lock().expect("admission").register(
                serial,
                ClientStatus {
                    peer,
                    address,
                    since: Instant::now(),
                    account: account.clone(),
                },
            )
        } else {
            None
        };
        let Some(AdmissionLease {
            grant,
            revoked,
            input_revoked,
        }) = lease
        else {
            let _ = session.close().await;
            return Err(TransportError::Rejected(
                "stream access is not allowed".into(),
            ));
        };
        let listed_guard = Listed {
            map: &control.admission,
            serial,
        };

        if established.paired {
            control.pairing.paired().await;
            host.pin_client(peer).await;
            println!("paired with {peer}; pairing is now closed");
        } else if let Some(account) = &established.account {
            let days = control
                .accounts()
                .map_or(0, |a| a.config().registration_days);
            if let Err(e) = control
                .registrations
                .lock()
                .expect("registrations")
                .register(peer, account.clone(), days)
            {
                eprintln!("could not save the device registrations: {e}");
            }
            println!(
                "{peer} signed in as {} ({} via {})",
                account.name,
                account.method.name(),
                account.provider
            );
        } else {
            println!("{peer} connected");
        }
        if *revoked.borrow() {
            let _ = session.close().await;
            return Err(TransportError::Closed);
        }
        // Sign-ins without registration still act for this connection's account.
        let authorizer: Arc<dyn command::CommandAuthorizer> = if grant.is_some() {
            Arc::new(command::NoCommands)
        } else {
            control.session_authorizer()
        };
        let channels = command::Channels::new(
            Arc::clone(&session),
            command::Principal {
                peer,
                account: account.clone(),
            },
            authorizer,
            control.remote_apps.read().expect("remote apps").clone(),
            Arc::clone(&control.commands),
            Arc::clone(&control.command_serial),
            command::Services {
                shares: Arc::clone(&control.file_shares.read().expect("file shares")),
                chat: control.chat.read().expect("chat").clone(),
            },
        );
        let streams = std::collections::HashMap::<WindowId, WindowStreams>::new();
        let input = SessionInput::with_revocation(Arc::clone(&host.source), input_revoked);
        let clipboard = Arc::new(std::sync::Mutex::new(None::<String>));
        let mut tasks = Vec::new();
        let microphone_stop = StopFlag(Arc::new(AtomicBool::new(false)));
        let policy_allows_aux_input = grant.is_none() && decision.input != Some(false);
        if policy_allows_aux_input {
            tasks.push(AbortOnDrop(tokio::spawn(share_clipboard(
                Arc::clone(&host.source),
                Arc::clone(&session),
                Arc::clone(&clipboard),
                policy_allows_aux_input,
                Arc::clone(&input.revoked),
            ))));
        }
        // Rumble back to the controller behind each of the session's
        // pads (protocol 18), until its input is revoked or it ends.
        tasks.push(AbortOnDrop(tokio::spawn(forward_rumble(
            Arc::clone(&session),
            input.rumble.clone(),
            Arc::clone(&input.revoked),
        ))));
        tasks.push(AbortOnDrop(tokio::spawn(receive_microphone(
            Arc::clone(&session),
            Arc::clone(&host.source),
            Arc::clone(&microphone_stop.0),
            policy_allows_aux_input,
        ))));
        let rtt = Arc::new(RoundTrip::default());
        let ping_guard = AbortOnDrop(tokio::spawn(ping(Arc::clone(&session), Arc::clone(&rtt))));
        // The window list as last sent; `None` until the client asks for it.
        let listed = Arc::new(tokio::sync::Mutex::new(None::<Vec<WindowInfo>>));
        let windows_guard = AbortOnDrop(tokio::spawn(push_windows(
            Arc::clone(&host.source),
            Arc::clone(&session),
            decision.clone(),
            grant.clone(),
            Arc::clone(&listed),
        )));
        let host_state_guard = AbortOnDrop(tokio::spawn(push_host_state(
            Arc::clone(&host.source),
            Arc::clone(&session),
            decision.input == Some(false),
        )));
        // Compatibility mode this client turned on ends with its session.
        let compat_guard = CompatSession {
            compat: Arc::clone(&control.compat),
            serial,
        };
        // A private session this client started ends with its session.
        let private = EndPrivate {
            source: Arc::clone(&host.source),
            started: Arc::new(AtomicBool::new(false)),
        };
        // The windows this session streams, for following the pointer.
        let streamed = Arc::new(std::sync::Mutex::new(Vec::<WindowId>::new()));
        let cursor_guard = follow_cursor(
            Arc::clone(&host.source),
            Arc::clone(&session),
            Arc::clone(&listed),
            Arc::clone(&streamed),
        );
        if let Some(discovery_id) = control.discovery_id.clone() {
            let message = ControlMessage::Rendezvous { discovery_id };
            tokio::select! {
                biased;
                () = stopped(revoked.clone()) => {
                    let _ = session.close().await;
                    return Err(TransportError::Closed);
                }
                result = session.send_control(&message) => result?,
            }
        }
        let (feed_finished, finished_feeds) = tokio::sync::mpsc::unbounded_channel();
        Ok(Serving {
            host,
            session,
            peer,
            serial,
            decision,
            grant,
            revoked,
            channels,
            streams,
            feed_finished,
            finished_feeds,
            focus: None,
            input,
            clipboard,
            listed,
            streamed,
            private,
            rtt,
            _guards: Guards {
                _listed: listed_guard,
                _microphone: microphone_stop,
                _tasks: {
                    tasks.extend([ping_guard, windows_guard, host_state_guard]);
                    tasks
                },
                _compat: compat_guard,
                _cursor: cursor_guard,
            },
        })
    }

    async fn handle(&mut self, message: ControlMessage) -> Result<(), TransportError> {
        match message {
            ControlMessage::Input(_) if self.decision.input == Some(false) => {}
            ControlMessage::Input(event) => self.input(event),
            ControlMessage::Clipboard(ref text)
                if self.grant.is_some()
                    || self.decision.input == Some(false)
                    || self.input.revoked.load(Ordering::Acquire)
                    || text.len() > MAX_CLIPBOARD_BYTES
                    || !self.host.source.accepts_remote_input() => {}
            ControlMessage::Clipboard(text) => {
                *self.clipboard.lock().expect("clipboard") = Some(text.clone());
                let source = Arc::clone(&self.host.source);
                let _ = tokio::task::spawn_blocking(move || source.set_clipboard(&text)).await;
            }
            ControlMessage::ListWindowsRequest => self.list_windows().await?,
            ControlMessage::StreamStartRequest {
                target: StreamTarget::Window(window),
                options,
                generation,
            } => self.start_stream(window, options, generation).await?,
            ControlMessage::StreamStartRequest {
                target, generation, ..
            } => {
                self.session
                    .send_control(&refusal(
                        target,
                        generation,
                        "not supported by this host".into(),
                    ))
                    .await?;
            }
            ControlMessage::CompatibilityRequest { window, on } => {
                self.compatibility(window, on).await?
            }
            ControlMessage::StreamStopRequest(StreamTarget::Window(window)) => {
                self.host
                    .control
                    .compat
                    .turn_off(window, compat::Owner::Session(self.serial));
                self.streamed
                    .lock()
                    .expect("streamed")
                    .retain(|w| *w != window);
                if let Some(ended) = self.streams.remove(&window) {
                    end_stream(&self.session, window, ended).await?;
                }
            }
            ControlMessage::CarrierStop { window, generation } => {
                self.stop_carrier(window, generation).await?
            }
            ControlMessage::SshCertificateRequest { public_key } => {
                let control = Arc::clone(&self.host.control);
                let peer = self.peer;
                let issued = if self.grant.is_some() {
                    Err("this streaming grant does not allow SSH certificates".into())
                } else {
                    tokio::task::spawn_blocking(move || control.ssh_certificate(&peer, &public_key))
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()))
                };
                self.session
                    .send_control(&ControlMessage::SshCertificateResponse(issued))
                    .await?;
            }
            ControlMessage::PrivateSessionRequest { start, password } => {
                if self.grant.is_some() {
                    self.session
                        .send_control(&ControlMessage::PrivateSessionRefused {
                            reason: "this streaming grant does not allow private sessions".into(),
                            password_needed: false,
                        })
                        .await?;
                } else {
                    self.private_session(start, password).await?
                }
            }
            ControlMessage::Command(message) => self.channels.handle(message).await?,
            ControlMessage::Ping => self.session.send_control(&ControlMessage::Pong).await?,
            ControlMessage::Pong => self.rtt.answered(),
            ControlMessage::Rendezvous { discovery_id } => {
                if let Err(e) = self
                    .host
                    .control
                    .remote_peers
                    .set(&self.peer, &discovery_id)
                {
                    eprintln!("could not keep {}'s discovery ID: {e}", self.peer);
                }
            }
            ControlMessage::StreamLimits { window, limits } => {
                for (_, carrier) in self
                    .streams
                    .get(&window)
                    .into_iter()
                    .flat_map(|w| w.carriers.values())
                {
                    *carrier.limits.lock().expect("limits") = limits;
                }
            }
            other => tracing::debug!("ignoring {other:?}"),
        }
        Ok(())
    }

    fn input(&mut self, event: InputEvent) {
        if !self.host.source.accepts_remote_input() {
            return;
        }
        // Only windows this session streams take input; the client cannot
        // reach any other window on the host.
        match input_window(&event) {
            Some(window) if self.streams.contains_key(&window) => self.focus = Some(window),
            Some(_) => return,
            None if self.focus.is_none_or(|f| !self.streams.contains_key(&f)) => return,
            None => {}
        }
        let _ = self.input.sender.send((event, self.focus));
    }

    async fn list_windows(&mut self) -> Result<(), TransportError> {
        let windows = allowed_windows(&self.host.source, &self.decision, self.grant.as_ref()).await;
        // Held while sending, so a push cannot overtake it.
        let mut last = self.listed.lock().await;
        self.session
            .send_control(&ControlMessage::ListWindowsResponse(windows.clone()))
            .await?;
        *last = Some(windows);
        Ok(())
    }

    async fn start_stream(
        &mut self,
        window: WindowId,
        options: StreamOptions,
        generation: u32,
    ) -> Result<(), TransportError> {
        let host = self.host;
        // Input always comes over the session, whatever the carrier, under
        // the session's rules.
        let kind = selection::serve(options.backend, &host.source.backends());
        let running = self.streams.get(&window).is_some_and(|w| {
            w.carriers.contains_key(&generation) || w.carriers.values().any(|(k, _)| *k == kind)
        });
        let allowed = host
            .window_allowed(&self.decision, self.grant.as_ref(), window)
            .await;
        let started = if !allowed {
            Err("not allowed for this account".to_owned())
        } else if self
            .grant
            .as_ref()
            .is_some_and(|grant| !grant.permits_backend(kind))
        {
            Err("this streaming grant does not allow that backend".into())
        } else if running {
            Err(format!("this window is already carried by {kind:?}"))
        } else {
            host.start(
                &self.session,
                self.peer,
                window,
                &options,
                &self.rtt,
                self.feed_finished.clone(),
            )
            .await
        };
        let response = match started {
            Ok(started) => {
                {
                    let mut streamed = self.streamed.lock().expect("streamed");
                    if !streamed.contains(&window) {
                        streamed.push(window);
                    }
                }
                let entry = self.streams.entry(window).or_default();
                if entry.audio.is_none() {
                    entry.audio = Some(
                        host.start_audio(
                            &self.session,
                            window,
                            started.serial,
                            self.grant.as_ref(),
                            Arc::clone(&self.input.revoked),
                        )
                        .await,
                    );
                }
                entry
                    .carriers
                    .insert(generation, (started.backend.kind(), started.stream));
                ControlMessage::StreamStartResponse {
                    target: StreamTarget::Window(window),
                    generation,
                    accepted: true,
                    backend: started.backend,
                    track_id: started.track_id,
                    handoff: started.handoff,
                    reason: None,
                }
            }
            Err(reason) => refusal(StreamTarget::Window(window), generation, reason),
        };
        self.session.send_control(&response).await?;
        Ok(())
    }

    async fn compatibility(&mut self, window: WindowId, on: bool) -> Result<(), TransportError> {
        let control = &self.host.control;
        let serial = self.serial;
        let refused = |reason: &str| ControlMessage::Compatibility {
            window,
            endpoints: Vec::new(),
            refused: Some(reason.to_owned()),
        };
        let answer = if self.grant.is_some() {
            refused("this streaming grant does not allow compatibility mode")
        } else if !on {
            control
                .compat
                .turn_off(window, compat::Owner::Session(serial));
            ControlMessage::Compatibility {
                window,
                endpoints: control.compat.endpoints(window).unwrap_or_default(),
                refused: None,
            }
        } else if !self.streams.contains_key(&window) {
            refused("only a window this session streams can be put in compatibility mode")
        } else if !self.host.source.allows_compatibility() {
            refused("this window source does not allow compatibility mode")
        } else if self.decision.input == Some(false) {
            refused(
                "compatibility mode hands the window's input to other programs, and \
                 this account may not drive windows",
            )
        } else {
            let title = self
                .listed
                .lock()
                .await
                .iter()
                .flatten()
                .find(|w| w.id == window)
                .map_or_else(|| format!("window {}", window.0), |w| w.title.clone());
            let compat = Arc::clone(&control.compat);
            let opened = tokio::task::spawn_blocking(move || {
                compat.turn_on(window, &title, compat::Owner::Session(serial))
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            match opened {
                Ok(endpoints) => {
                    println!(
                        "{} put window {} in compatibility mode",
                        self.peer, window.0
                    );
                    ControlMessage::Compatibility {
                        window,
                        endpoints,
                        refused: None,
                    }
                }
                Err(reason) => refused(&reason),
            }
        };
        self.session.send_control(&answer).await?;
        Ok(())
    }

    async fn stop_carrier(
        &mut self,
        window: WindowId,
        generation: u32,
    ) -> Result<(), TransportError> {
        let Some(entry) = self.streams.get_mut(&window) else {
            return Ok(());
        };
        if let Some((kind, carrier)) = entry.carriers.remove(&generation) {
            drop(carrier);
            if session_track(kind)
                && !entry
                    .carriers
                    .values()
                    .any(|(other, _)| session_track(*other))
            {
                self.session.detach_window(window).await?;
            }
        }
        if entry.carriers.is_empty() {
            self.host
                .control
                .compat
                .turn_off(window, compat::Owner::Session(self.serial));
            self.streamed
                .lock()
                .expect("streamed")
                .retain(|w| *w != window);
            let ended = self.streams.remove(&window).expect("listed");
            end_stream(&self.session, window, ended).await?;
        }
        Ok(())
    }

    async fn private_session(
        &mut self,
        start: bool,
        password: Option<String>,
    ) -> Result<(), TransportError> {
        let source = Arc::clone(&self.host.source);
        let done = tokio::task::spawn_blocking(move || {
            source.set_private_session(start, password.as_deref())
        })
        .await
        .unwrap_or_else(|e| Err(PrivateRefusal::new(e.to_string())));
        match done {
            Ok(()) => {
                self.private.started.store(start, Ordering::SeqCst);
                println!(
                    "{} {} a private session",
                    self.peer,
                    if start { "started" } else { "ended" }
                );
            }
            Err(refusal) => {
                self.session
                    .send_control(&ControlMessage::PrivateSessionRefused {
                        reason: refusal.reason,
                        password_needed: refusal.password_needed,
                    })
                    .await?
            }
        }
        Ok(())
    }
}

impl Host {
    async fn serve(
        self: &Arc<Self>,
        stream: TcpStream,
        address: String,
    ) -> Result<(), TransportError> {
        // A host that only listens on loopback opens nothing else either.
        let local = stream
            .local_addr()
            .is_ok_and(|local| local.ip().is_loopback());
        let session = if local {
            Session::local_only().await?
        } else {
            Session::new().await?
        };
        self.serve_session(stream, address, session, true, None)
            .await
    }

    /// Serves one client over a signaling stream (a LAN TCP socket, or a
    /// punched UDP stream from away), on `session`. Pairing by PIN only
    /// where `pairing` allows (on the LAN: a host found from away takes
    /// only clients it already trusts).
    async fn serve_session<S>(
        self: &Arc<Self>,
        stream: S,
        address: String,
        session: Session,
        pairing: bool,
        expected_peer: Option<PeerId>,
    ) -> Result<(), TransportError>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let mut serving =
            Serving::open(self, stream, address, session, pairing, expected_peer).await?;
        let session = Arc::clone(&serving.session);
        let revoked = serving.revoked.clone();
        let stop = self.stop.clone();
        // Revoke even if a client is idle or a handler is waiting on I/O.
        // Drop Serving first: it cancels queued input, carriers and helper tasks.
        let result = tokio::select! {
            biased;
            () = stopped(revoked) => Ok(()),
            () = async {
                match stop {
                    Some(stop) => stopped(stop).await,
                    None => std::future::pending::<()>().await,
                }
            } => Ok(()),
            result = async {
                loop {
                    tokio::select! {
                        biased;
                        Some(finished) = serving.finished_feeds.recv() => {
                            let generation = serving.streams.get(&finished.window).and_then(|entry| entry.generation_for(&finished.stop));
                            if let Some(generation) = generation {
                                serving.stop_carrier(finished.window, generation).await?;
                            }
                        }
                        message = serving.session.recv_control() => serving.handle(message?).await?,
                    }
                }
            } => result,
        };
        drop(serving);
        let _ = session.close().await;
        result
    }

    /// Whether policy lets this session stream `window`.
    async fn window_allowed(
        &self,
        decision: &Decision,
        grant: Option<&StreamGrant>,
        window: WindowId,
    ) -> bool {
        // With a grant, always require a real listed window (including its
        // kind); an invented ID must not bypass the desktop restriction.
        if grant.is_none() && decision.windows.is_empty() && decision.device_windows.is_empty() {
            return true;
        }
        allowed_windows(&self.source, decision, grant)
            .await
            .iter()
            .any(|w| w.id == window)
    }

    async fn pin_client(&self, peer: PeerId) {
        let mut trust = self.control.trust.lock().await;
        match TrustStore::update(&self.control.trust_path, &peer, true)
            .and_then(|()| TrustStore::load(&self.control.trust_path))
        {
            Ok(saved) => *trust = saved,
            Err(e) => {
                trust.pin(peer);
                eprintln!("could not save the trusted-client list: {e}");
            }
        }
    }

    /// Picks the backend and codec, attaches the window's track and starts
    /// its frame thread.
    async fn start(
        self: &Arc<Self>,
        session: &Arc<Session>,
        peer: PeerId,
        window: WindowId,
        options: &StreamOptions,
        rtt: &Arc<RoundTrip>,
        feed_finished: tokio::sync::mpsc::UnboundedSender<FinishedFeed>,
    ) -> Result<Started, String> {
        // Of the backends the client may ask for, the session-track ones
        // are served here and the others handed off; one this host does
        // not offer falls back to native (docs/BACKENDS.md).
        let kind = selection::serve(options.backend, &self.source.backends());
        if !matches!(kind, BackendKind::Native | BackendKind::Desktop) {
            let source = Arc::clone(&self.source);
            let handoff = tokio::task::spawn_blocking(move || source.handoff(kind, window))
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("{kind:?} is not built on this host"))??;
            let backend = match kind {
                BackendKind::Rdp => StreamBackend::Rdp,
                BackendKind::GameStream => StreamBackend::GameStream,
                BackendKind::Vnc => StreamBackend::Vnc,
                other => StreamBackend::Other(format!("{other:?}")),
            };
            return Ok(Started {
                serial: None,
                stream: Stream {
                    stop: Arc::new(AtomicBool::new(false)),
                    limits: Arc::new(std::sync::Mutex::new(options.limits)),
                    _handoff: Some(handoff.guard),
                },
                backend,
                track_id: None,
                handoff: Some(handoff.target),
            });
        }
        let encoders = self.source.encoders();
        let codec = options
            .codecs
            .iter()
            .copied()
            .find(|codec| encoders.contains(codec))
            .ok_or_else(|| "no codec both sides support".to_owned())?;
        let backend = match kind {
            BackendKind::Native => StreamBackend::Native { codec },
            BackendKind::Desktop => StreamBackend::Desktop { codec },
            other => return Err(format!("{other:?} is not built yet")),
        };

        let source = Arc::clone(&self.source);
        let frames = tokio::task::spawn_blocking(move || match kind {
            BackendKind::Desktop => source.open_desktop(window, codec),
            _ => source.open(window, codec),
        })
        .await
        .map_err(|e| e.to_string())??;
        let track = session
            .attach_window(window, codec)
            .await
            .map_err(|e| e.to_string())?;

        let serial = self.control.next_serial();
        self.control.streams.lock().expect("streams").insert(
            serial,
            StreamStatus {
                peer,
                window,
                requested: options.backend,
                backend: kind,
                codec,
                encoder: String::new(),
                size: None,
                frames: 0,
                keyframes: 0,
                bytes: 0,
                keyframe_requests: 0,
                audio_packets: None,
                quality: StreamQuality::default(),
                since: Instant::now(),
            },
        );
        let stop = Arc::new(AtomicBool::new(false));
        let limits = Arc::new(std::sync::Mutex::new(options.limits));
        feed(
            Arc::clone(session),
            track.clone(),
            frames,
            Feedback {
                rtt: Arc::clone(rtt),
                limits: Arc::clone(&limits),
            },
            FeedLifetime {
                stop: Arc::clone(&stop),
                finished: feed_finished,
            },
            Arc::clone(&self.control),
            serial,
        );
        Ok(Started {
            serial: Some(serial),
            stream: Stream {
                stop,
                limits,
                _handoff: None,
            },
            backend,
            track_id: Some(track.track_id()),
            handoff: None,
        })
    }

    /// Streams the window's sound beside its picture, if the agent captures
    /// it, whatever carries the picture; dropping the returned stream stops
    /// it. Audio that cannot start leaves the picture streaming. `serial` is
    /// the host's stream row to count its packets in.
    async fn start_audio(
        &self,
        session: &Arc<Session>,
        window: WindowId,
        serial: Option<u64>,
        grant: Option<&StreamGrant>,
        revoked: Arc<AtomicBool>,
    ) -> Stream {
        let stop = Arc::new(AtomicBool::new(false));
        let handle = Stream {
            stop: Arc::clone(&stop),
            limits: Arc::default(),
            _handoff: None,
        };
        let serial = serial.unwrap_or(0);
        self.start_audio_on(session, window, &stop, serial, grant, revoked)
            .await;
        handle
    }

    async fn start_audio_on(
        &self,
        session: &Arc<Session>,
        window: WindowId,
        stop: &Arc<AtomicBool>,
        serial: u64,
        grant: Option<&StreamGrant>,
        revoked: Arc<AtomicBool>,
    ) {
        if revoked.load(Ordering::Acquire) {
            return;
        }
        let source = Arc::clone(&self.source);
        let grant = grant.cloned();
        let opened = tokio::task::spawn_blocking(move || {
            open_stream_audio(source.as_ref(), window, grant.as_ref())
        })
        .await
        .ok()
        .flatten();
        let capture = match opened {
            None => return,
            Some(Err(e)) => {
                eprintln!("window {}: no audio: {e}", window.0);
                return;
            }
            Some(Ok(capture)) => capture,
        };
        if revoked.load(Ordering::Acquire) || !capture.is_current() {
            return;
        }
        let track = match session.attach_audio(window).await {
            Ok(track) => track,
            Err(e) => {
                eprintln!("window {}: no audio: {e}", window.0);
                return;
            }
        };
        self.control
            .update_stream(serial, |status| status.audio_packets = Some(0));
        feed_audio(
            track,
            capture,
            Arc::clone(stop),
            Arc::clone(&self.control),
            serial,
            revoked,
        );
    }
}

fn open_stream_audio(
    source: &dyn WindowSource,
    window: WindowId,
    grant: Option<&StreamGrant>,
) -> Option<Result<Box<dyn audio::AudioSource>, String>> {
    if window.display_index().is_some() {
        // Standalone pairing is not explicit desktop-mix consent.
        if !matches!(grant, Some(StreamGrant::Desktop)) {
            return None;
        }
        source.open_display_audio(window)
    } else {
        source.open_audio(window)
    }
}

/// A thread that delivers one session's input to `source` in order, so a
/// slow injection never holds up the channel it came on; the session's
/// gamepads are plugged in on first use and unplugged when the sender is
/// dropped. Shared by windowcast sessions and GameStream ones.
pub fn deliver_input(
    source: Arc<dyn WindowSource>,
) -> std::sync::mpsc::Sender<(InputEvent, Option<WindowId>)> {
    deliver_input_joinable(source).0
}

/// The control channel's authority. Dropping it cancels input that is still
/// queued, while the worker releases any controls it already delivered.
struct SessionInput {
    sender: std::sync::mpsc::Sender<(InputEvent, Option<WindowId>)>,
    revoked: Arc<AtomicBool>,
    /// What the session's virtual pads report of their motors.
    rumble: gamepad::RumbleOut,
}

impl SessionInput {
    fn with_revocation(source: Arc<dyn WindowSource>, revoked: Arc<AtomicBool>) -> Self {
        let rumble = gamepad::RumbleOut::new();
        let (sender, _) =
            spawn_input_worker(source, Some(Arc::clone(&revoked)), Some(rumble.clone()));
        Self {
            sender,
            revoked,
            rumble,
        }
    }
}

impl Drop for SessionInput {
    fn drop(&mut self) {
        self.revoked.store(true, Ordering::Release);
    }
}

/// [`deliver_input`] with the delivering thread, which ends once the sender
/// is dropped and everything still held has been released.
fn deliver_input_joinable(
    source: Arc<dyn WindowSource>,
) -> (
    std::sync::mpsc::Sender<(InputEvent, Option<WindowId>)>,
    std::thread::JoinHandle<()>,
) {
    spawn_input_worker(source, None, None)
}

fn spawn_input_worker(
    source: Arc<dyn WindowSource>,
    revoked: Option<Arc<AtomicBool>>,
    rumble: Option<gamepad::RumbleOut>,
) -> (
    std::sync::mpsc::Sender<(InputEvent, Option<WindowId>)>,
    std::thread::JoinHandle<()>,
) {
    let (tx, rx) = std::sync::mpsc::channel::<(InputEvent, Option<WindowId>)>();
    let thread = std::thread::spawn(move || {
        // The session's pads; dropped, and so unplugged, when the
        // session ends and its sender goes.
        let mut pads: Option<Box<dyn gamepad::GamepadSink>> = None;
        let mut no_pads = false;
        let mut held = HeldInput::default();
        for (event, focus) in rx {
            if revoked
                .as_ref()
                .is_some_and(|revoked| revoked.load(Ordering::Acquire))
            {
                break;
            }
            held.track(&event, focus);
            match event {
                InputEvent::Gamepad { pad, state } if pad < gamepad::MAX_PADS => {
                    if pads.is_none() && !no_pads {
                        match source.gamepads() {
                            Some(Ok(mut sink)) => {
                                if let Some(rumble) = &rumble {
                                    sink.feedback(rumble.clone());
                                }
                                pads = Some(sink);
                            }
                            Some(Err(e)) => {
                                eprintln!("gamepads: {e}");
                                no_pads = true;
                            }
                            None => no_pads = true,
                        }
                    }
                    if let Some(pads) = pads.as_mut() {
                        // Plugged before the game can see it, so its first
                        // rumble is never dropped.
                        if let Some(rumble) = &rumble {
                            rumble.set_plugged(pad, true);
                        }
                        pads.set(pad, &state);
                    }
                }
                InputEvent::GamepadGone { pad } => {
                    if let Some(rumble) = &rumble {
                        rumble.set_plugged(pad, false);
                    }
                    if let Some(pads) = pads.as_mut() {
                        pads.remove(pad);
                    }
                }
                InputEvent::Gamepad { .. } => {}
                event => source.input(&event, focus),
            }
        }
        // Release only what was delivered. A client that disappears with
        // controls held must not leave those controls pressed on the host.
        for (event, focus) in held.release() {
            source.input(&event, focus);
        }
        // The pads go with the sink; nothing more rumbles back.
        if let Some(rumble) = &rumble {
            for pad in 0..gamepad::MAX_PADS {
                rumble.set_plugged(pad, false);
            }
        }
        drop(pads);
    });
    (tx, thread)
}

/// What the session's client currently has pressed: tracked so that if it disconnects
/// mid-gesture, [`deliver_input`] can release everything itself rather than leaving a
/// stuck key, mouse button or touch on the host.
#[derive(Default)]
struct HeldInput {
    /// Keycode -> the input focus it was pressed with, for releasing it the same way.
    keys: HashMap<u32, Option<WindowId>>,
    buttons: std::collections::HashSet<(WindowId, PointerButton)>,
    /// (window, touch id) -> its last known position, for the release event.
    touches: HashMap<(WindowId, u32), (f32, f32)>,
}

impl HeldInput {
    fn track(&mut self, event: &InputEvent, focus: Option<WindowId>) {
        match event {
            InputEvent::Key { keycode, pressed } => {
                if *pressed {
                    self.keys.insert(*keycode, focus);
                } else {
                    self.keys.remove(keycode);
                }
            }
            InputEvent::PointerButton {
                window,
                button,
                pressed,
            } => {
                if *pressed {
                    self.buttons.insert((*window, *button));
                } else {
                    self.buttons.remove(&(*window, *button));
                }
            }
            InputEvent::Touch {
                window,
                id,
                x,
                y,
                phase,
            } => match phase {
                TouchPhase::Start | TouchPhase::Move => {
                    self.touches.insert((*window, *id), (*x, *y));
                }
                TouchPhase::End | TouchPhase::Cancel => {
                    self.touches.remove(&(*window, *id));
                }
            },
            _ => {}
        }
    }

    /// Release events for everything still held, draining this tracker so it is only
    /// ever asked once.
    fn release(&mut self) -> Vec<(InputEvent, Option<WindowId>)> {
        let mut out = Vec::new();
        for (keycode, focus) in self.keys.drain() {
            out.push((
                InputEvent::Key {
                    keycode,
                    pressed: false,
                },
                focus,
            ));
        }
        for (window, button) in self.buttons.drain() {
            out.push((
                InputEvent::PointerButton {
                    window,
                    button,
                    pressed: false,
                },
                None,
            ));
        }
        for ((window, id), (x, y)) in self.touches.drain() {
            out.push((
                InputEvent::Touch {
                    window,
                    id,
                    x,
                    y,
                    phase: TouchPhase::Cancel,
                },
                None,
            ));
        }
        out
    }
}

/// The window an input event names, if it names one.
fn input_window(event: &InputEvent) -> Option<WindowId> {
    match event {
        InputEvent::PointerMove { window, .. }
        | InputEvent::PointerButton { window, .. }
        | InputEvent::PointerScroll { window, .. }
        | InputEvent::Touch { window, .. } => Some(*window),
        _ => None,
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// How often the host's clipboard is checked for a change.
const CLIPBOARD_POLL: Duration = Duration::from_millis(500);

/// The most clipboard text a session carries, either way. A control
/// message travels as one data-channel message (64 KiB at most), so the
/// text stays below that with room for its framing; longer text is not
/// shared and the other side keeps what it had.
pub const MAX_CLIPBOARD_BYTES: usize = 60 * 1024;

/// How often the pointer is looked at while a window streams.
const CURSOR_POLL: Duration = Duration::from_millis(16);

/// Stops a session's pointer thread when dropped.
struct StopFlag(Arc<AtomicBool>);

impl Drop for StopFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Follows the host's pointer over the windows this session streams and
/// sends it (`Cursor`, and each shape once as `CursorShape`), so the
/// client draws it the same on every carrier. A thread of its own: the
/// pointer is looked at about 60 times a second.
fn follow_cursor(
    source: Arc<dyn WindowSource>,
    session: Arc<Session>,
    listed: Arc<tokio::sync::Mutex<Option<Vec<WindowInfo>>>>,
    streamed: Arc<std::sync::Mutex<Vec<WindowId>>>,
) -> StopFlag {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let runtime = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        let mut sent_shapes = std::collections::HashSet::new();
        let mut last: Option<ControlMessage> = None;
        while !flag.load(Ordering::SeqCst) {
            std::thread::sleep(CURSOR_POLL);
            let streaming = streamed.lock().expect("streamed").clone();
            if streaming.is_empty() {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            let Some(cursor) = source.cursor() else {
                // This host draws its pointer into its captures.
                return;
            };
            let windows = listed.blocking_lock().clone().unwrap_or_default();
            // Off every streamed window: hidden over the last one.
            let Some(message) =
                cursor_over(&cursor, &windows, &streaming).or(hidden(last.as_ref()))
            else {
                continue;
            };
            if last.as_ref() == Some(&message) {
                continue;
            }
            if let ControlMessage::Cursor {
                visible: true,
                shape,
                ..
            } = &message
            {
                if sent_shapes.insert(*shape) {
                    if let Some(image) = source.cursor_image(*shape) {
                        let shape_message = ControlMessage::CursorShape(image);
                        if runtime
                            .block_on(session.send_control(&shape_message))
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
            if runtime.block_on(session.send_control(&message)).is_err() {
                return;
            }
            last = Some(message);
        }
    });
    StopFlag(stop)
}

/// `last`, a `Cursor`, hidden where it was.
fn hidden(last: Option<&ControlMessage>) -> Option<ControlMessage> {
    match last {
        Some(ControlMessage::Cursor {
            window,
            x,
            y,
            shape,
            ..
        }) => Some(ControlMessage::Cursor {
            window: *window,
            x: *x,
            y: *y,
            visible: false,
            shape: *shape,
        }),
        _ => None,
    }
}

/// The pointer as a `Cursor` over the topmost streamed window it is on,
/// when it is on one whose position the host knows.
fn cursor_over(
    cursor: &CursorState,
    windows: &[WindowInfo],
    streaming: &[WindowId],
) -> Option<ControlMessage> {
    let (cx, cy) = cursor.position;
    windows
        .iter()
        .filter(|w| streaming.contains(&w.id) && w.width > 0 && w.height > 0)
        .find_map(|w| {
            let (px, py) = w.position?;
            let x = (cx - px) as f32 / w.width as f32;
            let y = (cy - py) as f32 / w.height as f32;
            ((0.0..1.0).contains(&x) && (0.0..1.0).contains(&y)).then_some(ControlMessage::Cursor {
                window: w.id,
                x: (x * 4096.0).round() / 4096.0,
                y: (y * 4096.0).round() / 4096.0,
                visible: cursor.visible,
                shape: cursor.shape,
            })
        })
}

/// How often a session's window list is looked at for changes.
const WINDOWS_POLL: Duration = Duration::from_millis(400);

/// The host's windows this session's policy lets it see.
async fn allowed_windows(
    source: &Arc<dyn WindowSource>,
    decision: &Decision,
    grant: Option<&StreamGrant>,
) -> Vec<WindowInfo> {
    let source = Arc::clone(source);
    let mut windows = tokio::task::spawn_blocking(move || source.list_windows())
        .await
        .unwrap_or_default();
    windows.retain(|w| {
        decision.window_allowed(&w.app_id, &w.title)
            && grant.is_none_or(|grant| grant.permits_window(w))
    });
    windows
}

/// Sends the window list again whenever it changes, once the client has
/// asked for it: a dialog, popup or menu a program opens reaches the
/// client as its own entry while it is open (docs/BACKENDS.md, "Window by
/// window, always").
async fn push_windows(
    source: Arc<dyn WindowSource>,
    session: Arc<Session>,
    decision: Decision,
    grant: Option<StreamGrant>,
    listed: Arc<tokio::sync::Mutex<Option<Vec<WindowInfo>>>>,
) {
    loop {
        tokio::time::sleep(WINDOWS_POLL).await;
        if listed.lock().await.is_none() {
            continue;
        }
        let windows = allowed_windows(&source, &decision, grant.as_ref()).await;
        let mut last = listed.lock().await;
        if last.as_ref() == Some(&windows) {
            continue;
        }
        if session
            .send_control(&ControlMessage::ListWindowsResponse(windows.clone()))
            .await
            .is_err()
        {
            return;
        }
        *last = Some(windows);
    }
}

/// Tells the client the host's state whenever it changes; at the start
/// only when it differs from the default state.
async fn push_host_state(
    source: Arc<dyn WindowSource>,
    session: Arc<Session>,
    policy_blocks_input: bool,
) {
    let mut last = HostState::default();
    loop {
        let asked = Arc::clone(&source);
        let Ok(state) = tokio::task::spawn_blocking(move || {
            let mut state = asked.host_state();
            state.remote_input_blocked = policy_blocks_input || !asked.accepts_remote_input();
            state
        })
        .await
        else {
            return;
        };
        if state != last {
            if session
                .send_control(&ControlMessage::HostState(state.clone()))
                .await
                .is_err()
            {
                return;
            }
            last = state;
        }
        tokio::time::sleep(WINDOWS_POLL).await;
    }
}

/// Sends the host's clipboard text to the client whenever it changes,
/// except when the change is the client's own text coming back, or more
/// than [`MAX_CLIPBOARD_BYTES`]. Stops for good once the session's input
/// is revoked (consent taken back) or the session ends.
async fn share_clipboard(
    source: Arc<dyn WindowSource>,
    session: Arc<Session>,
    last: Arc<std::sync::Mutex<Option<String>>>,
    policy_allows_input: bool,
    revoked: Arc<AtomicBool>,
) {
    if !policy_allows_input || !source.accepts_remote_input() {
        return;
    }
    let mut seen = None;
    loop {
        if revoked.load(Ordering::Acquire) {
            return;
        }
        let source_now = Arc::clone(&source);
        let Ok(current) = tokio::task::spawn_blocking(move || source_now.clipboard()).await else {
            return;
        };
        let Some((counter, text)) = current else {
            return;
        };
        if revoked.load(Ordering::Acquire) {
            return;
        }
        if seen.is_some() && seen != Some(counter) && text.len() <= MAX_CLIPBOARD_BYTES {
            let echo = last.lock().expect("clipboard").as_deref() == Some(text.as_str());
            if !echo {
                *last.lock().expect("clipboard") = Some(text.clone());
                if session
                    .send_control(&ControlMessage::Clipboard(text))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
        seen = Some(counter);
        tokio::time::sleep(CLIPBOARD_POLL).await;
    }
}

/// How often a held rumble (a game that set its motors and left them) is
/// renewed, well inside [`gamepad::MAX_RUMBLE_MS`].
const RUMBLE_RENEW: Duration = Duration::from_millis(gamepad::MAX_RUMBLE_MS as u64 / 2);
/// The least time between two rounds of rumble messages to one client.
const RUMBLE_SPACING: Duration = Duration::from_millis(15);

/// Sends what the session's virtual pads report of their motors to the
/// client: bounded, the latest change per pad, held rumble renewed while
/// the pad stays plugged in. Stops once the session's input is revoked.
async fn forward_rumble(
    session: Arc<Session>,
    rumble: gamepad::RumbleOut,
    revoked: Arc<AtomicBool>,
) {
    let mut held: [Option<(gamepad::Rumble, tokio::time::Instant)>; gamepad::MAX_PADS as usize] =
        Default::default();
    loop {
        let renew = held
            .iter()
            .flatten()
            .map(|(_, sent)| *sent + RUMBLE_RENEW)
            .min();
        tokio::select! {
            () = rumble.reported() => {}
            () = async {
                match renew {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {}
        }
        if revoked.load(Ordering::Acquire) {
            return;
        }
        let now = tokio::time::Instant::now();
        let mut out = rumble.take();
        for (pad, slot) in held.iter_mut().enumerate() {
            let pad = pad as u8;
            if !rumble.is_plugged(pad) {
                *slot = None;
                continue;
            }
            if let Some((report, sent)) = *slot {
                if now >= sent + RUMBLE_RENEW && !out.iter().any(|r| r.pad == pad) {
                    out.push(report);
                }
            }
        }
        for report in out {
            held[usize::from(report.pad)] =
                (report.duration_ms == 0 && !report.is_stop()).then_some((report, now));
            let bounded = gamepad::bounded(report);
            let message = ControlMessage::GamepadRumble {
                pad: bounded.pad,
                strong: bounded.strong,
                weak: bounded.weak,
                duration_ms: bounded.duration_ms,
            };
            if session.send_control(&message).await.is_err() {
                return;
            }
        }
        tokio::time::sleep(RUMBLE_SPACING).await;
    }
}

fn refusal(target: StreamTarget, generation: u32, reason: String) -> ControlMessage {
    ControlMessage::StreamStartResponse {
        target,
        generation,
        accepted: false,
        backend: StreamBackend::Native {
            codec: VideoCodec::H264,
        },
        track_id: None,
        handoff: None,
        reason: Some(reason),
    }
}

/// Whether a carrier sends on the session's video track (rather than a
/// connection of its own).
fn session_track(kind: BackendKind) -> bool {
    matches!(kind, BackendKind::Native | BackendKind::Desktop)
}

/// Ends a window's stream: every carrier, its track and its sound, and
/// tells the client.
async fn end_stream(
    session: &Session,
    window: WindowId,
    ended: WindowStreams,
) -> Result<(), TransportError> {
    let on_session = ended
        .carriers
        .values()
        .any(|(kind, _)| session_track(*kind));
    drop(ended);
    session.detach_audio(window).await?;
    if on_session {
        session.detach_window(window).await?;
    }
    session
        .send_control(&ControlMessage::StreamStopped(StreamTarget::Window(window)))
        .await
}

/// What adaptive quality steers a stream by, besides its track's receiver
/// reports.
struct Feedback {
    rtt: Arc<RoundTrip>,
    limits: Arc<std::sync::Mutex<StreamLimits>>,
}

/// A stream's adaptive quality, run from its frame thread about once a
/// second: what went out since the last round, the client's loss and the
/// round trip in; the encoder's quality, the status and (when it changed,
/// or every few seconds) a report to the client out.
struct Adapting {
    controller: quality::Controller,
    feedback: Feedback,
    since: Instant,
    bytes: u64,
    applied: quality::Quality,
    /// The window's own size: the last announced size over the scale it
    /// was made at.
    window: (u32, u32),
    last_report: Option<Instant>,
    reported: StreamQuality,
    last_loss_at: Option<Instant>,
    loss: f32,
}

/// How often the client hears the quality even when nothing changed.
const QUALITY_REPORT_EVERY: Duration = Duration::from_secs(5);

impl Adapting {
    fn new(feedback: Feedback) -> Self {
        let limits = *feedback.limits.lock().expect("limits");
        Adapting {
            controller: quality::Controller::new(limits),
            feedback,
            since: Instant::now(),
            bytes: 0,
            applied: quality::Quality::default(),
            window: (0, 0),
            last_report: None,
            reported: StreamQuality::default(),
            last_loss_at: None,
            loss: 0.0,
        }
    }

    fn resized(&mut self, (width, height): (u32, u32)) {
        let scale = self.applied.scale;
        self.window = (
            (width as f32 / scale).round() as u32,
            (height as f32 / scale).round() as u32,
        );
    }

    /// Counts a frame; once a second, decides. Returns a report for the
    /// client when one is due.
    fn sent(
        &mut self,
        bytes: usize,
        track: &WindowTrack,
        frames: &mut dyn FrameSource,
    ) -> Option<StreamQuality> {
        self.bytes += bytes as u64;
        let now = Instant::now();
        let elapsed = now.duration_since(self.since);
        if elapsed < Duration::from_secs(1) {
            return None;
        }
        let sent_bps = (self.bytes as f64 * 8.0 / elapsed.as_secs_f64()) as u32;
        self.since = now;
        self.bytes = 0;
        // Only a report newer than the last one counts.
        let reception = track
            .reception()
            .filter(|r| self.last_loss_at.is_none_or(|at| r.at > at));
        if let Some(reception) = reception {
            self.last_loss_at = Some(reception.at);
            self.loss = reception.loss;
        }
        let limits = *self.feedback.limits.lock().expect("limits");
        self.controller.set_limits(limits);
        let host_fps = frames.frame_rate();
        let rtt = self.feedback.rtt.last();
        let quality = self.controller.observe(
            now,
            quality::Observation {
                sent_bps,
                window: self.window,
                host_fps,
                loss: reception.map(|r| r.loss),
                rtt,
            },
        );
        if quality != self.applied {
            frames.set_quality(quality);
            self.applied = quality;
        }
        let scale = quality.scale;
        let report = StreamQuality {
            target_kbps: quality.bitrate.map(|b| b / 1000),
            sent_kbps: sent_bps / 1000,
            fps: quality.fps.unwrap_or(host_fps),
            width: (self.window.0 as f32 * scale) as u32 & !1,
            height: (self.window.1 as f32 * scale) as u32 & !1,
            loss_percent: self.loss * 100.0,
            rtt_ms: rtt.map(|r| r.as_millis() as u32),
        };
        let changed = report.target_kbps != self.reported.target_kbps
            || report.fps != self.reported.fps
            || report.height != self.reported.height;
        let due = self
            .last_report
            .is_none_or(|at| now.duration_since(at) >= QUALITY_REPORT_EVERY);
        self.reported = report;
        (changed || due).then(|| {
            self.last_report = Some(now);
            report
        })
    }
}

/// Moves frames from the encoder thread onto the track until the stream is
/// stopped, the window closes, or the session ends. Keyframe requests from
/// the client reach the encoder through `want_keyframe`; adaptive quality
/// ([`Adapting`]) steers it from the same thread.
fn feed(
    session: Arc<Session>,
    track: WindowTrack,
    mut frames: Box<dyn FrameSource>,
    feedback: Feedback,
    lifetime: FeedLifetime,
    control: Arc<HostControl>,
    serial: u64,
) {
    let FeedLifetime { stop, finished } = lifetime;
    // The first frame is always a keyframe.
    let want_keyframe = Arc::new(AtomicBool::new(true));
    let requests = track.clone();
    let flag = Arc::clone(&want_keyframe);
    let watched = Arc::clone(&control);
    let watcher = tokio::spawn(async move {
        loop {
            requests.keyframe_requested().await;
            flag.store(true, Ordering::SeqCst);
            watched.update_stream(serial, |status| status.keyframe_requests += 1);
        }
    });
    let codec = track.codec();

    let runtime = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        let mut adapting = Adapting::new(feedback);
        while !stop.load(Ordering::SeqCst) {
            let keyframe = want_keyframe.swap(false, Ordering::SeqCst);
            let Some(frame) = frames.next_frame_until(keyframe, &stop) else {
                break;
            };
            if stop.load(Ordering::SeqCst) {
                break;
            }
            if let Some((width, height)) = frame.size {
                adapting.resized((width, height));
                let resized = ControlMessage::WindowResized {
                    window: track.window(),
                    width,
                    height,
                };
                let _ = runtime.block_on(session.send_control(&resized));
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let encoder = frames.describe();
                control.update_stream(serial, |status| {
                    status.size = Some((width, height));
                    status.encoder = encoder;
                });
            }
            let key = is_keyframe(codec, &frame.data);
            let bytes = frame.data.len() as u64;
            control.update_stream(serial, |status| {
                status.frames += 1;
                status.bytes += bytes;
                status.keyframes += u64::from(key);
            });
            let written =
                runtime.block_on(track.write_frame(Bytes::from(frame.data), frame.duration));
            if written.is_err() || stop.load(Ordering::SeqCst) {
                break;
            }
            if let Some(quality) = adapting.sent(bytes as usize, &track, frames.as_mut()) {
                control.update_stream(serial, |status| status.quality = quality);
                let report = ControlMessage::StreamQuality {
                    window: track.window(),
                    quality,
                };
                let _ = runtime.block_on(session.send_control(&report));
            }
        }
        watcher.abort();
        control.streams.lock().expect("streams").remove(&serial);
        if !stop.load(Ordering::SeqCst) {
            let _ = finished.send(FinishedFeed {
                window: track.window(),
                stop,
            });
        }
    });
}

/// Plays the client's microphone, when it sends one, into the agent's
/// virtual microphone: Opus decoded here, played on a thread of its own
/// (a sink may block).
async fn receive_microphone(
    session: Arc<Session>,
    source: Arc<dyn WindowSource>,
    session_stopped: Arc<AtomicBool>,
    policy_allows_input: bool,
) {
    use windowcast_transport::RemoteTrack;
    let mut decoders = tokio::task::JoinSet::new();
    while let Ok(track) = session.next_remote_track().await {
        while decoders.try_join_next().is_some() {}
        let RemoteTrack::Microphone(mut remote) = track else {
            continue;
        };
        // Drain track announcements even for view-only peers, without opening a sink.
        if !policy_allows_input || !source.accepts_remote_input() {
            continue;
        }
        let source = Arc::clone(&source);
        let opened = tokio::task::spawn_blocking(move || source.microphone())
            .await
            .ok()
            .flatten();
        let mut sink = match opened {
            None => {
                eprintln!("a client sends its microphone; this host has no virtual microphone");
                continue;
            }
            Some(Err(e)) => {
                eprintln!("no virtual microphone: {e}");
                continue;
            }
            Some(Ok(sink)) => sink,
        };
        let Ok(mut decoder) = opus::Decoder::new(audio::RATE, opus::Channels::Stereo) else {
            continue;
        };
        let (samples_tx, samples_rx) = std::sync::mpsc::sync_channel::<Vec<i16>>(4);
        let stopped = Arc::new(AtomicBool::new(false));
        let playback_stopped = Arc::clone(&stopped);
        let session_stopped = Arc::clone(&session_stopped);
        std::thread::spawn(move || {
            for samples in samples_rx {
                if playback_stopped.load(Ordering::SeqCst) || session_stopped.load(Ordering::SeqCst)
                {
                    break;
                }
                sink.play(&samples);
            }
        });
        let playback = StopFlag(stopped);
        decoders.spawn(async move {
            let _playback = playback;
            let mut pcm = vec![0i16; 5760 * audio::CHANNELS];
            while let Ok(packet) = remote.next_packet().await {
                if let Ok(frames) = decoder.decode(&packet.data, &mut pcm, false) {
                    match samples_tx.try_send(pcm[..frames * audio::CHANNELS].to_vec()) {
                        Ok(()) | Err(std::sync::mpsc::TrySendError::Full(_)) => {}
                        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return,
                    }
                }
            }
        });
    }
}

/// Moves the window's sound from the agent's capture through Opus onto its
/// audio track until the stream stops or the capture ends.
fn feed_audio(
    track: AudioTrack,
    mut capture: Box<dyn audio::AudioSource>,
    stop: Arc<AtomicBool>,
    control: Arc<HostControl>,
    serial: u64,
    revoked: Arc<AtomicBool>,
) {
    let runtime = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        let mut packets = match audio::OpusPackets::new() {
            Ok(packets) => packets,
            Err(e) => {
                eprintln!("window {}: no Opus encoder: {e}", track.window().0);
                return;
            }
        };
        let admitted = || !stop.load(Ordering::SeqCst) && !revoked.load(Ordering::Acquire);
        loop {
            let encoded =
                match audio::next_admitted_packets(capture.as_mut(), &mut packets, admitted) {
                    Ok(Some(encoded)) => encoded,
                    Ok(None) => break,
                    Err(e) => {
                        eprintln!("window {}: audio encoding failed: {e}", track.window().0);
                        break;
                    }
                };
            let count = encoded.len() as u64;
            for packet in encoded {
                if !admitted() || !capture.is_current() {
                    return;
                }
                let written = runtime
                    .block_on(track.write_packet(Bytes::from(packet), Duration::from_millis(20)));
                if written.is_err() {
                    return;
                }
            }
            if count > 0 {
                control.update_stream(serial, |status| {
                    *status.audio_packets.get_or_insert(0) += count;
                });
            }
        }
    });
}

#[cfg(test)]
mod deliver_input_tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    type Recorded = Vec<(InputEvent, Option<WindowId>)>;

    /// Records every `input()` call it is given; everything else is unused by
    /// [`deliver_input`] and left at its default.
    struct Recording(Arc<StdMutex<Recorded>>);

    impl WindowSource for Recording {
        fn list_windows(&self) -> Vec<WindowInfo> {
            Vec::new()
        }

        fn encoders(&self) -> Vec<VideoCodec> {
            Vec::new()
        }

        fn open(
            &self,
            _window: WindowId,
            _codec: VideoCodec,
        ) -> Result<Box<dyn FrameSource>, String> {
            Err("not used by this test".into())
        }

        fn input(&self, event: &InputEvent, focus: Option<WindowId>) {
            self.0
                .lock()
                .expect("recorded events")
                .push((event.clone(), focus));
        }
    }

    /// A key held down, a mouse button held down, and a touch mid-gesture: all three
    /// are left pressed when the client vanishes. Dropping the sender (as happens when
    /// a session ends) must release every one of them, so nothing stays stuck on the
    /// host after the client that was holding it is gone.
    #[test]
    fn dropping_the_sender_releases_everything_still_held() {
        let recorded = Arc::new(StdMutex::new(Vec::new()));
        let source: Arc<dyn WindowSource> = Arc::new(Recording(Arc::clone(&recorded)));
        let window = WindowId(1);
        let (tx, thread) = deliver_input_joinable(source);

        tx.send((
            InputEvent::Key {
                keycode: 30,
                pressed: true,
            },
            Some(window),
        ))
        .unwrap();
        tx.send((
            InputEvent::PointerButton {
                window,
                button: PointerButton::Left,
                pressed: true,
            },
            None,
        ))
        .unwrap();
        tx.send((
            InputEvent::Touch {
                window,
                id: 7,
                x: 0.5,
                y: 0.5,
                phase: TouchPhase::Start,
            },
            None,
        ))
        .unwrap();
        // A key that was pressed and released before the drop must not be released
        // again: only what is still held when the sender drops should be synthesized.
        tx.send((
            InputEvent::Key {
                keycode: 31,
                pressed: true,
            },
            Some(window),
        ))
        .unwrap();
        tx.send((
            InputEvent::Key {
                keycode: 31,
                pressed: false,
            },
            Some(window),
        ))
        .unwrap();

        drop(tx);
        // The input thread releases held state once the channel closes.
        thread.join().expect("input thread");

        let events = recorded.lock().expect("recorded events");
        let released_key = events.iter().any(|(e, focus)| {
            matches!(
                e,
                InputEvent::Key {
                    keycode: 30,
                    pressed: false
                }
            ) && *focus == Some(window)
        });
        assert!(released_key, "the held key must be released: {events:?}");

        let released_button = events.iter().any(|(e, _)| {
            matches!(
                e,
                InputEvent::PointerButton {
                    window: w,
                    button: PointerButton::Left,
                    pressed: false
                } if *w == window
            )
        });
        assert!(
            released_button,
            "the held mouse button must be released: {events:?}"
        );

        let released_touch = events.iter().any(|(e, _)| {
            matches!(
                e,
                InputEvent::Touch {
                    window: w,
                    id: 7,
                    phase: TouchPhase::Cancel,
                    ..
                } if *w == window
            )
        });
        assert!(
            released_touch,
            "the held touch must be cancelled: {events:?}"
        );

        let re_released_other_key = events
            .iter()
            .filter(|(e, _)| {
                matches!(
                    e,
                    InputEvent::Key {
                        keycode: 31,
                        pressed: false
                    }
                )
            })
            .count();
        assert_eq!(
            re_released_other_key, 1,
            "a key already released before the drop must not be released again: {events:?}"
        );
    }
}

#[cfg(test)]
mod announce_tests {
    use super::*;

    fn control(name: &str) -> (Arc<HostControl>, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("windowcast-announce-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let control = HostControl::open(&HostConfig {
            listen: "127.0.0.1:0".into(),
            pairing: false,
            data_dir: dir.clone(),
        })
        .unwrap();
        (control, dir)
    }

    #[test]
    fn the_application_limits_one_device_to_its_games_windows() {
        let (control, dir) = control("limit");
        let viewer = Identity::generate().peer_id();
        let other = Identity::generate().peer_id();
        assert!(control
            .decision(&viewer)
            .window_allowed("notepad.exe", "Untitled"));
        control.limit_device(viewer, vec!["Sandustry*".into()]);
        assert!(control
            .decision(&viewer)
            .window_allowed("Sandustry.exe", "Sandustry"));
        assert!(!control
            .decision(&viewer)
            .window_allowed("notepad.exe", "Untitled"));
        // Another device is not limited by it.
        assert!(control
            .decision(&other)
            .window_allowed("notepad.exe", "Untitled"));
        control.limit_device(viewer, Vec::new());
        assert!(control
            .decision(&viewer)
            .window_allowed("notepad.exe", "Untitled"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_host_says_nothing_until_the_application_turns_announcing_on() {
        let (control, dir) = control("off");
        assert!(control.beacon(47100).is_none());
        control.set_announce(Some("Living room PC".into()));
        let beacon = control.beacon(47100).expect("announcing is on");
        assert_eq!(beacon.name, "Living room PC");
        assert_eq!(beacon.port, 47100);
        assert_eq!(beacon.device_id, control.identity.peer_id().0);
        control.set_announce(None);
        assert!(control.beacon(47100).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod limit_on_start_tests {
    use super::*;

    /// One window, for the stream-start check.
    struct Notepad;

    impl WindowSource for Notepad {
        fn list_windows(&self) -> Vec<WindowInfo> {
            vec![WindowInfo {
                id: WindowId(5),
                title: "Untitled".into(),
                app_id: "notepad.exe".into(),
                width: 640,
                height: 480,
                focused: true,
                content: windowcast_protocol::ContentHint::Text,
                owner: None,
                kind: windowcast_protocol::WindowKind::Normal,
                position: None,
            }]
        }
        fn encoders(&self) -> Vec<VideoCodec> {
            vec![VideoCodec::H264]
        }
        fn open(&self, _: WindowId, _: VideoCodec) -> Result<Box<dyn FrameSource>, String> {
            Err("not in this test".into())
        }
    }

    /// Starting a stream honours a device's limit, not only listing
    /// (mytop-project/tracker#116): with the policy open, the device's own limit
    /// still refuses a window outside it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_limit_refuses_a_stream_outside_it() {
        let dir =
            std::env::temp_dir().join(format!("windowcast-limit-start-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let control = HostControl::open(&HostConfig {
            listen: "127.0.0.1:0".into(),
            pairing: false,
            data_dir: dir.clone(),
        })
        .unwrap();
        let viewer = Identity::generate().peer_id();
        let host = Host {
            control: Arc::clone(&control),
            source: Arc::new(Notepad),
            stop: None,
        };
        assert!(
            host.window_allowed(&control.decision(&viewer), None, WindowId(5))
                .await
        );
        control.limit_device(viewer, vec!["Sandustry*".into()]);
        assert!(
            !host
                .window_allowed(&control.decision(&viewer), None, WindowId(5))
                .await
        );
        control.limit_device(viewer, vec!["notepad*".into()]);
        assert!(
            host.window_allowed(&control.decision(&viewer), None, WindowId(5))
                .await
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod serve_over_tests {
    use super::*;
    use windowcast_transport::{conduit, ClientCredential};

    /// A host with no windows: enough to answer a session.
    struct NoWindows;

    impl WindowSource for NoWindows {
        fn list_windows(&self) -> Vec<WindowInfo> {
            Vec::new()
        }
        fn encoders(&self) -> Vec<VideoCodec> {
            vec![VideoCodec::H264]
        }
        fn open(&self, _: WindowId, _: VideoCodec) -> Result<Box<dyn FrameSource>, String> {
            Err("no windows".into())
        }
    }

    /// A session over a stream and a conduit another program carries
    /// (mytop-project/tracker#113): a trusted client gets in and is answered; an
    /// unknown one is refused, since there is no PIN pairing over it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_trusted_client_is_served_over_a_carried_stream_and_conduit() {
        let dir =
            std::env::temp_dir().join(format!("windowcast-serve-over-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let client = Identity::generate();
        let mut trusted = TrustStore::default();
        trusted.pin(client.peer_id());
        trusted
            .save(&dir.join(onii_windowcast_rs::HOST_TRUST_FILE))
            .unwrap();
        let control = HostControl::open(&HostConfig {
            listen: "127.0.0.1:0".into(),
            pairing: false,
            data_dir: dir.clone(),
        })
        .unwrap();
        let mut client_trust = TrustStore::default();
        client_trust.pin(control.peer_id());

        let (host_end, client_end) = conduit::pair();
        let (host_pipe, client_pipe) = tokio::io::duplex(64 * 1024);
        let host = tokio::spawn(serve_over(
            host_pipe,
            "the tunnel".into(),
            Arc::clone(&control),
            Arc::new(NoWindows),
            host_end,
        ));
        let session = Session::over_conduit(client_end).await.unwrap();
        let established = tokio::time::timeout(
            Duration::from_secs(40),
            windowcast_transport::connect(
                client_pipe,
                session,
                &client,
                ClientCredential::Pinned(&client_trust),
            ),
        )
        .await
        .expect("signaling hung")
        .expect("a trusted client gets in");
        established
            .session
            .send_control(&ControlMessage::Ping)
            .await
            .unwrap();
        // The host says other things first (its rendezvous id): the Pong comes after them.
        let answered = tokio::time::timeout(Duration::from_secs(20), async {
            while established.session.recv_control().await.unwrap() != ControlMessage::Pong {}
        })
        .await;
        assert!(answered.is_ok(), "no Pong");
        let (sent, received) = established.session.conduit_counts().unwrap();
        assert!(sent > 0 && received > 0);
        established.session.close().await.unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(20), host).await;

        // A client the host does not know is refused: nothing pairs over a carried stream.
        let stranger = Identity::generate();
        let (host_end, client_end) = conduit::pair();
        let (host_pipe, client_pipe) = tokio::io::duplex(64 * 1024);
        let host = tokio::spawn(serve_over(
            host_pipe,
            "the tunnel".into(),
            control,
            Arc::new(NoWindows),
            host_end,
        ));
        let session = Session::over_conduit(client_end).await.unwrap();
        let refused = tokio::time::timeout(
            Duration::from_secs(40),
            windowcast_transport::connect(
                client_pipe,
                session,
                &stranger,
                ClientCredential::Pinned(&client_trust),
            ),
        )
        .await
        .expect("signaling hung");
        assert!(refused.is_err());
        let _ = tokio::time::timeout(Duration::from_secs(20), host).await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod embedded_stream_grant_tests {
    use super::*;
    use windowcast_protocol::{ContentHint, WindowKind};
    use windowcast_transport::{conduit, ClientCredential, Established};

    const WAIT: Duration = Duration::from_secs(40);

    fn listed(id: WindowId, kind: WindowKind, name: &str) -> WindowInfo {
        WindowInfo {
            id,
            title: name.into(),
            app_id: name.into(),
            width: 640,
            height: 480,
            focused: true,
            content: ContentHint::Game,
            owner: None,
            kind,
            position: None,
        }
    }

    struct Fixture;
    impl WindowSource for Fixture {
        fn list_windows(&self) -> Vec<WindowInfo> {
            vec![
                listed(WindowId(7), WindowKind::Normal, "Game"),
                listed(WindowId(8), WindowKind::Normal, "Other"),
                listed(WindowId::display(0), WindowKind::Display, "Display"),
            ]
        }
        fn encoders(&self) -> Vec<VideoCodec> {
            vec![VideoCodec::H264]
        }
        fn open(&self, _: WindowId, codec: VideoCodec) -> Result<Box<dyn FrameSource>, String> {
            assert_eq!(codec, VideoCodec::H264);
            Ok(Box::new(Pattern {
                encoder: video::OpenH264::new(250_000, 30)?,
                first: true,
            }))
        }
    }

    #[test]
    fn desktop_mix_requires_explicit_desktop_consent_and_window_audio_is_unchanged() {
        struct AudioFixture;
        impl WindowSource for AudioFixture {
            fn list_windows(&self) -> Vec<WindowInfo> {
                Fixture.list_windows()
            }
            fn encoders(&self) -> Vec<VideoCodec> {
                Fixture.encoders()
            }
            fn open(
                &self,
                window: WindowId,
                codec: VideoCodec,
            ) -> Result<Box<dyn FrameSource>, String> {
                Fixture.open(window, codec)
            }
            fn open_audio(
                &self,
                _: WindowId,
            ) -> Option<Result<Box<dyn audio::AudioSource>, String>> {
                Some(Err("window audio".into()))
            }
            fn open_display_audio(
                &self,
                _: WindowId,
            ) -> Option<Result<Box<dyn audio::AudioSource>, String>> {
                Some(Err("desktop mix".into()))
            }
        }
        let window = WindowId(7);
        let display = WindowId::display(0);
        let game = StreamGrant::GameWindows(vec!["Game".into()]);
        assert!(open_stream_audio(&AudioFixture, display, None).is_none());
        assert!(open_stream_audio(&AudioFixture, display, Some(&game)).is_none());
        assert!(
            matches!(open_stream_audio(&AudioFixture, display, Some(&StreamGrant::Desktop)), Some(Err(e)) if e == "desktop mix")
        );
        assert!(
            matches!(open_stream_audio(&AudioFixture, window, Some(&game)), Some(Err(e)) if e == "window audio")
        );
    }

    // A real encoded synthetic frame, never any compositor or desktop content.
    struct Pattern {
        encoder: video::OpenH264,
        first: bool,
    }
    impl FrameSource for Pattern {
        fn next_frame(&mut self, keyframe: bool) -> Option<EncodedFrame> {
            let duration = Duration::from_millis(33);
            std::thread::sleep(duration);
            let data = self
                .encoder
                .encode(64, 64, keyframe, |pixels| {
                    pixels.resize(64 * 64 * 3 / 2, 128);
                    Ok(())
                })
                .ok()??;
            Some(EncodedFrame {
                data,
                duration,
                size: std::mem::replace(&mut self.first, false).then_some((64, 64)),
            })
        }
    }

    type HostTask = tokio::task::JoinHandle<Result<(), TransportError>>;
    async fn connect_peer(
        control: Arc<HostControl>,
        client: &Identity,
    ) -> (Result<Established, TransportError>, HostTask) {
        connect_peer_source(control, client, Arc::new(Fixture)).await
    }

    async fn connect_peer_source(
        control: Arc<HostControl>,
        client: &Identity,
        source: Arc<dyn WindowSource>,
    ) -> (Result<Established, TransportError>, HostTask) {
        let mut trust = TrustStore::default();
        trust.pin(control.peer_id());
        let (host_end, client_end) = conduit::pair();
        let (host_pipe, client_pipe) = tokio::io::duplex(64 * 1024);
        let host = tokio::spawn(serve_over(
            host_pipe,
            "fixture".into(),
            control,
            source,
            host_end,
        ));
        let session = Session::over_conduit(client_end).await.unwrap();
        let result = tokio::time::timeout(
            WAIT,
            windowcast_transport::connect(
                client_pipe,
                session,
                client,
                ClientCredential::Pinned(&trust),
            ),
        )
        .await
        .expect("signaling timed out");
        (result, host)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_carrier_cannot_be_used_by_another_granted_viewer() {
        let dir =
            std::env::temp_dir().join(format!("windowcast-bound-carrier-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let expected = Identity::generate();
        let other = Identity::generate();
        let mut trusted = TrustStore::default();
        trusted.pin(expected.peer_id());
        trusted.pin(other.peer_id());
        trusted
            .save(&dir.join(onii_windowcast_rs::HOST_TRUST_FILE))
            .unwrap();
        let control = HostControl::open(&HostConfig {
            listen: "127.0.0.1:0".into(),
            pairing: false,
            data_dir: dir.clone(),
        })
        .unwrap();
        control.set_stream_grants(Some(std::collections::HashMap::from([
            (expected.peer_id(), StreamGrant::Desktop),
            (other.peer_id(), StreamGrant::Desktop),
        ])));
        let mut host_trust = TrustStore::default();
        host_trust.pin(control.peer_id());

        for (client, allowed) in [(&other, false), (&expected, true)] {
            let (host_end, client_end) = conduit::pair();
            let (host_pipe, client_pipe) = tokio::io::duplex(64 * 1024);
            let host = tokio::spawn(serve_over_for_peer(
                host_pipe,
                "paired carrier".into(),
                control.clone(),
                Arc::new(Fixture),
                host_end,
                expected.peer_id(),
            ));
            let session = Session::over_conduit(client_end).await.unwrap();
            let result = tokio::time::timeout(
                WAIT,
                windowcast_transport::connect(
                    client_pipe,
                    session,
                    client,
                    ClientCredential::Pinned(&host_trust),
                ),
            )
            .await
            .expect("signaling timed out");
            if allowed {
                let connected = result.expect("expected viewer refused");
                assert_eq!(windows(&connected.session).await.len(), 3);
                let _ = connected.session.close().await;
            } else {
                assert!(
                    result.is_err(),
                    "another granted viewer used the wrong carrier"
                );
            }
            let _ = tokio::time::timeout(WAIT, host).await.expect("host hung");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn windows(session: &Session) -> Vec<WindowInfo> {
        session
            .send_control(&ControlMessage::ListWindowsRequest)
            .await
            .unwrap();
        tokio::time::timeout(WAIT, async {
            loop {
                if let ControlMessage::ListWindowsResponse(windows) =
                    session.recv_control().await.unwrap()
                {
                    break windows;
                }
            }
        })
        .await
        .expect("window list")
    }

    async fn ping(session: &Session) {
        session.send_control(&ControlMessage::Ping).await.unwrap();
        tokio::time::timeout(WAIT, async {
            while session.recv_control().await.unwrap() != ControlMessage::Pong {}
        })
        .await
        .expect("Pong");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn validated_desktop_consent_denies_admission_and_ends_encrypted_audio() {
        use windowcast_transport::RemoteTrack;

        struct SoundFixture {
            held: Arc<AtomicBool>,
            released: Arc<AtomicBool>,
            dropped: Arc<AtomicBool>,
        }
        impl WindowSource for SoundFixture {
            fn list_windows(&self) -> Vec<WindowInfo> {
                Fixture.list_windows()
            }
            fn encoders(&self) -> Vec<VideoCodec> {
                Fixture.encoders()
            }
            fn open(
                &self,
                window: WindowId,
                codec: VideoCodec,
            ) -> Result<Box<dyn FrameSource>, String> {
                Fixture.open(window, codec)
            }
            fn open_display_audio(
                &self,
                _: WindowId,
            ) -> Option<Result<Box<dyn audio::AudioSource>, String>> {
                Some(Ok(Box::new(SoundRead {
                    first: true,
                    held: Arc::clone(&self.held),
                    released: Arc::clone(&self.released),
                    dropped: Arc::clone(&self.dropped),
                })))
            }
        }
        struct SoundRead {
            first: bool,
            held: Arc<AtomicBool>,
            released: Arc<AtomicBool>,
            dropped: Arc<AtomicBool>,
        }
        impl Drop for SoundRead {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::Release);
            }
        }
        impl audio::AudioSource for SoundRead {
            fn next_samples(&mut self) -> Option<Vec<i16>> {
                if std::mem::replace(&mut self.first, false) {
                    return Some(vec![4000; 960 * 2]);
                }
                self.held.store(true, Ordering::Release);
                let deadline = Instant::now() + Duration::from_secs(10);
                while !self.released.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Some(vec![8000; 960 * 2])
            }
        }

        let dir =
            std::env::temp_dir().join(format!("windowcast-validated-audio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let viewer = Identity::generate();
        let mut trust = TrustStore::default();
        trust.pin(viewer.peer_id());
        trust
            .save(&dir.join(onii_windowcast_rs::HOST_TRUST_FILE))
            .unwrap();
        let control = HostControl::open(&HostConfig {
            listen: "127.0.0.1:0".into(),
            pairing: false,
            data_dir: dir.clone(),
        })
        .unwrap();
        let allowed = Arc::new(AtomicBool::new(false));
        let gate = Arc::clone(&allowed);
        let validator: GrantValidator = Arc::new(move |_| gate.load(Ordering::Acquire));
        let scopes = HashMap::from([(viewer.peer_id(), StreamGrant::Desktop)]);
        let held = Arc::new(AtomicBool::new(false));
        let released = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        let source: Arc<dyn WindowSource> = Arc::new(SoundFixture {
            held: Arc::clone(&held),
            released: Arc::clone(&released),
            dropped: Arc::clone(&dropped),
        });
        control.set_validated_stream_grants(scopes.clone(), Arc::clone(&validator));
        let (denied, denied_task) =
            connect_peer_source(Arc::clone(&control), &viewer, Arc::clone(&source)).await;
        assert!(
            denied.is_err(),
            "persisted gate overrides an in-memory Desktop grant"
        );
        assert!(tokio::time::timeout(WAIT, denied_task)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        assert!(!held.load(Ordering::Acquire));

        allowed.store(true, Ordering::Release);
        let (session, task) = connect_peer_source(Arc::clone(&control), &viewer, source).await;
        let session = session.expect("current persistent consent");
        let desktop = WindowId::display(0);
        session
            .session
            .send_control(&ControlMessage::StreamStartRequest {
                target: StreamTarget::Window(desktop),
                generation: 1,
                options: StreamOptions {
                    backend: BackendKind::Native,
                    codecs: vec![VideoCodec::H264],
                    limits: StreamLimits::default(),
                },
            })
            .await
            .unwrap();
        tokio::time::timeout(WAIT, async {
            loop {
                if let ControlMessage::StreamStartResponse {
                    accepted,
                    generation: 1,
                    ..
                } = session.session.recv_control().await.unwrap()
                {
                    assert!(accepted);
                    break;
                }
            }
        })
        .await
        .expect("desktop start");
        let mut remote = tokio::time::timeout(WAIT, async {
            loop {
                if let RemoteTrack::Audio(audio) =
                    session.session.next_remote_track().await.unwrap()
                {
                    break audio;
                }
            }
        })
        .await
        .expect("desktop audio track");
        let packet = tokio::time::timeout(WAIT, remote.next_packet())
            .await
            .unwrap()
            .unwrap();
        assert!(!packet.data.is_empty());
        let mut decoder = opus::Decoder::new(audio::RATE, opus::Channels::Stereo).unwrap();
        assert_eq!(
            decoder
                .decode(&packet.data, &mut vec![0i16; 960 * 2], false)
                .unwrap(),
            960
        );
        tokio::time::timeout(WAIT, async {
            while !held.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        allowed.store(false, Ordering::Release);
        control.set_validated_stream_grants(scopes, validator);
        released.store(true, Ordering::Release);
        assert!(tokio::time::timeout(WAIT, task)
            .await
            .unwrap()
            .unwrap()
            .is_ok());
        tokio::time::timeout(WAIT, async {
            while session.session.recv_control().await.is_ok() {}
        })
        .await
        .expect("revoked control channel ended");
        tokio::time::timeout(WAIT, async {
            while !dropped.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("revoked capture dropped");
        // The WebRTC remote track need not emit an ending event on session
        // teardown. The control channel and capture above must actually close;
        // the released read must not create another packet.
        assert!(
            !matches!(
                tokio::time::timeout(Duration::from_millis(500), remote.next_packet()).await,
                Ok(Ok(_))
            ),
            "the read released after revocation cannot yield a second encrypted packet"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn authenticated_grants_filter_desktop_and_revoke_only_changed_peer() {
        let dir =
            std::env::temp_dir().join(format!("windowcast-stream-grants-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = Identity::generate();
        let b = Identity::generate();
        let mut trusted = TrustStore::default();
        trusted.pin(a.peer_id());
        trusted.pin(b.peer_id());
        trusted
            .save(&dir.join(onii_windowcast_rs::HOST_TRUST_FILE))
            .unwrap();
        let control = HostControl::open(&HostConfig {
            listen: "127.0.0.1:0".into(),
            pairing: false,
            data_dir: dir.clone(),
        })
        .unwrap();
        // Shared pairing alone must not grant admission.
        control.set_stream_grants(Some(HashMap::new()));
        let (denied, task) = connect_peer(Arc::clone(&control), &a).await;
        assert!(
            denied.is_err(),
            "a pinned but ungranted peer must be refused"
        );
        assert!(tokio::time::timeout(WAIT, task)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        assert!(control.clients().is_empty());

        let game = StreamGrant::GameWindows(vec!["Game".into()]);
        control.set_stream_grants(Some(HashMap::from([
            (a.peer_id(), StreamGrant::Desktop),
            (b.peer_id(), game.clone()),
        ])));
        let (a_session, a_task) = connect_peer(Arc::clone(&control), &a).await;
        let a_session = a_session.expect("desktop grant");
        let (b_session, b_task) = connect_peer(Arc::clone(&control), &b).await;
        let b_session = b_session.expect("game grant");
        assert_eq!(windows(&a_session.session).await.len(), 3);
        let b_windows = windows(&b_session.session).await;
        assert_eq!(
            b_windows.iter().map(|w| w.id).collect::<Vec<_>>(),
            vec![WindowId(7)]
        );
        // A forged start request for a display cannot bypass the list.
        let target = StreamTarget::Window(WindowId::display(0));
        b_session
            .session
            .send_control(&ControlMessage::StreamStartRequest {
                target,
                generation: 1,
                options: StreamOptions {
                    backend: BackendKind::Native,
                    codecs: vec![VideoCodec::H264],
                    limits: StreamLimits::default(),
                },
            })
            .await
            .unwrap();
        tokio::time::timeout(WAIT, async {
            loop {
                if let ControlMessage::StreamStartResponse {
                    accepted,
                    generation: 1,
                    ..
                } = b_session.session.recv_control().await.unwrap()
                {
                    assert!(!accepted);
                    break;
                }
            }
        })
        .await
        .expect("rejected forged display start");

        // Streaming-only consent does not grant the command/file service.
        use windowcast_protocol::command::{ChannelId, ChannelKind, CommandMessage};
        let id = ChannelId(9);
        b_session
            .session
            .send_control(&ControlMessage::Command(CommandMessage::Open {
                id,
                kind: ChannelKind::Files,
            }))
            .await
            .unwrap();
        tokio::time::timeout(WAIT, async {
            loop {
                if let ControlMessage::Command(CommandMessage::Refused {
                    id: refused,
                    reason,
                }) = b_session.session.recv_control().await.unwrap()
                {
                    assert_eq!(refused, id);
                    assert!(reason.contains("does not allow commands"));
                    break;
                }
            }
        })
        .await
        .expect("file service refused");

        // Start actual synthetic H.264 desktop media as the authorized peer.
        let desktop = WindowId::display(0);
        a_session
            .session
            .send_control(&ControlMessage::StreamStartRequest {
                target: StreamTarget::Window(desktop),
                generation: 2,
                options: StreamOptions {
                    backend: BackendKind::Native,
                    codecs: vec![VideoCodec::H264],
                    limits: StreamLimits::default(),
                },
            })
            .await
            .unwrap();
        tokio::time::timeout(WAIT, async {
            loop {
                if let ControlMessage::StreamStartResponse {
                    accepted,
                    generation: 2,
                    ..
                } = a_session.session.recv_control().await.unwrap()
                {
                    assert!(accepted);
                    break;
                }
            }
        })
        .await
        .expect("authorized desktop stream");
        let mut remote = tokio::time::timeout(WAIT, a_session.session.next_remote_window())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(remote.window(), desktop);
        let frame = tokio::time::timeout(WAIT, remote.next_frame())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(frame.codec, VideoCodec::H264);
        assert!(!frame.data.is_empty());
        assert!(control
            .streams()
            .iter()
            .any(|s| s.peer == a.peer_id() && s.window == desktop));

        // Downgrade an *active* desktop media session; the game peer stays connected.
        control.set_stream_grants(Some(HashMap::from([
            (a.peer_id(), game.clone()),
            (b.peer_id(), game.clone()),
        ])));
        assert!(tokio::time::timeout(WAIT, a_task)
            .await
            .unwrap()
            .unwrap()
            .is_ok());
        tokio::time::timeout(WAIT, async {
            while a_session.session.recv_control().await.is_ok() {}
        })
        .await
        .expect("revoked desktop session closed");
        tokio::time::timeout(WAIT, async {
            while control.streams().iter().any(|s| s.peer == a.peer_id()) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("revoked desktop frame source stopped");
        ping(&b_session.session).await;
        assert_eq!(
            control.clients().iter().map(|c| c.peer).collect::<Vec<_>>(),
            vec![b.peer_id()]
        );

        control.set_stream_grants(Some(HashMap::from([(b.peer_id(), game)])));
        let (denied, denied_task) = connect_peer(Arc::clone(&control), &a).await;
        assert!(denied.is_err());
        assert!(tokio::time::timeout(WAIT, denied_task)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        ping(&b_session.session).await;
        assert!(
            control.trusted().await.contains(&a.peer_id()),
            "desktop revocation cannot erase shared pairing"
        );
        control.set_stream_grants(Some(HashMap::new()));
        assert!(tokio::time::timeout(WAIT, b_task)
            .await
            .unwrap()
            .unwrap()
            .is_ok());
        assert!(control.clients().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod feed_completion_tests {
    use super::*;

    #[test]
    fn old_feed_cannot_match_a_replacement_with_the_same_generation() {
        let mut streams = WindowStreams::default();
        let old_stop = Arc::new(AtomicBool::new(false));
        let replacement_stop = Arc::new(AtomicBool::new(false));
        let stream = |stop: &Arc<AtomicBool>| Stream {
            stop: Arc::clone(stop),
            limits: Arc::new(std::sync::Mutex::new(StreamLimits::default())),
            _handoff: None,
        };

        streams
            .carriers
            .insert(7, (BackendKind::Native, stream(&old_stop)));
        assert_eq!(streams.generation_for(&old_stop), Some(7));
        streams
            .carriers
            .insert(7, (BackendKind::Native, stream(&replacement_stop)));
        assert_eq!(streams.generation_for(&old_stop), None);
        assert_eq!(streams.generation_for(&replacement_stop), Some(7));
    }
}
