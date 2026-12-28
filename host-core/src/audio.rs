//! Window audio on the host: what an agent captures (48 kHz stereo 16-bit
//! PCM) cut into 20 ms Opus packets for the window's audio track.

/// Samples a second, per channel.
pub const RATE: u32 = 48_000;
/// Channels, interleaved.
pub const CHANNELS: usize = 2;

/// An agent's capture of one window's sound.
pub trait AudioSource: Send {
    /// Whether the source is still bound to the admitted capture generation.
    /// Rechecked after a potentially blocking read and before each packet.
    fn is_current(&self) -> bool {
        true
    }

    /// Waits up to about 100 ms for more sound: interleaved stereo 16-bit
    /// samples at 48 kHz, possibly none (the window is quiet). `None` ends
    /// the audio (the window went away).
    fn next_samples(&mut self) -> Option<Vec<i16>>;
}

/// Revalidate consent and source generation on both sides of the blocking capture.
pub(crate) fn next_admitted_packets(
    source: &mut dyn AudioSource,
    encoder: &mut OpusPackets,
    admitted: impl Fn() -> bool,
) -> Result<Option<Vec<Vec<u8>>>, String> {
    if !admitted() || !source.is_current() {
        return Ok(None);
    }
    let Some(samples) = source.next_samples() else {
        return Ok(None);
    };
    if !admitted() || !source.is_current() {
        return Ok(None);
    }
    encoder.push(&samples).map(Some)
}

/// Where a client's microphone plays on the host: a virtual microphone
/// that the host's applications record from.
pub trait MicrophoneSink: Send {
    /// Plays interleaved stereo 16-bit samples at 48 kHz.
    fn play(&mut self, samples: &[i16]);
}

/// PCM in, Opus packets out (20 ms each unless asked otherwise).
pub struct OpusPackets {
    encoder: opus::Encoder,
    pending: Vec<i16>,
    out: Vec<u8>,
    /// Samples (all channels) in one packet.
    packet_samples: usize,
}

impl OpusPackets {
    pub fn new() -> Result<Self, String> {
        Self::with_duration(20)
    }

    /// Packets of `milliseconds` (2.5, 5, 10, 20, 40 or 60 ms are Opus's
    /// sizes; GameStream clients ask for 5 or 10).
    pub fn with_duration(milliseconds: u32) -> Result<Self, String> {
        let mut encoder =
            opus::Encoder::new(RATE, opus::Channels::Stereo, opus::Application::LowDelay)
                .map_err(|e| e.to_string())?;
        encoder
            .set_bitrate(opus::Bitrate::Bits(128_000))
            .map_err(|e| e.to_string())?;
        Ok(OpusPackets {
            encoder,
            pending: Vec::new(),
            out: vec![0; 4000],
            packet_samples: (RATE / 1000 * milliseconds) as usize * CHANNELS,
        })
    }

    /// Every packet the same size from here on (no variable bitrate).
    pub fn constant_rate(&mut self) -> Result<(), String> {
        self.encoder.set_vbr(false).map_err(|e| e.to_string())
    }

    /// Adds samples and returns every whole packet they complete.
    pub fn push(&mut self, samples: &[i16]) -> Result<Vec<Vec<u8>>, String> {
        self.pending.extend_from_slice(samples);
        let mut packets = Vec::new();
        while self.pending.len() >= self.packet_samples {
            let length = self
                .encoder
                .encode(&self.pending[..self.packet_samples], &mut self.out)
                .map_err(|e| e.to_string())?;
            packets.push(self.out[..length].to_vec());
            self.pending.drain(..self.packet_samples);
        }
        Ok(packets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_completed_after_revocation_never_produces_an_opus_packet() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Capture<'a> {
            revoked: &'a AtomicBool,
            revoke_in_read: bool,
            reads: usize,
        }
        impl AudioSource for Capture<'_> {
            fn next_samples(&mut self) -> Option<Vec<i16>> {
                self.reads += 1;
                if self.revoke_in_read {
                    self.revoked.store(true, Ordering::Release);
                }
                Some(vec![1000; 960 * 2])
            }
        }
        let revoked = AtomicBool::new(false);
        let admitted = || !revoked.load(Ordering::Acquire);
        let mut capture = Capture {
            revoked: &revoked,
            revoke_in_read: false,
            reads: 0,
        };
        let mut encoder = OpusPackets::new().unwrap();
        assert_eq!(
            next_admitted_packets(&mut capture, &mut encoder, admitted)
                .unwrap()
                .unwrap()
                .len(),
            1
        );
        capture.revoke_in_read = true;
        assert!(next_admitted_packets(&mut capture, &mut encoder, admitted)
            .unwrap()
            .is_none());
        assert_eq!(capture.reads, 2);
        assert!(next_admitted_packets(&mut capture, &mut encoder, admitted)
            .unwrap()
            .is_none());
        assert_eq!(
            capture.reads, 2,
            "revocation must stop further source reads"
        );
    }

    #[test]
    fn twenty_milliseconds_make_a_packet_that_decodes() {
        let mut packets = OpusPackets::new().unwrap();
        // 30 ms of a 440 Hz tone: one packet, 10 ms left over.
        let samples: Vec<i16> = (0..1440)
            .flat_map(|i| {
                let v =
                    ((i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 8000.0) as i16;
                [v, v]
            })
            .collect();
        let out = packets.push(&samples).unwrap();
        assert_eq!(out.len(), 1);
        let mut decoder = opus::Decoder::new(RATE, opus::Channels::Stereo).unwrap();
        let mut pcm = vec![0i16; 960 * 2];
        assert_eq!(decoder.decode(&out[0], &mut pcm, false).unwrap(), 960);
    }
}
