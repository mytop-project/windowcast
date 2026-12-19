//! `Direct`: windowcast's own low-latency datagram transport, built from the
//! public design of Parsec's BUD between our own peers, with windowcast's
//! identity and standard crypto and none of Parsec's keys, servers or accounts
//! (mytop-project/tracker#441, docs/research/parsec.md).
//!
//! The packet layer operates independently of sockets and clocks:
//!
//! - [`header`]: the 24-byte header on every datagram.
//! - [`fragment`]: cutting a frame into datagrams and reassembling it.
//! - [`parity`]: loss recovery without a resend, and the policies that decide
//!   how much of it to send.
//! - [`recovery`]: what happens when parity was not enough: retransmission,
//!   then a refresh request.
//! - [`replay`]: the receiver's replay window.
//! - [`packet`]: encrypting and opening datagrams, with the header as
//!   associated data and the packet number as the nonce.
//! - [`handshake`]: Noise `IK` between two pinned identities, giving a
//!   [`Session`] with a [`Sealer`] and an [`Opener`].
//!
//! The UDP runner carries media over a connected socket after its caller
//! establishes a session. Reliable channels, congestion control, and
//! presentation sit above it. So does rekeying: a
//! [`Sealer`] stops after 2^64 - 1 packets and a new handshake starts a fresh
//! session.

pub mod fragment;
pub mod handshake;
pub mod header;
pub mod packet;
pub mod parity;
pub mod recovery;
pub mod replay;
pub mod udp;

pub use fragment::{
    fragment, fragment_with_parity, FragmentError, Frame, ReassembleError, Reassembler,
};
pub use handshake::{accept, Accepted, HandshakeError, Initiator, Session};
pub use header::{Header, HeaderError, HEADER_LEN, MAX_DATAGRAM, MAX_PAYLOAD, TAG_LEN};
pub use packet::{OpenError, Opener, SealError, Sealer};
pub use parity::{AdaptiveParity, NoParity, ParityPolicy};
pub use recovery::{Feedback, LossDetector, LossMeter, Retransmitter, Timing};
pub use replay::ReplayWindow;
