//! windowcast's macOS host agent: the macOS end of the windowcast library.
//! `windowcast-host` does the serving (pairing, sessions, streams, the
//! per-peer grants); this crate supplies the desktop's windows from
//! ScreenCaptureKit, captures one window at a time with it (and its
//! application's sound), and hands the pictures to host-core's software
//! H.264 path. Nothing is captured until the person at the Mac has given
//! this program the Screen Recording permission.
//!
//! `listing` and `pcm` are plain logic, built and tested on every system;
//! the rest needs macOS 13 or later.

pub mod listing;
pub mod pcm;

#[cfg(target_os = "macos")]
pub mod audio;
#[cfg(target_os = "macos")]
pub mod capture;
#[cfg(target_os = "macos")]
pub mod sck;
#[cfg(target_os = "macos")]
mod source;

#[cfg(target_os = "macos")]
pub use source::{MacSource, Options};
