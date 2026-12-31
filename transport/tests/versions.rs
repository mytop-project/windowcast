//! Protocol negotiation (mytop-project/tracker#1035): a session runs at the
//! highest version both peers speak, so an older peer inside the range keeps
//! working, and a peer outside it is told which side to update.

use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use windowcast_identity::{Identity, TrustStore};
use windowcast_protocol::{
    ConnectMode, ControlMessage, ProtocolError, SignalMessage, MIN_PROTOCOL_VERSION,
    PROTOCOL_VERSION,
};
use windowcast_transport::signaling::{read_message, write_message};
use windowcast_transport::{
    accept, connect, connect_at, retry_version, ClientCredential, HostCredential, Session,
    TransportError,
};

const TEST_TIMEOUT: Duration = Duration::from_secs(40);

fn hello(version: u16, peer: [u8; 32]) -> SignalMessage {
    SignalMessage::Hello {
        version,
        peer_id: peer,
        nonce: [7; 32],
        mode: ConnectMode::Resume,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_client_connects_and_gets_no_message_it_cannot_read() {
    let host_identity = Identity::generate();
    let client_identity = Identity::generate();
    let host_trust = TrustStore::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let host = async {
        let (stream, _) = listener.accept().await.unwrap();
        accept(
            stream,
            Session::new().await.unwrap(),
            &host_identity,
            HostCredential {
                pin: Some("482913"),
                trusted: &host_trust,
                accounts: None,
            },
        )
        .await
    };
    let client = async {
        let stream = TcpStream::connect(address).await.unwrap();
        connect_at(
            stream,
            Session::new().await.unwrap(),
            &client_identity,
            ClientCredential::Pin("482913"),
            MIN_PROTOCOL_VERSION,
        )
        .await
    };
    let (host, client) = tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(host, client) })
        .await
        .expect("signaling exchange hung");
    let (host, client) = (host.expect("host side"), client.expect("client side"));
    assert_eq!(host.session.protocol_version(), MIN_PROTOCOL_VERSION);
    assert_eq!(client.session.protocol_version(), MIN_PROTOCOL_VERSION);

    // Rumble is protocol 18: the host leaves it out for a 17 client, which
    // receives the next message instead.
    host.session
        .send_control(&ControlMessage::GamepadRumble {
            pad: 0,
            strong: 100,
            weak: 100,
            duration_ms: 50,
        })
        .await
        .unwrap();
    host.session
        .send_control(&ControlMessage::Pong)
        .await
        .unwrap();
    let first = tokio::time::timeout(TEST_TIMEOUT, client.session.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, ControlMessage::Pong);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_newest_client_and_host_run_at_the_newest_version() {
    let host_identity = Identity::generate();
    let client_identity = Identity::generate();
    let host_trust = TrustStore::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let host = async {
        let (stream, _) = listener.accept().await.unwrap();
        accept(
            stream,
            Session::new().await.unwrap(),
            &host_identity,
            HostCredential {
                pin: Some("482913"),
                trusted: &host_trust,
                accounts: None,
            },
        )
        .await
    };
    let client = async {
        let stream = TcpStream::connect(address).await.unwrap();
        connect(
            stream,
            Session::new().await.unwrap(),
            &client_identity,
            ClientCredential::Pin("482913"),
        )
        .await
    };
    let (host, client) = tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(host, client) })
        .await
        .expect("signaling exchange hung");
    assert_eq!(host.unwrap().session.protocol_version(), PROTOCOL_VERSION);
    assert_eq!(client.unwrap().session.protocol_version(), PROTOCOL_VERSION);
}

/// A host of 0.40 speaks 17 only: it answers an 18 offer with its own
/// version and a zeroed identity, and closes. The client is told to dial
/// again at 17.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_single_version_host_asks_for_a_retry_at_its_version() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let old_host = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        match read_message(&mut stream).await.unwrap() {
            SignalMessage::Hello { version, .. } => assert_eq!(version, PROTOCOL_VERSION),
            other => panic!("expected a Hello, got {other:?}"),
        }
        write_message(&mut stream, &hello(MIN_PROTOCOL_VERSION, [0; 32]))
            .await
            .unwrap();
    };
    let identity = Identity::generate();
    let trusted = TrustStore::default();
    let client = async {
        let stream = TcpStream::connect(address).await.unwrap();
        connect(
            stream,
            Session::new().await.unwrap(),
            &identity,
            ClientCredential::Pinned(&trusted),
        )
        .await
    };
    let (_, client) = tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(old_host, client) })
        .await
        .unwrap();
    let error = client.err().expect("refused");
    assert_eq!(
        retry_version(&error, PROTOCOL_VERSION),
        Some(MIN_PROTOCOL_VERSION)
    );
    // At 17 the same answer is final.
    assert_eq!(retry_version(&error, MIN_PROTOCOL_VERSION), None);
}

/// A host whose minimum is above this build's newest refuses, and the client
/// is told to update itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_too_new_for_this_build_says_to_update_this_device() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let new_host = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = read_message(&mut stream).await.unwrap();
        write_message(&mut stream, &hello(PROTOCOL_VERSION + 5, [0; 32]))
            .await
            .unwrap();
    };
    let identity = Identity::generate();
    let trusted = TrustStore::default();
    let client = async {
        let stream = TcpStream::connect(address).await.unwrap();
        connect(
            stream,
            Session::new().await.unwrap(),
            &identity,
            ClientCredential::Pinned(&trusted),
        )
        .await
    };
    let (_, client) = tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(new_host, client) })
        .await
        .unwrap();
    let error = client.err().expect("refused");
    assert!(matches!(
        error,
        TransportError::Protocol(ProtocolError::VersionMismatch { found, expected })
            if found == PROTOCOL_VERSION + 5 && expected == PROTOCOL_VERSION
    ));
    assert_eq!(retry_version(&error, PROTOCOL_VERSION), None);
    if let TransportError::Protocol(inner) = &error {
        assert!(inner
            .to_string()
            .contains("Update Windowcast on this device"));
    }
}

/// A client older than the host's minimum is refused, and learns the host's
/// newest version without the host's identity.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_older_than_the_minimum_is_refused_without_the_hosts_identity() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let identity = Identity::generate();
    let trusted = TrustStore::default();
    let host = async {
        let (stream, _) = listener.accept().await.unwrap();
        accept(
            stream,
            Session::new().await.unwrap(),
            &identity,
            HostCredential {
                pin: None,
                trusted: &trusted,
                accounts: None,
            },
        )
        .await
    };
    let old_client = async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        write_message(&mut stream, &hello(MIN_PROTOCOL_VERSION - 1, [3; 32]))
            .await
            .unwrap();
        read_message(&mut stream).await
    };
    let (host, reply) =
        tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(host, old_client) })
            .await
            .unwrap();
    assert!(matches!(
        host,
        Err(TransportError::Protocol(ProtocolError::VersionMismatch { found, .. }))
            if found == MIN_PROTOCOL_VERSION - 1
    ));
    match reply.unwrap() {
        SignalMessage::Hello {
            version, peer_id, ..
        } => {
            assert_eq!(version, PROTOCOL_VERSION);
            assert_eq!(peer_id, [0; 32]);
        }
        other => panic!("expected the host's version, got {other:?}"),
    }
}

/// A client newer than this host is met at the host's newest version.
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_client_is_met_at_the_hosts_newest_version() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let identity = Identity::generate();
    let trusted = TrustStore::default();
    let host = async {
        let (stream, _) = listener.accept().await.unwrap();
        accept(
            stream,
            Session::new().await.unwrap(),
            &identity,
            HostCredential {
                pin: Some("482913"),
                trusted: &trusted,
                accounts: None,
            },
        )
        .await
    };
    let new_client = async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let mut h = hello(PROTOCOL_VERSION + 3, [3; 32]);
        if let SignalMessage::Hello { mode, .. } = &mut h {
            *mode = ConnectMode::Pair;
        }
        write_message(&mut stream, &h).await.unwrap();
        let reply = read_message(&mut stream).await;
        drop(stream);
        reply
    };
    let (_, reply) = tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(host, new_client) })
        .await
        .unwrap();
    match reply.unwrap() {
        SignalMessage::Hello {
            version, peer_id, ..
        } => {
            assert_eq!(version, PROTOCOL_VERSION);
            assert_ne!(peer_id, [0; 32]);
        }
        other => panic!("expected the host's Hello, got {other:?}"),
    }
}
