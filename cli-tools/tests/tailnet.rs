//! A session over a tailnet: the way a desktop is reached over Tailscale.
//! Tailscale gives each device a 100.64.0.0/10 address on a WireGuard
//! interface with an MTU of 1280, and the client connects to that address
//! directly, with no discovery and no STUN. This builds the same shape
//! with network namespaces: the host and the client joined by a link with
//! 100.x addresses, MTU 1280 and a WAN-like delay, and the host given a
//! LAN address as well that the client cannot reach (as a desktop at home
//! has), so ICE has to find the tailnet pair among the host's candidates.
//! The client connects to the host's tailnet address and port 47100, as
//! `windowcast-app --connect 100.x.y.z:47100` does, and the test pattern
//! must arrive and decode.
//!
//! Needs root (namespaces, links; netem for the delay where loaded) and runs only with
//! WINDOWCAST_TEST_TAILNET set, as CI runs it.
#![cfg(target_os = "linux")]

use std::os::fd::AsRawFd;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windowcast_cli_tools::testpattern::{TestPatternSource, HEIGHT, WIDTH, WINDOW};
use windowcast_cli_tools::H264Check;
use windowcast_client::{Client, Event, FramePoll};
use windowcast_host::HostConfig;
use windowcast_identity::{Identity, TrustStore};
use windowcast_protocol::VideoCodec;

const HOST_NS: &str = "wc-tn-h";
const CLIENT_NS: &str = "wc-tn-c";
/// The far side of the host's LAN link, where the client is not.
const LAN_NS: &str = "wc-tn-lan";
const HOST_TAILNET: &str = "100.101.102.1";
const CLIENT_TAILNET: &str = "100.101.102.2";
/// The host's own LAN, which the client is not on.
const HOST_LAN: &str = "192.168.77.10";
const WAIT: Duration = Duration::from_secs(20);

fn sh(line: &str) {
    let status = Command::new("sh").arg("-c").arg(line).status().expect("sh");
    assert!(status.success(), "failed: {line}");
}

fn remove_networks() {
    for ns in [HOST_NS, CLIENT_NS, LAN_NS] {
        let _ = Command::new("ip").args(["netns", "del", ns]).status();
    }
}

fn build_networks() {
    remove_networks();
    for ns in [HOST_NS, CLIENT_NS, LAN_NS] {
        sh(&format!("ip netns add {ns} && ip -n {ns} link set lo up"));
    }
    // The tailnet link, with WireGuard's MTU.
    sh(&format!(
        "ip link add tn-h netns {HOST_NS} type veth peer name tn-c netns {CLIENT_NS} && \
         ip -n {HOST_NS} addr add {HOST_TAILNET}/24 dev tn-h && \
         ip -n {CLIENT_NS} addr add {CLIENT_TAILNET}/24 dev tn-c && \
         ip -n {HOST_NS} link set tn-h mtu 1280 up && \
         ip -n {CLIENT_NS} link set tn-c mtu 1280 up"
    ));
    // 20 ms each way, where netem is loaded (CI loads it); without it the
    // link is still the tailnet's shape, only faster.
    let delayed = [(HOST_NS, "tn-h"), (CLIENT_NS, "tn-c")]
        .iter()
        .all(|(ns, dev)| {
            Command::new("ip")
                .args([
                    "netns", "exec", ns, "tc", "qdisc", "add", "dev", dev, "root", "netem",
                    "delay", "20ms",
                ])
                .status()
                .is_ok_and(|s| s.success())
        });
    if !delayed {
        println!("netem is not available: the tailnet link runs without its delay");
    }
    // The host's LAN: a link to a network the client has no route to.
    sh(&format!(
        "ip link add lan0 netns {HOST_NS} type veth peer name lan1 netns {LAN_NS} && \
         ip -n {HOST_NS} addr add {HOST_LAN}/24 dev lan0 && \
         ip -n {HOST_NS} link set lan0 up && ip -n {LAN_NS} link set lan1 up"
    ));
}

/// Moves the calling thread into a namespace; threads it starts follow.
fn enter(ns: &str) {
    let file = std::fs::File::open(format!("/var/run/netns/{ns}")).unwrap();
    // SAFETY: setns on a namespace file descriptor this thread owns.
    let done = unsafe { libc::setns(file.as_raw_fd(), libc::CLONE_NEWNET) };
    assert_eq!(done, 0, "setns {ns}");
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("windowcast-tailnet-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_client_streams_from_its_host_over_a_tailnet_address() {
    if std::env::var_os("WINDOWCAST_TEST_TAILNET").is_none() {
        println!("skipped: builds network namespaces (root); set WINDOWCAST_TEST_TAILNET to run");
        return;
    }
    build_networks();

    // Paired earlier: each trusts the other.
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

    // The host, listening on every interface at its default port, as the
    // reference app's host does.
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    {
        let host_dir = host_dir.clone();
        std::thread::spawn(move || {
            enter(HOST_NS);
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async move {
                let listen = windowcast_host::DEFAULT_LISTEN.to_string();
                let listener = tokio::net::TcpListener::bind(&listen).await.unwrap();
                ready_tx.send(()).unwrap();
                windowcast_host::serve(
                    listener,
                    HostConfig {
                        listen,
                        pairing: false,
                        data_dir: host_dir,
                    },
                    Arc::new(TestPatternSource),
                )
                .await
                .unwrap();
            });
        });
    }
    ready_rx
        .recv_timeout(WAIT)
        .expect("the host never listened");

    let result = std::thread::spawn(move || {
        enter(CLIENT_NS);
        let client = Client::new(&client_dir).unwrap();
        let started = Instant::now();
        let session = client
            .connect(&format!("{HOST_TAILNET}:47100"), None)
            .map_err(|e| format!("connect over the tailnet: {e}"))?;
        let took = started.elapsed();
        session.request_windows().unwrap();
        match session.next_event(WAIT) {
            Some(Event::Windows { windows }) => assert_eq!(windows[0].id, WINDOW),
            other => return Err(format!("expected the window list, got {other:?}")),
        }
        session.start_window(WINDOW, &[VideoCodec::H264]).unwrap();
        // The stream's frames are there once the host says it started.
        match session.next_event(WAIT) {
            Some(Event::StreamStarted { codec, .. }) => assert_eq!(codec, Some(VideoCodec::H264)),
            other => return Err(format!("expected the stream to start, got {other:?}")),
        }
        let mut check = H264Check::new().unwrap();
        let first = Instant::now();
        for n in 0..60 {
            match session.next_frame(WINDOW, WAIT) {
                FramePoll::Frame(frame) => check
                    .decode(&frame.data)
                    .map_err(|e| format!("frame {n} did not decode: {e}"))?,
                FramePoll::Timeout => return Err(format!("frame {n} did not arrive")),
                FramePoll::Ended => return Err(format!("the stream ended at frame {n}")),
            }
        }
        let streamed = first.elapsed();
        drop(session);
        let _ = std::fs::remove_dir_all(&client_dir);
        Ok((took, streamed, check.pictures, check.dimensions))
    })
    .join()
    .unwrap();
    remove_networks();
    let _ = std::fs::remove_dir_all(host_dir);

    let (took, streamed, pictures, dimensions) = result.unwrap();
    println!(
        "connected over the tailnet in {:.2} s; {pictures} pictures decoded in {:.1} s",
        took.as_secs_f32(),
        streamed.as_secs_f32()
    );
    assert!(pictures >= 59, "decoded only {pictures} pictures");
    assert_eq!(dimensions, Some((WIDTH, HEIGHT)));
}
