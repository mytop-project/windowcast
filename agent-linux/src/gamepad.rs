//! The client's gamepads on Linux: one uinput device per pad, laid out as
//! the kernel's xpad driver lays out an Xbox 360 pad (same buttons, axes,
//! ranges and USB ids), so SDL, Steam and games map it like the real one.
//! Needs write access to /dev/uinput (root, or a udev rule giving it to a
//! group the host's user is in).
//!
//! Each pad also takes force feedback as xpad does (rumble effects only):
//! a game's rumble is reported back ([`GamepadSink::feedback`]) for the
//! client to run on its own controller.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::os::fd::{AsRawFd, BorrowedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, EventSummary, EventType, FFEffectCode,
    FFEffectKind, InputEvent, InputId, KeyCode, UInputCode, UinputAbsSetup,
};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use windowcast_host::gamepad::{GamepadSink, Rumble, RumbleOut, MAX_PADS};
use windowcast_protocol::{GamepadButtons, GamepadState};

pub const UINPUT: &str = "/dev/uinput";

/// Button bits and the keys they press, as xpad reports them.
const BUTTONS: [(u32, KeyCode); 11] = [
    (GamepadButtons::A, KeyCode::BTN_SOUTH),
    (GamepadButtons::B, KeyCode::BTN_EAST),
    (GamepadButtons::X, KeyCode::BTN_NORTH),
    (GamepadButtons::Y, KeyCode::BTN_WEST),
    (GamepadButtons::LEFT_SHOULDER, KeyCode::BTN_TL),
    (GamepadButtons::RIGHT_SHOULDER, KeyCode::BTN_TR),
    (GamepadButtons::BACK, KeyCode::BTN_SELECT),
    (GamepadButtons::START, KeyCode::BTN_START),
    (GamepadButtons::GUIDE, KeyCode::BTN_MODE),
    (GamepadButtons::LEFT_THUMB, KeyCode::BTN_THUMBL),
    (GamepadButtons::RIGHT_THUMB, KeyCode::BTN_THUMBR),
];

/// The name pad `pad` (0 to 3) gets.
pub fn pad_name(pad: u8) -> String {
    format!("windowcast gamepad {}", pad + 1)
}

/// The most effects a game may upload to one pad (xpad allows 16).
const MAX_EFFECTS: u32 = 16;

/// The rumble effects a game uploaded to one pad, and which one plays.
/// Plain data so the rules are tested without a device.
#[derive(Debug, Default)]
pub struct Effects {
    /// Effect id to (strong, weak, length in ms; 0 is "until stopped").
    uploaded: HashMap<i16, (u16, u16, u16)>,
    playing: Option<i16>,
}

impl Effects {
    /// A game uploads effect `id`: accepted only as a rumble (`rumble` is
    /// its strong and weak magnitudes), and only up to [`MAX_EFFECTS`].
    pub fn upload(&mut self, id: i16, rumble: Option<(u16, u16)>, length_ms: u16) -> bool {
        let Some((strong, weak)) = rumble else {
            return false;
        };
        if !self.uploaded.contains_key(&id) && self.uploaded.len() >= MAX_EFFECTS as usize {
            return false;
        }
        self.uploaded.insert(id, (strong, weak, length_ms));
        true
    }

    /// A game erases effect `id`: a stop if it was playing.
    pub fn erase(&mut self, id: i16) -> Option<(u16, u16, u16)> {
        self.uploaded.remove(&id);
        if self.playing == Some(id) {
            self.playing = None;
            return Some((0, 0, 0));
        }
        None
    }

    /// A game plays effect `id` (`count` above 0) or stops it (0): what
    /// the pad's motors do now, or nothing for an effect it never uploaded.
    pub fn play(&mut self, id: i16, count: i32) -> Option<(u16, u16, u16)> {
        let effect = *self.uploaded.get(&id)?;
        if count > 0 {
            self.playing = Some(id);
            Some(effect)
        } else if self.playing == Some(id) {
            self.playing = None;
            Some((0, 0, 0))
        } else {
            None
        }
    }
}

/// One plugged-in pad and the thread that answers its force feedback.
struct Pad {
    device: Arc<Mutex<VirtualDevice>>,
    stop: Arc<AtomicBool>,
    watcher: Option<JoinHandle<()>>,
}

impl Drop for Pad {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
        // The device goes after its watcher, which destroys it.
    }
}

/// One session's pads.
pub struct LinuxPads {
    pads: [Option<Pad>; MAX_PADS as usize],
    rumble: Option<RumbleOut>,
}

impl LinuxPads {
    /// Checks that pads can be made at all, so a host without access says
    /// why once instead of failing at every event.
    pub fn open() -> Result<Self, String> {
        OpenOptions::new().write(true).open(UINPUT).map_err(|e| {
            format!(
                "gamepads need write access to {UINPUT} ({e}); a udev rule can give it to the host's user"
            )
        })?;
        Ok(LinuxPads {
            pads: Default::default(),
            rumble: None,
        })
    }
}

fn make(pad: u8) -> std::io::Result<VirtualDevice> {
    let mut keys = AttributeSet::<KeyCode>::new();
    for (_, key) in BUTTONS {
        keys.insert(key);
    }
    let stick = AbsInfo::new(0, -32768, 32767, 16, 128, 0);
    let trigger = AbsInfo::new(0, 0, 255, 0, 0, 0);
    let hat = AbsInfo::new(0, -1, 1, 0, 0, 0);
    let name = pad_name(pad);
    let mut rumble = AttributeSet::<FFEffectCode>::new();
    rumble.insert(FFEffectCode::FF_RUMBLE);
    let mut builder = VirtualDevice::builder()?
        .name(&name)
        // The wired Xbox 360 pad's ids, which game controller databases know.
        .input_id(InputId::new(BusType::BUS_USB, 0x045e, 0x028e, 0x0110))
        .with_keys(&keys)?
        .with_ff(&rumble)?
        .with_ff_effects_max(MAX_EFFECTS);
    for (axis, info) in [
        (AbsoluteAxisCode::ABS_X, stick),
        (AbsoluteAxisCode::ABS_Y, stick),
        (AbsoluteAxisCode::ABS_RX, stick),
        (AbsoluteAxisCode::ABS_RY, stick),
        (AbsoluteAxisCode::ABS_Z, trigger),
        (AbsoluteAxisCode::ABS_RZ, trigger),
        (AbsoluteAxisCode::ABS_HAT0X, hat),
        (AbsoluteAxisCode::ABS_HAT0Y, hat),
    ] {
        builder = builder.with_absolute_axis(&UinputAbsSetup::new(axis, info))?;
    }
    builder.build()
}

/// The events that report `state`. Sticks are up positive in windowcast
/// and down positive in evdev; xpad flips them with a bitwise not, which
/// maps the whole range onto itself.
pub fn events(state: &GamepadState) -> Vec<InputEvent> {
    let key = |code: KeyCode, on: bool| InputEvent::new(EventType::KEY.0, code.0, i32::from(on));
    let abs =
        |axis: AbsoluteAxisCode, value: i32| InputEvent::new(EventType::ABSOLUTE.0, axis.0, value);
    let pressed = |bit: u32| state.buttons & bit != 0;
    let hat = |minus: u32, plus: u32| i32::from(pressed(plus)) - i32::from(pressed(minus));
    let mut events: Vec<InputEvent> = BUTTONS
        .iter()
        .map(|(bit, code)| key(*code, pressed(*bit)))
        .collect();
    events.extend([
        abs(AbsoluteAxisCode::ABS_X, i32::from(state.left_x)),
        abs(AbsoluteAxisCode::ABS_Y, i32::from(!state.left_y)),
        abs(AbsoluteAxisCode::ABS_RX, i32::from(state.right_x)),
        abs(AbsoluteAxisCode::ABS_RY, i32::from(!state.right_y)),
        abs(AbsoluteAxisCode::ABS_Z, i32::from(state.left_trigger)),
        abs(AbsoluteAxisCode::ABS_RZ, i32::from(state.right_trigger)),
        abs(
            AbsoluteAxisCode::ABS_HAT0X,
            hat(GamepadButtons::DPAD_LEFT, GamepadButtons::DPAD_RIGHT),
        ),
        abs(
            AbsoluteAxisCode::ABS_HAT0Y,
            hat(GamepadButtons::DPAD_UP, GamepadButtons::DPAD_DOWN),
        ),
    ]);
    events
}

/// Plugs pad `pad` in, with a thread answering its force feedback. It runs
/// even when nobody takes the rumble (`rumble` is `None`): a game's upload
/// waits for an answer, and must never hang for want of one.
fn plug_in(pad: u8, rumble: Option<RumbleOut>) -> std::io::Result<Pad> {
    let device = make(pad)?;
    let fd = device.as_raw_fd();
    // SAFETY: the device owns the descriptor, which stays open while the
    // device exists.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    let flags = rustix::fs::fcntl_getfl(borrowed)?;
    rustix::fs::fcntl_setfl(borrowed, flags | rustix::fs::OFlags::NONBLOCK)?;
    let device = Arc::new(Mutex::new(device));
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let device = Arc::clone(&device);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || watch(pad, fd, &device, &stop, rumble.as_ref()))
    };
    Ok(Pad {
        device,
        stop,
        watcher: Some(watcher),
    })
}

/// Answers a game's force feedback on pad `pad`: uploads and erases are
/// acknowledged (rumble effects only), and played effects reported.
fn watch(
    pad: u8,
    fd: RawFd,
    device: &Mutex<VirtualDevice>,
    stop: &AtomicBool,
    out: Option<&RumbleOut>,
) {
    let tick = Duration::from_millis(100);
    let mut effects = Effects::default();
    while !stop.load(Ordering::SeqCst) {
        // SAFETY: `device`, held by this thread, keeps the descriptor open.
        let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
        let mut fds = [PollFd::new(&borrowed, PollFlags::IN)];
        let timespec = Timespec {
            tv_sec: tick.as_secs() as _,
            tv_nsec: tick.subsec_nanos() as _,
        };
        if !matches!(poll(&mut fds, Some(&timespec)), Ok(n) if n > 0) {
            continue;
        }
        let mut device = device.lock().expect("gamepad device");
        let events: Vec<InputEvent> = match device.fetch_events() {
            Ok(events) => events.collect(),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => {
                eprintln!("gamepad {} force feedback: {e}", pad + 1);
                return;
            }
        };
        for event in events {
            let motors = match event.destructure() {
                EventSummary::UInput(event, UInputCode::UI_FF_UPLOAD, _) => {
                    if let Ok(mut upload) = device.process_ff_upload(event) {
                        let effect = upload.effect();
                        let rumble = match effect.kind {
                            FFEffectKind::Rumble {
                                strong_magnitude,
                                weak_magnitude,
                            } => Some((strong_magnitude, weak_magnitude)),
                            _ => None,
                        };
                        let accepted =
                            effects.upload(upload.effect_id(), rumble, effect.replay.length);
                        upload.set_retval(if accepted {
                            0
                        } else {
                            -rustix::io::Errno::INVAL.raw_os_error()
                        });
                    }
                    None
                }
                EventSummary::UInput(event, UInputCode::UI_FF_ERASE, _) => device
                    .process_ff_erase(event)
                    .ok()
                    .and_then(|erase| effects.erase(erase.effect_id() as i16)),
                EventSummary::ForceFeedback(_, code, count) => effects.play(code.0 as i16, count),
                _ => None,
            };
            if let (Some((strong, weak, duration_ms)), Some(out)) = (motors, out) {
                out.send(Rumble {
                    pad,
                    strong,
                    weak,
                    duration_ms,
                });
            }
        }
    }
}

impl GamepadSink for LinuxPads {
    fn set(&mut self, pad: u8, state: &GamepadState) {
        let Some(slot) = self.pads.get_mut(usize::from(pad)) else {
            return;
        };
        if slot.is_none() {
            match plug_in(pad, self.rumble.clone()) {
                Ok(device) => *slot = Some(device),
                Err(e) => {
                    eprintln!("gamepad {}: {e}", pad + 1);
                    return;
                }
            }
        }
        if let Some(plugged) = slot.as_ref() {
            let mut device = plugged.device.lock().expect("gamepad device");
            if let Err(e) = device.emit(&events(state)) {
                eprintln!("gamepad {}: {e}", pad + 1);
            }
        }
    }

    fn feedback(&mut self, out: RumbleOut) {
        self.rumble = Some(out);
    }

    fn remove(&mut self, pad: u8) {
        if let Some(slot) = self.pads.get_mut(usize::from(pad)) {
            // Dropping the device destroys it.
            slot.take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_rumble_effects_are_taken_and_played() {
        let mut effects = Effects::default();
        assert!(
            !effects.upload(0, None, 100),
            "a periodic effect is refused"
        );
        assert!(effects.upload(1, Some((40_000, 100)), 250));
        assert_eq!(effects.play(1, 1), Some((40_000, 100, 250)));
        assert_eq!(effects.play(1, 0), Some((0, 0, 0)));
        // Stopping what does not play, or playing what was never
        // uploaded, does nothing.
        assert_eq!(effects.play(1, 0), None);
        assert_eq!(effects.play(7, 1), None);
    }

    #[test]
    fn erasing_the_playing_effect_stops_the_motors() {
        let mut effects = Effects::default();
        effects.upload(2, Some((1, 2)), 0);
        effects.upload(3, Some((3, 4)), 0);
        effects.play(2, 1);
        assert_eq!(effects.erase(3), None);
        assert_eq!(effects.erase(2), Some((0, 0, 0)));
        assert_eq!(effects.play(2, 1), None);
    }

    #[test]
    fn a_pad_holds_at_most_sixteen_effects() {
        let mut effects = Effects::default();
        for id in 0..MAX_EFFECTS as i16 {
            assert!(effects.upload(id, Some((1, 1)), 10));
        }
        assert!(!effects.upload(99, Some((1, 1)), 10));
        // Replacing an uploaded one still works.
        assert!(effects.upload(5, Some((9, 9)), 10));
    }

    fn value(events: &[InputEvent], kind: EventType, code: u16) -> i32 {
        events
            .iter()
            .find(|e| e.event_type() == kind && e.code() == code)
            .map(|e| e.value())
            .unwrap()
    }

    #[test]
    fn the_state_maps_as_xpad_reports_it() {
        let events = events(&GamepadState {
            buttons: GamepadButtons::A
                | GamepadButtons::Y
                | GamepadButtons::DPAD_LEFT
                | GamepadButtons::DPAD_DOWN,
            left_x: 12000,
            left_y: 32767,
            right_x: -32768,
            right_y: -32768,
            left_trigger: 200,
            right_trigger: 0,
        });
        let abs = |axis: AbsoluteAxisCode| value(&events, EventType::ABSOLUTE, axis.0);
        assert_eq!(value(&events, EventType::KEY, KeyCode::BTN_SOUTH.0), 1);
        assert_eq!(value(&events, EventType::KEY, KeyCode::BTN_WEST.0), 1);
        assert_eq!(value(&events, EventType::KEY, KeyCode::BTN_EAST.0), 0);
        assert_eq!(abs(AbsoluteAxisCode::ABS_X), 12000);
        // Full up is the bottom of evdev's range, full down the top.
        assert_eq!(abs(AbsoluteAxisCode::ABS_Y), -32768);
        assert_eq!(abs(AbsoluteAxisCode::ABS_RY), 32767);
        assert_eq!(abs(AbsoluteAxisCode::ABS_RX), -32768);
        assert_eq!(abs(AbsoluteAxisCode::ABS_Z), 200);
        assert_eq!(abs(AbsoluteAxisCode::ABS_HAT0X), -1);
        assert_eq!(abs(AbsoluteAxisCode::ABS_HAT0Y), 1);
    }
}
