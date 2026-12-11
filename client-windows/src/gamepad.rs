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
