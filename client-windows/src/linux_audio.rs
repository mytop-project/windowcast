//! The Linux stream window's sound: the host's Opus packets decoded
//! ([`windowcast_client::playback`]) and piped to `pacat`, which plays them
//! on the user's PulseAudio or PipeWire-Pulse server (the default sink,
//! where a VM's sound device is). Started only for a window that asked for
//! sound (`Shared::play_audio`), and `pacat` itself only when the first
//! packet arrives: a host that grants no sound never opens an audio stream
//! here. A failure ends the sound, never the picture.

use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windowcast_client::{playback, ClientSession};
use windowcast_protocol::WindowId;

use crate::Shared;

/// A running `pacat` and its input. Dropping it ends the player.
struct Pacat {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl Pacat {
    fn start() -> Result<Self, String> {
        let mut child = Command::new("pacat")
            .args([
                "--playback",
                "--raw",
                "--rate=48000",
                "--channels=2",
                "--format=s16le",
                "--latency-msec=100",
                "--client-name=windowcast",
                "--stream-name=window",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot play sound (pacat): {e}"))?;
        let stdin = child.stdin.take();
        Ok(Pacat { child, stdin })
    }
}

impl Write for Pacat {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.stdin
            .as_mut()
            .ok_or_else(|| std::io::Error::other("pacat has ended"))?
            .write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.stdin.as_mut().map_or(Ok(()), Write::flush)
    }
}

impl Drop for Pacat {
    fn drop(&mut self) {
        // Closing its input ends it once played; a stuck one is killed.
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Plays `window`'s sound on a thread of its own until it ends or `stop`.
pub fn play(
    session: Arc<ClientSession>,
    window: WindowId,
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
) {
    std::thread::spawn(move || {
        let result = playback::play(
            &session,
            window,
            &stop,
            &shared.muted,
            Pacat::start,
            |packets| {
                let mut stats = shared.stats.lock().expect("stats");
                stats.audio = true;
                stats.audio_packets = packets;
            },
        );
        if let Err(e) = result {
            shared.stats.lock().expect("stats").audio_error = Some(e);
        }
    });
}

/// Whether this window was asked to play sound.
pub fn wanted(shared: &Shared) -> bool {
    shared.play_audio.load(Ordering::SeqCst)
}
