//! Input from the client, injected with SendInput: the pointer in screen
//! coordinates mapped from the window's captured picture, keys as scan
//! codes (the evdev keycodes windowcast sends are the XT set-1 codes for
//! the main block), typed text as Unicode characters. A touch drives the
//! pointer (the first finger only). Gamepads do not come here: they are
//! ViGEmBus pads (`crate::gamepad`). While the input desktop is out of
//! reach (the PC is locked), SendInput is refused, and each event is
//! posted to the window as a message instead (`crate::posted`).

use std::sync::Mutex;

use windowcast_protocol::{InputEvent, PointerButton, TouchPhase, WindowId};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, SetForegroundWindow, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, XBUTTON1, XBUTTON2,
};

use crate::lock;
use crate::posted::Posted;
use crate::windows_list::hwnd;

/// One wheel notch, as Windows counts it.
const WHEEL_DELTA: f32 = 120.0;

#[derive(Default)]
pub struct Injector {
    /// The touch that drives the pointer while it is down.
    primary_touch: Mutex<Option<u32>>,
    /// Input as window messages, while the PC is locked.
    posted: Posted,
}

impl Injector {
    pub fn inject(&self, event: &InputEvent, focus: Option<WindowId>) {
        if let InputEvent::PointerMove { window, x, y } = event {
            self.posted.remember_pointer(*window, *x, *y);
        }
        if !lock::input_desktop_reachable() {
            self.posted.inject(event, focus);
            return;
        }
        match event {
            InputEvent::PointerMove { window, x, y } => move_to(*window, *x, *y),
            InputEvent::PointerButton {
                window,
                button,
                pressed,
            } => {
                if *pressed {
                    bring_forward(*window);
                }
                send(&[mouse(
                    0,
                    0,
                    button_data(*button),
                    button_flags(*button, *pressed),
                )]);
            }
            InputEvent::PointerScroll { dy, dx, .. } => {
                let mut inputs = Vec::new();
                if *dy != 0.0 {
                    inputs.push(mouse(
                        0,
                        0,
                        (*dy * WHEEL_DELTA) as i32 as u32,
                        MOUSEEVENTF_WHEEL,
                    ));
                }
                if *dx != 0.0 {
                    inputs.push(mouse(
                        0,
                        0,
                        (*dx * WHEEL_DELTA) as i32 as u32,
                        MOUSEEVENTF_HWHEEL,
                    ));
                }
                send(&inputs);
            }
            InputEvent::Key { keycode, pressed } => {
                if let Some(focus) = focus {
                    if !bring_forward(focus) {
                        // SendInput's key goes wherever Windows' keyboard focus
                        // already is, not to `focus`; with the switch refused
                        // (another window is holding the foreground lock, most
                        // often), sending it anyway would deliver this key to
                        // whatever window that is instead. Posting it by name
                        // keeps it going to the right window, best effort.
                        eprintln!(
                            "window {}: could not bring to front; posting the key instead",
                            focus.0
                        );
                        self.posted.inject(event, Some(focus));
                        return;
                    }
                }
                if let Some((scan, extended)) = windowcast_protocol::keys::scan_from_evdev(*keycode)
                {
                    let mut flags = KEYEVENTF_SCANCODE;
                    if extended {
                        flags |= KEYEVENTF_EXTENDEDKEY;
                    }
                    if !pressed {
                        flags |= KEYEVENTF_KEYUP;
                    }
                    send(&[key(scan, flags)]);
                }
            }
            InputEvent::Text { text } => {
                if let Some(focus) = focus {
                    if !bring_forward(focus) {
                        eprintln!(
                            "window {}: could not bring to front; posting typed text instead",
                            focus.0
                        );
                        self.posted.inject(event, Some(focus));
                        return;
                    }
                }
                let inputs: Vec<INPUT> = text
                    .encode_utf16()
                    .flat_map(|unit| {
                        [
                            key(unit, KEYEVENTF_UNICODE),
                            key(unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                        ]
                    })
                    .collect();
                send(&inputs);
            }
            InputEvent::Touch {
                window,
                id,
                x,
                y,
                phase,
            } => self.touch(*window, *id, *x, *y, *phase),
            // Delivered to the session's pads by host-core.
            InputEvent::Gamepad { .. } | InputEvent::GamepadGone { .. } => {}
        }
    }

    fn touch(&self, window: WindowId, id: u32, x: f32, y: f32, phase: TouchPhase) {
        let mut primary = self.primary_touch.lock().expect("touch state");
        match phase {
            TouchPhase::Start if primary.is_none() => {
                *primary = Some(id);
                bring_forward(window);
                move_to(window, x, y);
                send(&[mouse(0, 0, 0, MOUSEEVENTF_LEFTDOWN)]);
            }
            TouchPhase::Move if *primary == Some(id) => move_to(window, x, y),
            TouchPhase::End | TouchPhase::Cancel if *primary == Some(id) => {
                *primary = None;
                move_to(window, x, y);
                send(&[mouse(0, 0, 0, MOUSEEVENTF_LEFTUP)]);
            }
            _ => {}
        }
    }
}

fn send(inputs: &[INPUT]) {
    if !inputs.is_empty() {
        unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    }
}

fn mouse(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key(scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn button_flags(button: PointerButton, pressed: bool) -> MOUSE_EVENT_FLAGS {
    match (button, pressed) {
        (PointerButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
        (PointerButton::Left, false) => MOUSEEVENTF_LEFTUP,
        (PointerButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
        (PointerButton::Right, false) => MOUSEEVENTF_RIGHTUP,
        (PointerButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
        (PointerButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
        (_, true) => MOUSEEVENTF_XDOWN,
        (_, false) => MOUSEEVENTF_XUP,
    }
}

fn button_data(button: PointerButton) -> u32 {
    match button {
        PointerButton::Back => u32::from(XBUTTON1),
        PointerButton::Forward => u32::from(XBUTTON2),
        _ => 0,
    }
}

/// The window's captured area on screen: its visible bounds, which is what
/// Windows.Graphics.Capture records.
pub(crate) fn bounds(window: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .ok()?;
    }
    Some(rect)
}

/// Screen position of a point given in the window's picture, [0, 1] each way.
pub fn screen_point(rect: &RECT, x: f32, y: f32) -> (i32, i32) {
    let x = x.clamp(0.0, 1.0);
    let y = y.clamp(0.0, 1.0);
    (
        rect.left + ((rect.right - rect.left - 1) as f32 * x).round() as i32,
        rect.top + ((rect.bottom - rect.top - 1) as f32 * y).round() as i32,
    )
}

/// Where a streamed window, or a whole display, is on the screen.
fn area(window: WindowId) -> Option<RECT> {
    match window.display_index() {
        Some(index) => crate::displays::get(index).map(|display| display.rect),
        None => bounds(hwnd(window)),
    }
}

fn move_to(window: WindowId, x: f32, y: f32) {
    let Some(rect) = area(window) else {
        return;
    };
    let (sx, sy) = screen_point(&rect, x, y);
    // Absolute coordinates span the whole virtual desktop, 0 to 65535.
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
        )
    };
    let ax = ((sx - vx) as i64 * 65535 / (vw - 1) as i64) as i32;
    let ay = ((sy - vy) as i64 * 65535 / (vh - 1) as i64) as i32;
    send(&[mouse(
        ax,
        ay,
        0,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    )]);
}

/// Brings `window` to the foreground, where a key or typed text SendInput
/// sends next will land (SendInput has no window of its own to target).
/// Returns whether it is actually foreground afterwards: Windows refuses a
/// foreground switch outright in some cases (the foreground-lock timeout,
/// another process with the input in its own grip), and a caller sending a
/// key or text anyway would deliver it to whichever window the switch left
/// in front instead of `window`.
fn bring_forward(window: WindowId) -> bool {
    // On a whole display, input goes wherever Windows' focus is.
    if window.display_index().is_some() {
        return true;
    }
    let target = hwnd(window);
    unsafe {
        if GetForegroundWindow() == target {
            return true;
        }
        let _ = SetForegroundWindow(target);
        GetForegroundWindow() == target
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_corners_map_to_the_window_corners() {
        let rect = RECT {
            left: 100,
            top: 50,
            right: 420,
            bottom: 290,
        };
        assert_eq!(screen_point(&rect, 0.0, 0.0), (100, 50));
        assert_eq!(screen_point(&rect, 1.0, 1.0), (419, 289));
        assert_eq!(screen_point(&rect, 2.0, -1.0), (419, 50));
    }
}
