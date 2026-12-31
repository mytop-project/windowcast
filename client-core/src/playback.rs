//! Plays a window's sound: the Opus packets the host sends, decoded to
//! 48 kHz stereo 16-bit PCM and written to any [`Write`] sink. A stream
//! window gives it the sound device (the Linux window pipes it to the
//! user's PulseAudio/PipeWire server); tests give it a buffer, so what is
//! checked is the PCM that would have reached the speakers.
//!
//! Nothing here asks for sound: the host decides whether a window has any
//! (its consent and window grants), so a host that sends none leaves the
//! sink unopened. [`play`] opens the sink only when the first packet
//! arrives, which is what makes "audio granted" observable.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windowcast_protocol::WindowId;

use crate::{AudioPoll, ClientSession};

/// Samples a second, per channel.
pub const RATE: u32 = 48_000;
/// Interleaved channels.
pub const CHANNELS: usize = 2;
/// The most an Opus packet decodes to: 120 ms.
const MAX_FRAMES: usize = 5760;
/// What one lost packet leaves to conceal: 20 ms.
const LOST_FRAMES: usize = 960;

/// Decodes packets and writes their PCM, in order.
pub struct Playback<W: Write> {
    decoder: opus::Decoder,
    sink: W,
    pcm: Vec<i16>,
    packets: u64,
}

impl<W: Write> Playback<W> {
    pub fn new(sink: W) -> Result<Self, String> {
        Ok(Playback {
            decoder: opus::Decoder::new(RATE, opus::Channels::Stereo)
                .map_err(|e| format!("opus: {e}"))?,
            sink,
            pcm: vec![0; MAX_FRAMES * CHANNELS],
            packets: 0,
        })
    }

    /// Decodes one packet and writes it; silence of the same length when
    /// `muted`. After a loss (`after_loss`) Opus first conceals the missing
    /// frame. Returns the frames written.
    pub fn push(&mut self, data: &[u8], after_loss: bool, muted: bool) -> Result<usize, String> {
        let mut written = 0;
        if after_loss {
            // One 20 ms frame: the output's length sets how much Opus conceals.
            if let Ok(frames) =
                self.decoder
                    .decode(&[], &mut self.pcm[..LOST_FRAMES * CHANNELS], false)
            {
                written += self.write(frames, muted)?;
            }
        }
        let frames = self
            .decoder
            .decode(data, &mut self.pcm, false)
            .map_err(|e| format!("opus decode: {e}"))?;
        written += self.write(frames, muted)?;
        self.packets += 1;
        Ok(written)
    }

    fn write(&mut self, frames: usize, muted: bool) -> Result<usize, String> {
        let samples = &mut self.pcm[..frames * CHANNELS];
        if muted {
            samples.fill(0);
        }
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        self.sink
            .write_all(&bytes)
            .map_err(|e| format!("sound output: {e}"))?;
        Ok(frames)
    }

    /// Packets played so far.
    pub fn packets(&self) -> u64 {
        self.packets
    }

    pub fn into_sink(self) -> W {
        self.sink
    }
}

/// Plays `window`'s sound until it ends, `stop` is set or the sink fails.
/// `open` makes the sink on the first packet only; `played` is told the
/// running packet count after each one. Returns the packets played.
pub fn play<W: Write>(
    session: &ClientSession,
    window: WindowId,
    stop: &AtomicBool,
    muted: &AtomicBool,
    open: impl FnOnce() -> Result<W, String>,
    mut played: impl FnMut(u64),
) -> Result<u64, String> {
    let mut open = Some(open);
    let mut playback: Option<Playback<W>> = None;
    while !stop.load(Ordering::SeqCst) {
        match session.next_audio(window, Duration::from_millis(20)) {
            AudioPoll::Packet(packet) => {
                if playback.is_none() {
                    let open = open.take().expect("opened once");
                    playback = Some(Playback::new(open()?)?);
                }
                let playing = playback.as_mut().expect("opened above");
                playing.push(
                    &packet.data,
                    packet.after_loss,
                    muted.load(Ordering::SeqCst),
                )?;
                played(playing.packets());
            }
            AudioPoll::Timeout => {}
            AudioPoll::Ended => break,
        }
    }
    Ok(playback.map_or(0, |p| p.packets()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize, phase: &mut f32) -> Vec<i16> {
        (0..frames)
            .flat_map(|_| {
                let s = (*phase * std::f32::consts::TAU).sin() * 8000.0;
                *phase = (*phase + 440.0 / RATE as f32).fract();
                [s as i16, s as i16]
            })
            .collect()
    }

    fn encode(packets: usize) -> Vec<Vec<u8>> {
        let mut encoder =
            opus::Encoder::new(RATE, opus::Channels::Stereo, opus::Application::Audio).unwrap();
        let mut phase = 0.0;
        (0..packets)
            .map(|_| encoder.encode_vec(&tone(960, &mut phase), 4000).unwrap())
            .collect()
    }

    fn peak(pcm: &[u8]) -> i32 {
        pcm.as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b).unsigned_abs() as i32)
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn packets_become_the_pcm_they_carried() {
        let mut playback = Playback::new(Vec::new()).unwrap();
        for packet in encode(10) {
            assert_eq!(playback.push(&packet, false, false).unwrap(), 960);
        }
        assert_eq!(playback.packets(), 10);
        let pcm = playback.into_sink();
        assert_eq!(pcm.len(), 10 * 960 * CHANNELS * 2);
        // The second half is clear of the codec's start-up.
        assert!(peak(&pcm[pcm.len() / 2..]) > 6000);
    }

    #[test]
    fn a_muted_window_plays_silence_of_the_same_length() {
        let mut playback = Playback::new(Vec::new()).unwrap();
        for packet in encode(4) {
            playback.push(&packet, false, true).unwrap();
        }
        let pcm = playback.into_sink();
        assert_eq!(pcm.len(), 4 * 960 * CHANNELS * 2);
        assert_eq!(peak(&pcm), 0);
    }

    #[test]
    fn a_loss_is_concealed_not_skipped() {
        let packets = encode(3);
        let mut playback = Playback::new(Vec::new()).unwrap();
        playback.push(&packets[0], false, false).unwrap();
        let frames = playback.push(&packets[2], true, false).unwrap();
        assert_eq!(frames, 1920);
    }

    #[test]
    fn a_sink_that_fails_ends_the_sound_with_a_reason() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("gone"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut playback = Playback::new(Broken).unwrap();
        let error = playback
            .push(&encode(1)[0], false, false)
            .expect_err("a broken sink");
        assert!(error.contains("gone"));
    }
}
