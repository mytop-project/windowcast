//! Application windows of a guest host, with sound and input, under the
//! host's existing authenticated pairing and stream grants (host-core
//! `StreamGrant`). Synthetic only: a generated 440 Hz tone and a recording
//! input sink on loopback; no desktop, audio device or real guest.
//!
//! What is shown here is what a viewer may rely on:
//! - sound is granted when the host sends it, and the PCM decoded from it is
//!   the tone (the same `Playback` the Linux stream window pipes to the
//!   sound server);
//! - input reaches only a window this session streams;
//! - a revoked grant ends the session, its sound and its input;
//! - a viewer without a grant, or a host with another identity, gets
//!   nothing;
//! - input the host refuses is reported (`remote_input_blocked`) and never
//!   delivered, while sound, which is a separate grant, still plays.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windowcast_cli_tools::testpattern::{TestPatternWithTone, WINDOW};
use windowcast_client::playback::Playback;
use windowcast_client::{AudioPoll, Client, ClientSession, Event};
use windowcast_host::audio::AudioSource;
use windowcast_host::{FrameSource, HostConfig, HostControl, StreamGrant, WindowSource};
use windowcast_identity::{Identity, PeerId, TrustStore};
use windowcast_protocol::{InputEvent, VideoCodec, WindowId, WindowInfo};

const WAIT: Duration = Duration::from_secs(20);
const APP: &str = "windowcast.testpattern";

/// The input a guest host was given, with the window that had focus.
type Inputs = Arc<Mutex<Vec<(InputEvent, Option<WindowId>)>>>;

/// The tone host, recording the input it is given.
struct Guest {
    inputs: Inputs,
    accepts_input: bool,
}

impl WindowSource for Guest {
    fn list_windows(&self) -> Vec<WindowInfo> {
        TestPatternWithTone.list_windows()
    }
    fn encoders(&self) -> Vec<VideoCodec> {
        TestPatternWithTone.encoders()
    }
    fn open(&self, window: WindowId, codec: VideoCodec) -> Result<Box<dyn FrameSource>, String> {
        TestPatternWithTone.open(window, codec)
    }
    fn open_audio(&self, window: WindowId) -> Option<Result<Box<dyn AudioSource>, String>> {
        TestPatternWithTone.open_audio(window)
    }
    fn input(&self, event: &InputEvent, focus: Option<WindowId>) {
        self.inputs.lock().unwrap().push((event.clone(), focus));
    }
    fn accepts_remote_input(&self) -> bool {
        self.accepts_input
    }
}

struct Rig {
    _runtime: tokio::runtime::Runtime,
    control: Arc<HostControl>,
    address: String,
    host: PeerId,
    client: Client,
    viewer: PeerId,
    inputs: Inputs,
    // Last: fields drop in order, so the directories outlive the runtime,
    // host and client that use them.
    _dirs: [TempDir; 2],
}

/// A private directory this test created and owns: a fresh name each time,
/// made with `create_dir` (which fails rather than reuse an existing path,
/// so nothing pre-existing or planted is ever adopted or deleted), mode 0700
/// on Unix. Only what it created is removed, when it is dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for _ in 0..100 {
            let dir = std::env::temp_dir().join(format!(
                "windowcast-guest-{name}-{}-{nanos}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            match builder.create(&dir) {
                Ok(()) => return TempDir(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("cannot create a temporary directory: {e}"),
            }
        }
        panic!("no unused temporary directory name");
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A host and a viewer that trust each other (the pairing), with the
/// viewer granted `grant` unless it is `None`.
fn rig(name: &str, accepts_input: bool, grant: Option<StreamGrant>) -> Rig {
    let host_tmp = TempDir::new(&format!("{name}-host"));
    let client_tmp = TempDir::new(&format!("{name}-client"));
    let host_dir = host_tmp.path().to_path_buf();
    let client_dir = client_tmp.path().to_path_buf();
    let host = Identity::load_or_generate(&host_dir.join("agent-identity.key"))
        .unwrap()
        .peer_id();
    let viewer = Identity::load_or_generate(&client_dir.join("client-identity.key"))
        .unwrap()
        .peer_id();
    let mut trust = TrustStore::default();
    trust.pin(viewer);
    trust.save(&host_dir.join("agent-trusted-clients")).unwrap();
    let mut trust = TrustStore::default();
    trust.pin(host);
    trust
        .save(&client_dir.join("client-trusted-hosts"))
        .unwrap();

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let control = HostControl::open(&HostConfig {
        listen: address.clone(),
        pairing: false,
        data_dir: host_dir,
    })
    .unwrap();
    control.set_stream_grants(Some(match grant {
        Some(grant) => HashMap::from([(viewer, grant)]),
        None => HashMap::new(),
    }));
    let inputs = Arc::new(Mutex::new(Vec::new()));
    runtime.spawn(windowcast_host::serve_with(
        listener,
        Arc::clone(&control),
        Arc::new(Guest {
            inputs: Arc::clone(&inputs),
            accepts_input,
        }),
    ));
    Rig {
        _runtime: runtime,
        control,
        address,
        host,
        client: Client::new(&client_dir).unwrap(),
        viewer,
        inputs,
        _dirs: [host_tmp, client_tmp],
    }
}

fn app_grant() -> StreamGrant {
    StreamGrant::GameWindows(vec![APP.into()])
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn next_event(session: &ClientSession, what: &str, matches: impl Fn(&Event) -> bool) -> Event {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(Instant::now() < deadline, "event did not arrive: {what}");
        if let Some(event) = session.next_event(Duration::from_millis(100)) {
            if matches(&event) {
                return event;
            }
        }
    }
}

fn stream(session: &ClientSession) {
    session.start_window(WINDOW, &[VideoCodec::H264]).unwrap();
    next_event(session, "the stream", |e| {
        matches!(e, Event::StreamStarted { .. })
    });
}

fn pointer(window: u64) -> InputEvent {
    InputEvent::PointerMove {
        window: WindowId(window),
        x: 0.5,
        y: 0.5,
    }
}

/// Decodes `count` packets into PCM exactly as the Linux window's player
/// does, and says how many arrived.
fn play(session: &ClientSession, count: u64) -> Playback<Vec<u8>> {
    let mut playback = Playback::new(Vec::new()).unwrap();
    let deadline = Instant::now() + WAIT;
    while playback.packets() < count {
        assert!(
            Instant::now() < deadline,
            "only {} audio packets",
            playback.packets()
        );
        if let AudioPoll::Packet(packet) = session.next_audio(WINDOW, Duration::from_millis(100)) {
            playback
                .push(&packet.data, packet.after_loss, false)
                .unwrap();
        }
    }
    playback
}

/// The loudest sample and the frequency, from rising zero crossings of the
/// left channel in the second half (clear of the codec's start).
fn peak_and_hz(pcm: &[u8]) -> (i32, f64) {
    let left: Vec<i16> = pcm
        .as_chunks::<4>()
        .0
        .iter()
        .map(|f| i16::from_le_bytes([f[0], f[1]]))
        .collect();
    let tail = &left[left.len() / 2..];
    let peak = tail.iter().map(|s| i32::from(*s).abs()).max().unwrap_or(0);
    let rising = tail.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
    (peak, rising as f64 / (tail.len() as f64 / 48_000.0))
}

#[test]
fn a_granted_application_window_plays_real_sound_and_takes_input_only_for_its_stream() {
    let rig = rig("granted", true, Some(app_grant()));
    let session = rig.client.connect(&rig.address, None).unwrap();
    // The session is with the identity the viewer pinned at pairing.
    assert_eq!(session.host_id(), rig.host.to_hex());
    stream(&session);

    // Sound: real packets, decoding to the host's tone, not silence.
    let playback = play(&session, 40);
    let (peak, hz) = peak_and_hz(&playback.into_sink());
    assert!(peak > 6000, "the tone is quiet or absent: peak {peak}");
    assert!((420.0..460.0).contains(&hz), "wrong pitch: {hz} Hz");

    // Input: a window this session does not stream is unreachable; the
    // streamed one, and the keys that follow its focus, get through.
    session.send_input(pointer(99)).unwrap();
    session.send_input(pointer(WINDOW.0)).unwrap();
    session
        .send_input(InputEvent::Key {
            keycode: 30,
            pressed: true,
        })
        .unwrap();
    wait_for("input at the host", || {
        rig.inputs.lock().unwrap().len() >= 2
    });
    std::thread::sleep(Duration::from_millis(300));
    let got = rig.inputs.lock().unwrap().clone();
    assert_eq!(got.len(), 2, "unexpected input: {got:?}");
    assert!(got.iter().all(|(_, focus)| *focus == Some(WINDOW)));
    assert!(matches!(
        got[0].0,
        InputEvent::PointerMove { window, .. } if window == WINDOW
    ));
    assert!(matches!(got[1].0, InputEvent::Key { keycode: 30, .. }));
}

#[test]
fn revoking_the_grant_ends_the_session_its_sound_and_its_input() {
    let rig = rig("revoked", true, Some(app_grant()));
    let session = rig.client.connect(&rig.address, None).unwrap();
    stream(&session);
    play(&session, 10);
    session.send_input(pointer(WINDOW.0)).unwrap();
    wait_for("input at the host", || {
        !rig.inputs.lock().unwrap().is_empty()
    });
    let delivered = rig.inputs.lock().unwrap().len();

    // The host's owner withdraws consent; pairing is untouched.
    rig.control.set_stream_grants(Some(HashMap::new()));
    next_event(&session, "the session ending", |e| {
        matches!(e, Event::Closed)
    });
    wait_for("the host to drop the viewer", || {
        rig.control.clients().is_empty()
    });
    // No sound after it: what was queued drains, then nothing.
    let quiet_since = Instant::now();
    let mut idle = Duration::ZERO;
    while idle < Duration::from_secs(1) {
        assert!(quiet_since.elapsed() < WAIT, "sound never stopped");
        match session.next_audio(WINDOW, Duration::from_millis(100)) {
            AudioPoll::Packet(_) => idle = Duration::ZERO,
            AudioPoll::Timeout => idle += Duration::from_millis(100),
            AudioPoll::Ended => break,
        }
    }
    // No input after it, whether or not the client still accepts the call.
    let _ = session.send_input(pointer(WINDOW.0));
    let _ = session.send_input(InputEvent::Key {
        keycode: 31,
        pressed: true,
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.inputs.lock().unwrap().len(), delivered);
    // A viewer that comes back is refused until it is granted again.
    assert!(rig.client.connect(&rig.address, None).is_err());
}

#[test]
fn a_paired_viewer_without_a_grant_gets_no_session_sound_or_input() {
    let rig = rig("ungranted", true, None);
    assert!(rig.client.connect(&rig.address, None).is_err());
    assert!(rig.control.clients().is_empty());
    assert!(rig.control.streams().is_empty());
    assert!(rig.inputs.lock().unwrap().is_empty());
    // Granting it later admits it; nothing was cached from the refusal.
    rig.control
        .set_stream_grants(Some(HashMap::from([(rig.viewer, app_grant())])));
    assert!(rig.client.connect(&rig.address, None).is_ok());
}

#[test]
fn input_the_host_refuses_is_reported_and_never_delivered_while_sound_still_plays() {
    let rig = rig("refused", false, Some(app_grant()));
    let session = rig.client.connect(&rig.address, None).unwrap();
    // Said before anything is sent, so a viewer never shows input as on.
    next_event(&session, "the host refusing input", |e| {
        matches!(
            e,
            Event::HostState {
                remote_input_blocked: true,
                ..
            }
        )
    });
    stream(&session);
    let _ = session.send_input(pointer(WINDOW.0));
    let _ = session.send_input(InputEvent::Key {
        keycode: 30,
        pressed: true,
    });
    // Sound is its own grant: it plays even though input does not.
    let (peak, _) = peak_and_hz(&play(&session, 20).into_sink());
    assert!(peak > 6000);
    std::thread::sleep(Duration::from_millis(500));
    assert!(rig.inputs.lock().unwrap().is_empty());
}

#[test]
fn a_host_with_another_identity_is_refused_even_at_the_same_address() {
    let rig = rig("pinned", true, Some(app_grant()));
    // A second host, trusted by nobody this client knows.
    let other = rig2_host("impostor");
    assert_ne!(other.1, rig.host);
    let error = rig.client.connect(&other.0, None);
    assert!(error.is_err(), "an unpinned host was accepted");
    // The pinned one still works for the same client.
    let session = rig.client.connect(&rig.address, None).unwrap();
    assert_eq!(session.host_id(), rig.host.to_hex());
}

/// Another host on its own port, in its own data folder: its address and
/// peer ID. It trusts everyone this test would present, so only the
/// client's pin of the real host can refuse it.
fn rig2_host(name: &str) -> (String, PeerId, tokio::runtime::Runtime, TempDir) {
    let tmp = TempDir::new(name);
    let dir = tmp.path().to_path_buf();
    let id = Identity::load_or_generate(&dir.join("agent-identity.key"))
        .unwrap()
        .peer_id();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let address = listener.local_addr().unwrap().to_string();
    runtime.spawn(windowcast_host::serve(
        listener,
        HostConfig {
            listen: address.clone(),
            pairing: false,
            data_dir: dir,
        },
        Arc::new(Guest {
            inputs: Arc::default(),
            accepts_input: true,
        }),
    ));
    (address, id, runtime, tmp)
}
