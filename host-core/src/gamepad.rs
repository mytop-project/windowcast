//! Virtual gamepads: the client's controllers, up to four, appear on the
//! host as Xbox-layout pads that games read like real ones. A session gets
//! its pads when its first gamepad event arrives and loses them when it
//! ends.

use windowcast_protocol::GamepadState;

/// The most pads one session drives.
pub const MAX_PADS: u8 = 4;

/// One session's virtual pads. Lives on the session's input thread;
/// dropping it unplugs every pad it made.
pub trait GamepadSink {
    /// Sets pad `pad`'s whole state, plugging the pad in first if it is
    /// new. `pad` is below [`MAX_PADS`].
    fn set(&mut self, pad: u8, state: &GamepadState);
    /// Unplugs pad `pad`, if it is plugged in.
    fn remove(&mut self, pad: u8);
    /// Where to report what games ask of the pads' motors. Called once,
    /// right after the sink is made, before any pad is plugged in. A sink
    /// whose pads cannot rumble ignores it.
    fn feedback(&mut self, _out: RumbleOut) {}
}

/// What a game asked of a virtual pad's motors, as a sink reports it.
/// `duration_ms` of 0 means "until changed" (XInput, and evdev effects with
/// no length); host-core then renews it before [`MAX_RUMBLE_MS`] runs out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rumble {
    pub pad: u8,
    /// The heavy, low-frequency motor, 0 to 65535.
    pub strong: u16,
    /// The light, high-frequency motor, 0 to 65535.
    pub weak: u16,
    pub duration_ms: u16,
}

impl Rumble {
    /// Both motors off.
    pub fn stop(pad: u8) -> Self {
        Rumble {
            pad,
            strong: 0,
            weak: 0,
            duration_ms: 0,
        }
    }

    pub fn is_stop(&self) -> bool {
        self.strong == 0 && self.weak == 0
    }
}

pub use windowcast_protocol::MAX_RUMBLE_MS;

#[derive(Default)]
struct Pending {
    /// The latest report per pad not yet sent: a game that changes its
    /// motors faster than they are sent only has its latest change sent.
    latest: [Option<Rumble>; MAX_PADS as usize],
    /// Which pads the session's client has plugged in now (bit per pad).
    plugged: u8,
}

/// Where a session's virtual pads report rumble. Cheap to clone, never
/// blocks, and drops reports for pads the session's client has not plugged
/// in or has unplugged, so rumble only ever goes back to the controller
/// that drives that pad.
#[derive(Clone, Default)]
pub struct RumbleOut {
    pending: std::sync::Arc<std::sync::Mutex<Pending>>,
    wake: std::sync::Arc<tokio::sync::Notify>,
}

impl RumbleOut {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reports `rumble`, replacing any report for its pad not yet sent.
    pub fn send(&self, rumble: Rumble) {
        if rumble.pad >= MAX_PADS {
            return;
        }
        let mut pending = self.pending.lock().expect("rumble");
        if pending.plugged & (1 << rumble.pad) == 0 {
            return;
        }
        pending.latest[usize::from(rumble.pad)] = Some(rumble);
        drop(pending);
        self.wake.notify_one();
    }

    /// The session's client plugged pad `pad` in, or unplugged it.
    /// host-core calls this as the client's pad events arrive; public for
    /// tests of sinks.
    pub fn set_plugged(&self, pad: u8, plugged: bool) {
        if pad >= MAX_PADS {
            return;
        }
        let mut pending = self.pending.lock().expect("rumble");
        if plugged {
            pending.plugged |= 1 << pad;
        } else {
            pending.plugged &= !(1 << pad);
            pending.latest[usize::from(pad)] = None;
        }
    }

    /// Whether the session's client has pad `pad` plugged in now.
    pub(crate) fn is_plugged(&self, pad: u8) -> bool {
        pad < MAX_PADS && self.pending.lock().expect("rumble").plugged & (1 << pad) != 0
    }

    /// Every report not yet sent, oldest pad first (what host-core sends;
    /// public for tests of sinks).
    pub fn take(&self) -> Vec<Rumble> {
        let mut pending = self.pending.lock().expect("rumble");
        pending.latest.iter_mut().filter_map(Option::take).collect()
    }

    /// Waits until something is reported.
    pub(crate) async fn reported(&self) {
        self.wake.notified().await;
    }
}

/// What actually goes to the client for `rumble`: its duration bounded by
/// [`MAX_RUMBLE_MS`], and a held rumble (no duration) sent for that long so
/// it ends by itself unless renewed.
pub(crate) fn bounded(rumble: Rumble) -> Rumble {
    let duration_ms = if rumble.is_stop() {
        0
    } else if rumble.duration_ms == 0 {
        MAX_RUMBLE_MS
    } else {
        rumble.duration_ms.min(MAX_RUMBLE_MS)
    };
    Rumble {
        duration_ms,
        ..rumble
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rumble_for_pads_the_client_has_not_plugged_in_is_dropped() {
        let out = RumbleOut::new();
        out.send(Rumble {
            pad: 1,
            strong: 9,
            weak: 9,
            duration_ms: 10,
        });
        assert!(out.take().is_empty());
        out.set_plugged(1, true);
        out.send(Rumble {
            pad: 1,
            strong: 9,
            weak: 9,
            duration_ms: 10,
        });
        out.send(Rumble {
            pad: MAX_PADS,
            strong: 9,
            weak: 9,
            duration_ms: 10,
        });
        assert_eq!(out.take().len(), 1);
    }

    #[test]
    fn only_the_latest_report_per_pad_is_kept_and_unplugging_drops_it() {
        let out = RumbleOut::new();
        out.set_plugged(0, true);
        out.set_plugged(2, true);
        for strong in 1..=100 {
            out.send(Rumble {
                pad: 0,
                strong,
                weak: 0,
                duration_ms: 100,
            });
        }
        out.send(Rumble::stop(2));
        assert_eq!(
            out.take(),
            vec![
                Rumble {
                    pad: 0,
                    strong: 100,
                    weak: 0,
                    duration_ms: 100
                },
                Rumble::stop(2)
            ]
        );
        out.send(Rumble {
            pad: 2,
            strong: 5,
            weak: 5,
            duration_ms: 5,
        });
        out.set_plugged(2, false);
        assert!(out.take().is_empty());
    }

    #[test]
    fn durations_are_bounded_and_held_rumble_ends_by_itself() {
        let long = Rumble {
            pad: 0,
            strong: 1,
            weak: 0,
            duration_ms: u16::MAX,
        };
        assert_eq!(bounded(long).duration_ms, MAX_RUMBLE_MS);
        let held = Rumble {
            duration_ms: 0,
            ..long
        };
        assert_eq!(bounded(held).duration_ms, MAX_RUMBLE_MS);
        let short = Rumble {
            duration_ms: 40,
            ..long
        };
        assert_eq!(bounded(short).duration_ms, 40);
        assert_eq!(bounded(Rumble::stop(3)).duration_ms, 0);
    }
}
