//! Direct media over an owned, connected UDP socket. The caller establishes
//! the Noise session and negotiates stream IDs over authenticated control.

use std::collections::{hash_map::Entry, HashMap};
use std::io;
use std::net::UdpSocket;
use std::time::{Duration, Instant};

use crate::parity::FRAGMENT_SIZE;
use crate::{fragment, Frame, ReassembleError, Reassembler, SealError, Session, MAX_DATAGRAM};

pub const MAX_MEDIA_FRAME: usize = 1024 * 1024;
pub const MAX_MEDIA_STREAMS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("UDP media: {0}")]
    Io(#[from] io::Error),
    #[error("UDP media requires unique stream IDs, at most {MAX_MEDIA_STREAMS} per direction")]
    Streams,
    #[error("media stream {0} was not negotiated")]
    Stream(u16),
    #[error("frame has {0} bytes, exceeding {MAX_MEDIA_FRAME}")]
    TooLarge(usize),
    #[error("sealing media: {0}")]
    Seal(#[from] SealError),
    #[error("reassembling media: {0}")]
    Reassembly(#[from] ReassembleError),
    #[error("media deadline elapsed")]
    Timeout,
}

/// A bounded synchronous media pipe for one verified peer. The caller owns
/// authorization and chooses the connected address, streams, and pacing.
pub struct UdpMedia {
    socket: UdpSocket,
    session: Session,
    receive_streams: Vec<u16>,
    send_frames: HashMap<u16, u32>,
    reassembler: Reassembler,
    started_at: Instant,
    last_packet: Option<Instant>,
    packet_interval: Duration,
}

impl UdpMedia {
    pub fn attach(
        socket: UdpSocket,
        session: Session,
        send_streams: &[u16],
        receive_streams: &[u16],
        packet_interval: Duration,
    ) -> Result<Self, MediaError> {
        socket.peer_addr()?;
        if send_streams.len() > MAX_MEDIA_STREAMS || receive_streams.len() > MAX_MEDIA_STREAMS {
            return Err(MediaError::Streams);
        }
        let mut send_frames = HashMap::new();
        for &stream in send_streams {
            let Entry::Vacant(entry) = send_frames.entry(stream) else {
                return Err(MediaError::Streams);
            };
            entry.insert(0);
        }
        for (index, stream) in receive_streams.iter().enumerate() {
            if receive_streams[..index].contains(stream) {
                return Err(MediaError::Streams);
            }
        }
        socket.set_nonblocking(false)?;
        Ok(Self {
            socket,
            session,
            receive_streams: receive_streams.to_vec(),
            send_frames,
            reassembler: Reassembler::new(),
            started_at: Instant::now(),
            last_packet: None,
            packet_interval,
        })
    }

    /// A partial timeout abandons this frame. The next send uses a new
    /// frame number and cannot mix with the fragments already sent.
    pub fn send_frame(
        &mut self,
        stream: u16,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<(), MediaError> {
        if bytes.len() > MAX_MEDIA_FRAME {
            return Err(MediaError::TooLarge(bytes.len()));
        }
        let deadline = deadline_after(timeout)?;
        let frame = self
            .send_frames
            .get_mut(&stream)
            .ok_or(MediaError::Stream(stream))?;
        let number = *frame;
        *frame = frame.wrapping_add(1);
        let sent_us = self.started_at.elapsed().as_micros() as u32;
        let fragments = fragment(stream, number, sent_us, bytes)
            .map_err(|_| MediaError::TooLarge(bytes.len()))?;
        for (header, payload) in fragments {
            if let Some(last_packet) = self.last_packet {
                let delay = self.packet_interval.saturating_sub(last_packet.elapsed());
                if delay >= remaining(deadline)? {
                    return Err(MediaError::Timeout);
                }
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
            let bytes = self.session.sealer.seal(header, payload)?;
            loop {
                self.socket.set_write_timeout(Some(remaining(deadline)?))?;
                match self.socket.send(&bytes) {
                    Ok(sent) if sent == bytes.len() => break,
                    Ok(_) => return Err(io::Error::from(io::ErrorKind::WriteZero).into()),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if timed_out(&error) => return Err(MediaError::Timeout),
                    Err(error) => return Err(error.into()),
                }
            }
            self.last_packet = Some(Instant::now());
        }
        Ok(())
    }

    /// Polls until one authenticated frame completes or the deadline elapses.
    /// Only negotiated streams can fill the reassembler.
    pub fn receive_frame(&mut self, timeout: Duration) -> Result<Option<Frame>, MediaError> {
        let deadline = deadline_after(timeout)?;
        let mut datagram = [0; MAX_DATAGRAM + 1];
        loop {
            let Ok(left) = remaining(deadline) else {
                return Ok(None);
            };
            self.socket.set_read_timeout(Some(left))?;
            let count = match self.socket.recv(&mut datagram) {
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if timed_out(&error) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            if count > MAX_DATAGRAM {
                continue;
            }
            let Ok((header, bytes)) = self.session.opener.open(&datagram[..count]) else {
                continue;
            };
            if !self.receive_streams.contains(&header.stream)
                || usize::from(header.fragments) > MAX_MEDIA_FRAME.div_ceil(FRAGMENT_SIZE)
            {
                continue;
            }
            if let Some(frame) = self.reassembler.push(&header, &bytes)? {
                return if frame.data.len() <= MAX_MEDIA_FRAME {
                    Ok(Some(frame))
                } else {
                    Err(MediaError::TooLarge(frame.data.len()))
                };
            }
        }
    }
}

fn deadline_after(timeout: Duration) -> Result<Instant, MediaError> {
    Instant::now()
        .checked_add(timeout)
        .ok_or(MediaError::Timeout)
}

fn remaining(deadline: Instant) -> Result<Duration, MediaError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(MediaError::Timeout)
    } else {
        Ok(left)
    }
}

fn timed_out(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{accept, Initiator};
    use windowcast_identity::Identity;

    const WAIT: Duration = Duration::from_secs(1);

    #[test]
    fn connected_peers_exchange_fragmented_media_on_negotiated_streams() {
        let a = Identity::generate();
        let b = Identity::generate();
        let (initiator, message) = Initiator::start(&a, &b.peer_id()).unwrap();
        let responder = accept(&b, &message, |peer| *peer == a.peer_id()).unwrap();
        let mut session_a = initiator.finish(&responder.reply).unwrap();
        let session_b = responder.session;

        let socket_a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let socket_b = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket_a.connect(socket_b.local_addr().unwrap()).unwrap();
        socket_b.connect(socket_a.local_addr().unwrap()).unwrap();
        let header = |stream| fragment(stream, 0, 0, b"test").unwrap()[0].0;
        let mut tampered = session_a.sealer.seal(header(10), b"tampered").unwrap();
        *tampered.last_mut().unwrap() ^= 1;
        socket_a.send(&tampered).unwrap();
        let wrong_stream = session_a.sealer.seal(header(30), b"other stream").unwrap();
        socket_a.send(&wrong_stream).unwrap();

        let mut media_a =
            UdpMedia::attach(socket_a, session_a, &[10], &[20], Duration::ZERO).unwrap();
        let mut media_b =
            UdpMedia::attach(socket_b, session_b, &[20], &[10], Duration::ZERO).unwrap();
        assert!(matches!(
            media_a.send_frame(20, b"wrong stream", WAIT),
            Err(MediaError::Stream(20))
        ));
        let video = vec![13; 3 * FRAGMENT_SIZE];
        media_a.send_frame(10, &video, WAIT).unwrap();
        let received = media_b.receive_frame(WAIT).unwrap().unwrap();
        assert_eq!(
            (received.stream, received.frame, received.data),
            (10, 0, video)
        );

        media_b.send_frame(20, b"audio", WAIT).unwrap();
        assert_eq!(media_a.receive_frame(WAIT).unwrap().unwrap().data, b"audio");
        assert_eq!(media_a.receive_frame(Duration::ZERO).unwrap(), None);
    }
}
