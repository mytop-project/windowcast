//! The Windows client's gamepads: up to four XInput pads, read each time a
//! stream window goes round its loop and sent to the host whole on every
//! change ([`InputEvent::Gamepad`]), with [`InputEvent::GamepadGone`] when
//! one is unplugged.
//!
//! Only the stream window in front sends, and only while it sends input, so
//! two stream windows never drive the host's pads at once. A window that
//! loses the front or stops sending input lets go of every button and
//! centres every stick first, and keeps the host's pad plugged in, so a game
//! doesn't see its controller vanish each time the user clicks elsewhere.
//!
//! XInput leaves out the Guide button (only the undocumented
//! `XInputGetStateEx` has it), so the host never sees it from this client.

use std::time::{Duration, Instant};

use windowcast_protocol::{GamepadState, InputEvent};

/// How long an empty slot is left before it is read again. XInput is slow
/// on a slot with nothing in it, so those are not read on every round.
const EMPTY_SLOT_EVERY: Duration = Duration::from_secs(1);

/// The four XInput slots and what the host was last told about each.
pub struct Pads {
    /// `None` while the host has been told nothing about the slot, or was
    /// told that its pad went.
    sent: [Option<GamepadState>; 4],
    /// When each empty slot may be read again.
    next_look: [Instant; 4],
}

impl Pads {
    pub fn new(now: Instant) -> Self {
        Self {
            sent: [None; 4],
            next_look: [now; 4],
        }
    }

    /// What to send the host this round. `active` is whether this window
    /// may drive the host's pads now (in front, sending input); `read`
    /// gives a slot's pad, `None` when the slot is empty.
    pub fn poll(
        &mut self,
        active: bool,
        now: Instant,
        mut read: impl FnMut(u8) -> Option<GamepadState>,
    ) -> Vec<InputEvent> {
        let mut events = Vec::new();
        for pad in 0..4u8 {
            let slot = usize::from(pad);
            if !active {
                if self.sent[slot].is_some_and(|state| state != GamepadState::default()) {
                    self.sent[slot] = Some(GamepadState::default());
                    events.push(InputEvent::Gamepad {
                        pad,
                        state: GamepadState::default(),
                    });
                }
                continue;
            }
            if self.sent[slot].is_none() && now < self.next_look[slot] {
                continue;
            }
            match read(pad) {
                Some(state) => {
                    if self.sent[slot] != Some(state) {
                        self.sent[slot] = Some(state);
                        events.push(InputEvent::Gamepad { pad, state });
                    }
                }
                None => {
                    if self.sent[slot].take().is_some() {
                        events.push(InputEvent::GamepadGone { pad });
                    }
                    self.next_look[slot] = now + EMPTY_SLOT_EVERY;
                }
            }
        }
        events
    }

    /// Unplugs every pad the host was told about, for a window that is
    /// going away.
    pub fn unplug_all(&mut self) -> Vec<InputEvent> {
        (0..4u8)
            .filter(|&pad| self.sent[usize::from(pad)].take().is_some())
            .map(|pad| InputEvent::GamepadGone { pad })
            .collect()
    }
}

/// When each pad's motors are due to stop: rumble from the host runs for
/// the time it says (never more than the protocol's bound) or until the
/// next rumble for that pad.
#[derive(Debug, Default)]
pub struct Motors {
    until: [Option<Instant>; 4],
}

impl Motors {
    /// Records a rumble for `pad` at `now`; returns the motor speeds to
    /// set (0, 0 to stop), `None` for a pad this client cannot have.
    pub fn start(
        &mut self,
        pad: u8,
        strong: u16,
        weak: u16,
        duration_ms: u16,
        now: Instant,
    ) -> Option<(u16, u16)> {
        let slot = self.until.get_mut(usize::from(pad))?;
        if strong == 0 && weak == 0 {
            *slot = None;
            return Some((0, 0));
        }
        let duration = duration_ms.clamp(1, windowcast_protocol::MAX_RUMBLE_MS);
        *slot = Some(now + Duration::from_millis(u64::from(duration)));
        Some((strong, weak))
    }

    /// The pads whose time is up at `now`, now counted as stopped.
    pub fn due(&mut self, now: Instant) -> Vec<u8> {
        let mut due = Vec::new();
        for (pad, until) in self.until.iter_mut().enumerate() {
            if until.is_some_and(|until| until <= now) {
                *until = None;
                due.push(pad as u8);
            }
        }
        due
    }

    /// Every pad still running, now counted as stopped.
    pub fn stop_all(&mut self) -> Vec<u8> {
        let mut running = Vec::new();
        for (pad, until) in self.until.iter_mut().enumerate() {
            if until.take().is_some() {
                running.push(pad as u8);
            }
        }
        running
    }
}

#[cfg(windows)]
static MOTORS: std::sync::Mutex<Motors> = std::sync::Mutex::new(Motors { until: [None; 4] });

#[cfg(windows)]
fn set_motors(pad: u8, strong: u16, weak: u16) {
    use windows::Win32::UI::Input::XboxController::{XInputSetState, XINPUT_VIBRATION};
    let vibration = XINPUT_VIBRATION {
        wLeftMotorSpeed: strong,
        wRightMotorSpeed: weak,
    };
    // A slot with no pad, or a pad without motors, answers with an error
    // and stays still: nothing more to do.
    let _ = unsafe { XInputSetState(u32::from(pad), &vibration) };
}

/// Runs XInput pad `pad`'s motors for the host (the client's
/// `Event::GamepadRumble`).
/// XInput's left motor is the heavy one, its right the light one.
#[cfg(windows)]
pub fn rumble(pad: u8, strong: u16, weak: u16, duration_ms: u16) {
    static STOPPER: std::sync::Once = std::sync::Once::new();
    STOPPER.call_once(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_millis(20));
            let due = MOTORS.lock().expect("motors").due(Instant::now());
            for pad in due {
                set_motors(pad, 0, 0);
            }
        });
    });
    let speeds =
        MOTORS
            .lock()
            .expect("motors")
            .start(pad, strong, weak, duration_ms, Instant::now());
    if let Some((strong, weak)) = speeds {
        set_motors(pad, strong, weak);
    }
}

/// Stops every pad the host set rumbling (the session or its input ended).
#[cfg(windows)]
pub fn stop_rumble() {
    let running = MOTORS.lock().expect("motors").stop_all();
    for pad in running {
        set_motors(pad, 0, 0);
    }
}

/// Rumble needs XInput; elsewhere a controller is left still.
#[cfg(not(windows))]
pub fn rumble(_pad: u8, _strong: u16, _weak: u16, _duration_ms: u16) {}

#[cfg(not(windows))]
pub fn stop_rumble() {}

/// Slot `pad`'s XInput pad, `None` when nothing is plugged in there.
#[cfg(windows)]
pub fn read(pad: u8) -> Option<GamepadState> {
    use windows::Win32::UI::Input::XboxController::{XInputGetState, XINPUT_STATE};

    let mut state = XINPUT_STATE::default();
    if unsafe { XInputGetState(u32::from(pad), &mut state) } != 0 {
        return None;
    }
    let pad = state.Gamepad;
    // windowcast's button bits are XInput's, and XInput's sticks are already
    // up and right positive.
    Some(GamepadState {
        buttons: u32::from(pad.wButtons.0),
        left_x: pad.sThumbLX,
        left_y: pad.sThumbLY,
        right_x: pad.sThumbRX,
        right_y: pad.sThumbRY,
        left_trigger: pad.bLeftTrigger,
        right_trigger: pad.bRightTrigger,
    })
}

#[cfg(test)]
mod motor_tests {
    use super::*;

    #[test]
    fn rumble_runs_for_its_time_bounded_and_a_new_one_replaces_it() {
        let now = Instant::now();
        let mut motors = Motors::default();
        assert_eq!(motors.start(0, 100, 200, 50, now), Some((100, 200)));
        assert_eq!(motors.start(1, 1, 1, u16::MAX, now), Some((1, 1)));
        assert!(motors.due(now + Duration::from_millis(49)).is_empty());
        assert_eq!(motors.due(now + Duration::from_millis(50)), vec![0]);
        // Pad 1 asked for longer than the protocol allows.
        let bound = u64::from(windowcast_protocol::MAX_RUMBLE_MS);
        assert_eq!(motors.due(now + Duration::from_millis(bound)), vec![1]);
        // A newer rumble replaces the older one's end.
        motors.start(2, 5, 5, 10, now);
        motors.start(2, 5, 5, 500, now);
        assert!(motors.due(now + Duration::from_millis(100)).is_empty());
    }

    #[test]
    fn a_stop_is_immediate_and_unknown_pads_are_refused() {
        let now = Instant::now();
        let mut motors = Motors::default();
        motors.start(3, 9, 9, 1000, now);
        assert_eq!(motors.start(3, 0, 0, 1000, now), Some((0, 0)));
        assert!(motors.due(now + Duration::from_secs(5)).is_empty());
        assert_eq!(motors.start(4, 9, 9, 10, now), None);
        motors.start(0, 1, 0, 1000, now);
        motors.start(2, 0, 1, 1000, now);
        assert_eq!(motors.stop_all(), vec![0, 2]);
        assert!(motors.stop_all().is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windowcast_protocol::GamepadButtons;

    fn pressed(buttons: u32) -> GamepadState {
        GamepadState {
            buttons,
            ..GamepadState::default()
        }
    }

    #[test]
    fn a_pad_is_sent_once_per_change() {
        let now = Instant::now();
        let mut pads = Pads::new(now);
        let a = pressed(GamepadButtons::A);
        let read = |pad: u8| (pad == 1).then_some(a);
        assert_eq!(
            pads.poll(true, now, read),
            vec![InputEvent::Gamepad { pad: 1, state: a }]
        );
        assert!(pads.poll(true, now, read).is_empty());
        let b = pressed(GamepadButtons::B);
        assert_eq!(
            pads.poll(true, now, |pad| (pad == 1).then_some(b)),
            vec![InputEvent::Gamepad { pad: 1, state: b }]
        );
    }

    #[test]
    fn an_unplugged_pad_is_said_gone_and_its_slot_rested() {
        let now = Instant::now();
        let mut pads = Pads::new(now);
        pads.poll(true, now, |pad| (pad == 0).then(GamepadState::default));
        assert_eq!(
            pads.poll(true, now, |_| None),
            vec![InputEvent::GamepadGone { pad: 0 }]
        );
        let mut reads = 0;
        pads.poll(true, now + Duration::from_millis(10), |_| {
            reads += 1;
            None
        });
        assert_eq!(reads, 0, "empty slots wait before they are read again");
        pads.poll(true, now + EMPTY_SLOT_EVERY, |_| {
            reads += 1;
            None
        });
        assert_eq!(reads, 4);
    }

    #[test]
    fn a_window_that_loses_the_front_lets_go_and_takes_it_back() {
        let now = Instant::now();
        let mut pads = Pads::new(now);
        let held = pressed(GamepadButtons::A | GamepadButtons::DPAD_UP);
        pads.poll(true, now, |pad| (pad == 2).then_some(held));
        assert_eq!(
            pads.poll(false, now, |_| panic!("not read while in the back")),
            vec![InputEvent::Gamepad {
                pad: 2,
                state: GamepadState::default()
            }]
        );
        assert!(pads.poll(false, now, |_| None).is_empty());
        assert_eq!(
            pads.poll(true, now, |pad| (pad == 2).then_some(held)),
            vec![InputEvent::Gamepad {
                pad: 2,
                state: held
            }]
        );
        assert_eq!(pads.unplug_all(), vec![InputEvent::GamepadGone { pad: 2 }]);
        assert!(pads.unplug_all().is_empty());
    }
}
