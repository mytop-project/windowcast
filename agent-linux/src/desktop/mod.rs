//! Whole-monitor capture behind one trait, so the host does not care which
//! compositor route supplied the picture.
//!
//! Two routes exist, as separate backends:
//!
//! * [`ext`]: the compositor's `ext-image-copy-capture` output capture
//!   (sway, wlroots). Needs no portal and no user dialog.
//! * the KDE route: the desktop portal's ScreenCast (v6) plus PipeWire,
//!   which KWin 6.8 offers instead of the ext protocols
//!   (`docs/KWIN-PROBE.md`). Its pure parts are here ([`session`],
//!   [`restore`], [`frame`]); the D-Bus and PipeWire glue is a later step.
//!
//! **Authority.** A backend only captures. Whether a peer may be shown a
//! whole desktop, or drive it, is decided by the host's grants
//! (`windowcast-accounts`, `windowcast-host::input_gate`) *before* a backend
//! is opened. A portal approval (KDE's own dialog) never stands in for those
//! grants, and a granted Windowcast peer still needs the portal's approval to
//! see anything.

use std::fmt;
use std::time::Duration;

pub mod ext;
pub mod frame;
pub mod restore;
pub mod session;

pub use frame::{Frame, PixelFormat};

/// One monitor a backend can capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    /// What [`DesktopBackend::open`] takes. For the ext route, the output's
    /// name (`DP-5`); for the portal route, the stream's node id.
    pub id: String,
    /// What a person sees in a picker.
    pub name: String,
    /// Pixel size when known before opening.
    pub size: Option<(u32, u32)>,
}

/// Why a capture could not start or stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    /// Somebody said no: the portal dialog was dismissed or refused.
    Denied(String),
    /// This route cannot work here: a missing protocol, portal or service.
    Unavailable(String),
    /// The capture ended on its own: monitor unplugged, session revoked.
    Ended(String),
    /// Anything else.
    Failed(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureError::Denied(why) => write!(f, "not allowed: {why}"),
            CaptureError::Unavailable(why) => write!(f, "not available: {why}"),
            CaptureError::Ended(why) => write!(f, "capture ended: {why}"),
            CaptureError::Failed(why) => write!(f, "capture failed: {why}"),
        }
    }
}

impl std::error::Error for CaptureError {}

/// A way of capturing whole monitors.
pub trait DesktopBackend: Send + Sync {
    /// A short name for logs and the host window (`ext-image-copy`,
    /// `portal-pipewire`).
    fn name(&self) -> &'static str;

    /// The monitors that can be opened now. The portal route may return an
    /// empty list before the first approval: KDE's dialog is where a person
    /// picks the monitor.
    fn monitors(&self) -> Result<Vec<Monitor>, CaptureError>;

    /// Starts capturing `monitor` (an id from [`Self::monitors`]). `None`
    /// means "the only one, or the one the user picks", and fails when that
    /// is ambiguous; a backend never guesses among several monitors.
    fn open(&self, monitor: Option<&str>) -> Result<Box<dyn MonitorCapture>, CaptureError>;
}

/// A running capture of one monitor. Runs on its own thread.
pub trait MonitorCapture: Send {
    /// Waits up to `timeout` for a new picture. `Ok(None)` means nothing
    /// changed in that time (not the end). An error ends the capture.
    fn next(&mut self, timeout: Duration) -> Result<Option<Frame>, CaptureError>;
}
