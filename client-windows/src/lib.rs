//! windowcast's Windows client end: each streamed window is decoded on the
//! GPU and shown in a native window of its own, with nothing in between.
//!
//! - `decoder`: Media Foundation's decoder for the stream's codec (H.264,
//!   H.265 or AV1), given a Direct3D 11 device so it decodes in hardware
//!   (DXVA) into GPU textures.
//! - `present`: the decoded NV12 texture goes through the GPU's video
//!   processor (colour conversion and scaling) straight into a flip-model
//!   swap chain's back buffer.
//! - `window`: the stream window itself, on a thread of its own: it pulls
//!   frames from `client-core`, decodes and presents them, and turns the
//!   user's pointer and keys into windowcast input when that is switched on.
//! - `audio`: the window's sound, Opus decoded and played through WASAPI
//!   on a thread beside it.
//! - `cursor`: the host's pointer shape, shown as the stream window's own
//!   pointer while input goes to the host.
//! - `gamepad`: up to four XInput pads, sent to the host from the stream
//!   window in front while it sends input.
//!
//! On Linux, `linux` is the same end for a Wayland desktop (mytop-project/tracker#615):
//! a top-level window per stream, OpenH264 decoding into `wl_shm` buffers,
//! pointer and keys to the host. The reference app's client role uses it as
//! it uses the Windows window.

#[cfg(windows)]
mod audio;
#[cfg(windows)]
pub mod cursor;
#[cfg(windows)]
mod decoder;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod gamepad;
#[cfg(windows)]
mod microphone;
#[cfg(windows)]
mod present;
#[cfg(windows)]
mod window;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod linux_audio;
#[cfg(target_os = "linux")]
pub use linux::{open, StreamWindow};

#[cfg(windows)]
pub use microphone::Microphone;
#[cfg(windows)]
pub use window::{open, StreamWindow};

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// What a stream window shows: decoded video in a codec, or the RGBA
/// pictures of a window on RDP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamSource {
    Video(windowcast_protocol::VideoCodec),
    Pictures,
}

/// How a stream window is placed.
#[derive(Debug, Clone, Default)]
pub struct Placement {
    /// Borderless, covering one display.
    pub fullscreen: bool,
    /// The display by Windows' number ([`Display::number`]) for a
    /// fullscreen window, or the one a normal window opens on. `None`, or a
    /// number no display has: the primary display.
    pub display: Option<u32>,
    /// A window placed by its owner (a popup, menu or dialog shown where
    /// it is on the host, against its owner's stream window): the screen
    /// rectangle of its client area (left, top, width, height), borderless.
    pub at: Option<(i32, i32, i32, i32)>,
    /// The stream window it belongs to, which it stays above.
    pub owner: Option<isize>,
}

/// Where a stream window is on screen and how it scales the host's
/// window, so the windows it owns can be placed against it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub hwnd: isize,
    /// Its client area's top-left on screen.
    pub origin: (i32, i32),
    /// Screen pixels per host pixel, across and down.
    pub scale: (f32, f32),
}

/// One display, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Display {
    /// Windows' number for it: 2 is `DISPLAY2`.
    pub number: u32,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
}

/// What a stream window reports, for a control window to show.
#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    /// The decoder in use, e.g. "Microsoft H264 Video Decoder MFT (DXVA)".
    pub decoder: String,
    pub size: Option<(u32, u32)>,
    pub frames_received: u64,
    pub frames_shown: u64,
    pub keyframes: u64,
    pub bytes: u64,
    /// Shown frames per second and megabits per second over the last second.
    pub fps: f64,
    pub mbps: f64,
    /// From a frame's arrival in the client to its present, averaged.
    pub latency_ms: f64,
    /// Decoder errors that made the window ask for a keyframe.
    pub resets: u64,
    /// The window has sound, and its Opus packets played so far.
    pub audio: bool,
    pub audio_packets: u64,
    /// Why its sound stopped, if it did.
    pub audio_error: Option<String>,
    /// Set when the window closed (by the user, the stream ending, or an
    /// error, in `error`).
    pub closed: bool,
    pub error: Option<String>,
}

/// Shared between a stream window and whoever opened it.
#[derive(Default)]
pub struct Shared {
    pub stats: Mutex<StreamStats>,
    /// Pointer and keys go to the host while this is set.
    pub send_input: AtomicBool,
    /// The window's sound is silenced while this is set.
    pub muted: AtomicBool,
    /// The Linux window plays the host's sound only when this is set before
    /// it opens (it is off by default there, as it always was); the Windows
    /// window always plays what the host sends. This asks; the host's own
    /// consent decides whether any sound arrives, which `stats.audio` shows.
    pub play_audio: AtomicBool,
    /// A switch's new carrier to show beside the current one, swapped to
    /// on its first picture (docs/BACKENDS.md, "One window, any carrier").
    pub switch: Mutex<Option<(StreamSource, u32)>>,
    /// A switch that did not happen, by generation.
    pub cancel_switch: Mutex<Option<u32>>,
    /// Where the window is on screen, once it shows a picture.
    pub view: Mutex<Option<View>>,
}

pub type SharedStats = Arc<Shared>;

/// The displays, by Windows' number.
#[cfg(windows)]
pub fn displays() -> Vec<Display> {
    window::displays()
}

#[cfg(not(windows))]
pub fn displays() -> Vec<Display> {
    Vec::new()
}

/// The codecs this PC has a decoder for, most preferred first (H.265,
/// H.264, AV1).
#[cfg(windows)]
pub fn decodable() -> Vec<windowcast_protocol::VideoCodec> {
    decoder::decodable()
}

#[cfg(target_os = "linux")]
pub fn decodable() -> Vec<windowcast_protocol::VideoCodec> {
    linux::decodable()
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn decodable() -> Vec<windowcast_protocol::VideoCodec> {
    Vec::new()
}
