//! The Linux agent end to end under KDE Plasma's KWin: a test window
//! painting one colour is found in KWin's window list, captured through
//! KWin's screencast (the window alone, and its rectangle of the desktop
//! for the desktop backend), streamed over loopback and decoded, and a
//! client's click and keys reach it through KWin's fake input. Needs a
//! running KWin with PipeWire (CI starts a virtual one), so it runs where
//! `WINDOWCAST_TEST_KWIN` is set and is skipped elsewhere.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windowcast_agent_linux::{KdeSource, Options};
use windowcast_cli_tools::H264Check;
use windowcast_client::{Client, ClientSession, Event, FramePoll};
use windowcast_host::HostConfig;
use windowcast_host::WindowSource;
use windowcast_identity::{Identity, TrustStore};
use windowcast_protocol::{BackendKind, InputEvent, PointerButton, VideoCodec, WindowId};

const WAIT: Duration = Duration::from_secs(20);
const TITLE: &str = "windowcast kwin test";
/// 0x3366cc in BT.601 studio range, as the decoder reports the centre.
const COLOUR_YUV: (u8, u8, u8) = (100, 180, 98);

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("windowcast-kwin-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn wait_for<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(value) = found() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The test window, ended however the test ends.
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn close_to(a: u8, b: u8) -> bool {
    (i32::from(a) - i32::from(b)).abs() <= 4
}

/// What KWin says when it composites without OpenGL (as on a machine with
/// no GPU): it cannot screencast then.
const NO_OPENGL: &str = "Unsupported compositing type";

/// Streams `window` over `backend` and checks the centre of the decoded
/// picture is the window's colour. False when KWin cannot screencast
/// here ([`NO_OPENGL`]).
fn check_stream(session: &ClientSession, window: WindowId, backend: BackendKind) -> bool {
    session.set_rules(vec![windowcast_protocol::selection::BackendRule {
        when: Default::default(),
        backend,
    }]);
    session.start_window(window, &[VideoCodec::H264]).unwrap();
    let started = wait_for("the stream to start", || {
        match session.next_event(Duration::from_millis(100)) {
            Some(Event::StreamStarted { backend: got, .. }) => {
                assert_eq!(got, backend);
                Some(true)
            }
            Some(Event::StreamRefused { reason, .. }) if reason.contains(NO_OPENGL) => Some(false),
            Some(Event::StreamRefused { reason, .. }) => panic!("refused: {reason}"),
            _ => None,
        }
    });
    if !started {
        return false;
    }
    let mut check = H264Check::new().unwrap();
    for _ in 0..3 {
        match session.next_frame(window, WAIT) {
            FramePoll::Frame(frame) => check.decode(&frame.data).unwrap(),
            _ => panic!("no frame over {backend:?}"),
        }
    }
    let centre = check.center.expect("a decoded picture");
    println!(
        "{backend:?}: {:?} centre {centre:?}",
        check.dimensions.unwrap()
    );
    assert!(
        close_to(centre.0, COLOUR_YUV.0)
            && close_to(centre.1, COLOUR_YUV.1)
            && close_to(centre.2, COLOUR_YUV.2),
        "{backend:?}: centre {centre:?}, expected {COLOUR_YUV:?}"
    );
    session.stop_window(window).unwrap();
    wait_for("the stream to stop", || {
        matches!(
            session.next_event(Duration::from_millis(100)),
            Some(Event::StreamStopped { .. })
        )
        .then_some(())
    });
    true
}

/// Whole-desktop mode: the display is listed and its stream decodes at
/// the display's size.
fn check_display(session: &ClientSession) {
    session.request_windows().unwrap();
    let display = wait_for("the display in the list", || {
        match session.next_event(Duration::from_millis(100)) {
            Some(Event::Windows { windows, .. }) => windows
                .into_iter()
                .find(|w| w.kind == windowcast_protocol::WindowKind::Display),
            _ => None,
        }
    });
    println!(
        "display {:?}: {}x{}",
        display.title, display.width, display.height
    );
    assert_eq!(display.id, WindowId::display(0));
    session.set_rules(Vec::new());
    session
        .start_window(display.id, &[VideoCodec::H264])
        .unwrap();
    wait_for("the display's stream to start", || {
        match session.next_event(Duration::from_millis(100)) {
            Some(Event::StreamStarted { .. }) => Some(()),
            Some(Event::StreamRefused { reason, .. }) => panic!("refused: {reason}"),
            _ => None,
        }
    });
    let mut check = H264Check::new().unwrap();
    for _ in 0..3 {
        match session.next_frame(display.id, WAIT) {
            FramePoll::Frame(frame) => check.decode(&frame.data).unwrap(),
            _ => panic!("no frame from the display"),
        }
    }
    let (width, height) = check.dimensions.unwrap();
    println!("display picture {width}x{height}");
    assert!(width >= 640 && height >= 360, "{width}x{height}");
    session.stop_window(display.id).unwrap();
    wait_for("the stream to stop", || {
        matches!(
            session.next_event(Duration::from_millis(100)),
            Some(Event::StreamStopped { .. })
        )
        .then_some(())
    });
}

#[test]
fn a_window_streams_and_takes_input_under_kwin() {
    if std::env::var_os("WINDOWCAST_TEST_KWIN").is_none() {
        println!("skipped: needs a running KWin; set WINDOWCAST_TEST_KWIN to run");
        return;
    }
    let mut child = KillOnDrop(
        Command::new(env!("CARGO_BIN_EXE_windowcast-test-window"))
            .args([TITLE, "3366cc"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let lines = Arc::clone(&lines);
        let stdout = child.0.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                lines.lock().unwrap().push(line);
            }
        });
    }
    let saw = |prefix: &str| {
        lines
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|line| line.starts_with(prefix))
            .cloned()
    };
    wait_for("the window", || saw("ready"));

    let source = Arc::new(KdeSource::new(Options::default()).expect("KWin lets the agent in"));
    let window = wait_for("the window in KWin's list", || {
        source
            .list_windows()
            .into_iter()
            .find(|w| w.title == TITLE && w.width > 0)
    });
    println!(
        "window {} {}x{} at {:?}",
        window.id.0, window.width, window.height, window.position
    );
    assert!(source.accepts_remote_input(), "KWin offers no fake input");
    let id = window.id;
    // The size the window drew at, once KWin placed it.
    let size = saw("ready").unwrap();
    let (width, height) = size[6..].split_once('x').unwrap();
    let (width, height): (f32, f32) = (width.parse().unwrap(), height.parse().unwrap());

    let host_dir = temp_dir("host");
    let client_dir = temp_dir("client");
    let host_id = Identity::load_or_generate(&host_dir.join("agent-identity.key"))
        .unwrap()
        .peer_id();
    let client_id = Identity::load_or_generate(&client_dir.join("client-identity.key"))
        .unwrap()
        .peer_id();
    let mut trust = TrustStore::default();
    trust.pin(client_id);
    trust.save(&host_dir.join("agent-trusted-clients")).unwrap();
    let mut trust = TrustStore::default();
    trust.pin(host_id);
    trust
        .save(&client_dir.join("client-trusted-hosts"))
        .unwrap();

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
            data_dir: host_dir.clone(),
        },
        source,
    ));

    let client = Client::new(&client_dir).unwrap();
    let session = client.connect(&address, None).unwrap();
    session.request_windows().unwrap();
    wait_for("the window list", || {
        matches!(
            session.next_event(Duration::from_millis(100)),
            Some(Event::Windows { .. })
        )
        .then_some(())
    });

    if !check_stream(&session, id, BackendKind::Native) {
        // Listing, and KWin letting the agent in, are checked; the
        // pictures and input need a KWin that composites with OpenGL.
        println!(
            "KWin here composites without OpenGL, so it cannot screencast: \
             the window list was checked, streaming and input were not"
        );
        return;
    }
    assert!(check_stream(&session, id, BackendKind::Desktop));
    check_display(&session);

    // Input needs a streamed window: stream it again, then click a
    // quarter of the way across, half way down, and press A.
    session.set_rules(Vec::new());
    session.start_window(id, &[VideoCodec::H264]).unwrap();
    wait_for("the stream to start", || {
        matches!(
            session.next_event(Duration::from_millis(100)),
            Some(Event::StreamStarted { .. })
        )
        .then_some(())
    });
    assert!(matches!(session.next_frame(id, WAIT), FramePoll::Frame(_)));
    for event in [
        InputEvent::PointerMove {
            window: id,
            x: 0.25,
            y: 0.5,
        },
        InputEvent::PointerButton {
            window: id,
            button: PointerButton::Left,
            pressed: true,
        },
        InputEvent::PointerButton {
            window: id,
            button: PointerButton::Left,
            pressed: false,
        },
        InputEvent::Key {
            keycode: 30,
            pressed: true,
        },
        InputEvent::Key {
            keycode: 30,
            pressed: false,
        },
        InputEvent::Text { text: "B".into() },
    ] {
        session.send_input(event).unwrap();
    }
    wait_for("the click", || saw("button 272 pressed"));
    let motion = saw("motion").unwrap();
    let mut parts = motion.split(' ').skip(1).map(|v| v.parse::<f32>().unwrap());
    let (x, y) = (parts.next().unwrap(), parts.next().unwrap());
    println!("pointer at ({x}, {y}) in a {width}x{height} window");
    // KWin's geometry is the window's frame, which a decoration may widen.
    assert!(((x - width * 0.25).abs()) <= 8.0, "x {x}");
    assert!(((y - height * 0.5).abs()) <= 8.0, "y {y}");
    wait_for("A", || saw("key 30 pressed"));
    // "B" is Shift (42) then B (48).
    wait_for("B", || saw("key 48 pressed"));
    assert!(saw("key 42 pressed").is_some(), "Shift for a capital B");

    drop(session);
    drop(client);
    runtime.shutdown_timeout(Duration::from_secs(1));
    drop(child);
    let _ = std::fs::remove_dir_all(host_dir);
    let _ = std::fs::remove_dir_all(client_dir);
}
