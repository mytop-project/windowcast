//! windowcast's Linux/Wayland host agent: the Linux end of the windowcast
//! library. `windowcast-host` does the serving (pairing, sessions,
//! streams); this crate supplies the compositor's windows
//! (ext-foreign-toplevel-list), captures one with ext-image-copy-capture
//! (or, for the desktop backend, its output with the window cut out),
//! encodes it with OpenH264, and delivers input through a virtual pointer
//! and keyboard, and the client's gamepads as uinput pads. Window positions and focus come from sway's IPC, so input
//! and the desktop backend need sway; listing and capture work on any
//! compositor with the ext protocols (wlroots 0.19 and later, sway 1.11 and
//! later).

pub mod audio;
pub mod capture;
pub mod clipboard;
pub mod control;
pub mod display;
pub mod encode;
pub mod gamepad;
mod geometry;
pub mod input;
mod kde;
pub mod microphone;
pub mod private;
mod seat;
mod source;
pub mod sway;
pub mod toplevels;

pub use kde::KdeSource;
pub use seat::SeatSource;
pub use source::{GrantedWindowSource, LinuxSource, Options};
