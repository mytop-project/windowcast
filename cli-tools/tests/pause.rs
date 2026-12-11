//! Pausing a host (`serve_until`): the session running ends, no new one
//! starts, and sharing again on a new listener lets the client back in.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windowcast_cli_tools::testpattern::TestPatternSource;
use windowcast_client::{Client, Event};
use windowcast_host::{HostConfig, HostControl};
use windowcast_identity::{Identity, TrustStore};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("windowcast-pause-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn share(
    runtime: &tokio::runtime::Runtime,
    control: &Arc<HostControl>,
    address: &str,
) -> tokio::sync::watch::Sender<bool> {
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind(address))
        .unwrap();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    runtime.spawn(windowcast_host::serve_until(
        listener,
        Arc::clone(control),
        Arc::new(TestPatternSource),
        stopped,
    ));
    stop
}

#[test]
fn pausing_ends_sessions_and_sharing_again_lets_clients_back() {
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
    // A port of its own, to share on again after the pause.
    let address = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .to_string();
    let control = HostControl::open(&HostConfig {
        listen: address.clone(),
        pairing: false,
        data_dir: host_dir,
    })
    .unwrap();
    let client = Client::new(&client_dir).unwrap();

    let stop = share(&runtime, &control, &address);
    let session = client.connect(&address, None).unwrap();
    stop.send(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(Instant::now() < deadline, "the session outlived the pause");
        if matches!(
            session.next_event(Duration::from_millis(200)),
            Some(Event::Closed)
        ) {
            break;
        }
    }
    assert!(
        client.connect(&address, None).is_err(),
        "a paused host took a new session"
    );

    let _stop = share(&runtime, &control, &address);
    client
        .connect(&address, None)
        .expect("sharing again lets the client back in");
}
