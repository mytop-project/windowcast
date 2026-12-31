//! A pad plugged into ViGEmBus and read back through XInput, then
//! unplugged. Plugging a pad in is a real device arrival: Windows plays its
//! hardware sounds and running games see a pad for a moment, so this runs
//! only when WINDOWCAST_TEST_VIGEM is set.
#![cfg(windows)]

use std::time::{Duration, Instant};

use windowcast_agent_windows::gamepad::WindowsPads;
use windowcast_host::gamepad::GamepadSink;
use windowcast_protocol::{GamepadButtons, GamepadState};
use windows::Win32::UI::Input::XboxController::{XInputGetState, XINPUT_STATE};

fn read(slot: u32) -> Option<XINPUT_STATE> {
    let mut state = XINPUT_STATE::default();
    (unsafe { XInputGetState(slot, &mut state) } == 0).then_some(state)
}

#[test]
fn a_pad_reads_back_through_xinput() {
    if std::env::var_os("WINDOWCAST_TEST_VIGEM").is_none() {
        println!("skipped: plugs in a pad (device sounds); set WINDOWCAST_TEST_VIGEM to run");
        return;
    }
    let mut pads = WindowsPads::open().unwrap();
    let state = GamepadState {
        buttons: GamepadButtons::B | GamepadButtons::RIGHT_SHOULDER | GamepadButtons::DPAD_UP,
        left_x: -20000,
        left_y: 20000,
        right_x: 300,
        right_y: -32768,
        left_trigger: 10,
        right_trigger: 255,
    };
    pads.set(0, &state);
    let slot = pads.user_index(0).expect("the pad has no XInput slot");
    let start = Instant::now();
    let got = loop {
        if let Some(got) = read(slot).filter(|s| s.Gamepad.wButtons.0 != 0) {
            break got;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "XInput slot {slot} never showed the pad"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let pad = got.Gamepad;
    println!(
        "XInput slot {slot}: buttons {:#06x}, sticks ({}, {}) ({}, {}), triggers {} {}",
        pad.wButtons.0,
        pad.sThumbLX,
        pad.sThumbLY,
        pad.sThumbRX,
        pad.sThumbRY,
        pad.bLeftTrigger,
        pad.bRightTrigger
    );
    assert_eq!(u32::from(pad.wButtons.0), state.buttons);
    assert_eq!(
        (pad.sThumbLX, pad.sThumbLY, pad.sThumbRX, pad.sThumbRY),
        (-20000, 20000, 300, -32768)
    );
    assert_eq!((pad.bLeftTrigger, pad.bRightTrigger), (10, 255));

    pads.remove(0);
    let start = Instant::now();
    while read(slot).is_some() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "slot {slot} still connected"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A game's XInputSetState on the virtual pad comes back as rumble for the
/// client, and stops when the game stops it. Plugs a pad in (device
/// sounds), so only with WINDOWCAST_TEST_VIGEM.
#[test]
fn a_games_rumble_comes_back_for_the_client() {
    use windowcast_host::gamepad::{Rumble, RumbleOut};
    use windows::Win32::UI::Input::XboxController::{XInputSetState, XINPUT_VIBRATION};

    if std::env::var_os("WINDOWCAST_TEST_VIGEM").is_none() {
        println!("skipped: plugs in a pad (device sounds); set WINDOWCAST_TEST_VIGEM to run");
        return;
    }
    let mut pads = WindowsPads::open().unwrap();
    let out = RumbleOut::new();
    out.set_plugged(1, true);
    pads.feedback(out.clone());
    pads.set(1, &GamepadState::default());
    let slot = pads.user_index(1).expect("the pad has no XInput slot");
    let next = |what: &str| -> Rumble {
        let start = Instant::now();
        loop {
            if let Some(rumble) = out.take().pop() {
                return rumble;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "no {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let set = |left: u16, right: u16| {
        let vibration = XINPUT_VIBRATION {
            wLeftMotorSpeed: left,
            wRightMotorSpeed: right,
        };
        assert_eq!(unsafe { XInputSetState(slot, &vibration) }, 0);
    };
    set(65535, 32896);
    let rumble = next("rumble");
    assert_eq!((rumble.pad, rumble.strong, rumble.weak), (1, 65535, 32896));
    set(0, 0);
    assert_eq!(next("stop"), Rumble::stop(1));
    pads.remove(1);
}
