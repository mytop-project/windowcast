//! Remote control of a compositor-granted window (`mytop-window-control-v1`,
//! protocols/). The Mytop compositor grants control separately from
//! capture, at the computer, and can take it back at any time; this side
//! only learns whether control is granted and sends input for the one
//! shared window. Requests go out from the session's input thread on the
//! capture's own connection; the grant's events are read wherever that
//! connection is dispatched.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use wayland_client::{Connection, Proxy};
use windowcast_protocol::{InputEvent, PointerButton, TouchPhase};

#[allow(dead_code, non_camel_case_types, non_upper_case_globals, clippy::all)]
pub mod protocol {
    use wayland_client;
    pub mod __interfaces {
        wayland_scanner::generate_interfaces!("protocols/mytop-window-control-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/mytop-window-control-v1.xml");
}

use protocol::mytop_window_control_manager_v1::MytopWindowControlManagerV1;
use protocol::mytop_window_control_v1::{Axis, MytopWindowControlV1, State};

/// evdev code of the left Shift key.
const KEY_LEFTSHIFT: u32 = 42;

/// The control object of one share and whether control is granted now.
pub struct RemoteControl {
    conn: Connection,
    control: MytopWindowControlV1,
    _manager: MytopWindowControlManagerV1,
    granted: Arc<AtomicBool>,
    /// The captured picture's size: input arrives normalized to it, and the
    /// compositor takes frame pixels. A share ends if the window resizes.
    width: f64,
    height: f64,
    /// Characters the US layout types, as (evdev code, with Shift).
    typeable: HashMap<char, (u32, bool)>,
}

/// What a control object's events update: whether control is granted.
pub(crate) type Granted = Arc<AtomicBool>;

impl RemoteControl {
    pub(crate) fn new(
        conn: Connection,
        manager: MytopWindowControlManagerV1,
        control: MytopWindowControlV1,
        granted: Granted,
        size: (u32, u32),
    ) -> Self {
        Self {
            conn,
            control,
            _manager: manager,
            granted,
            width: f64::from(size.0.max(1)),
            height: f64::from(size.1.max(1)),
            typeable: crate::input::us_typeable().unwrap_or_default(),
        }
    }

    /// Whether the person at the computer allows control right now.
    pub fn granted(&self) -> bool {
        self.granted.load(Ordering::Acquire) && self.control.is_alive()
    }

    fn move_to(&self, x: f32, y: f32) {
        self.control
            .pointer_motion(pixel(x, self.width), pixel(y, self.height));
    }

    fn button(&self, button: PointerButton, pressed: bool) {
        self.control
            .pointer_button(crate::input::button_code(button), state(pressed));
    }

    fn key(&self, code: u32, pressed: bool) {
        self.control.key(code, state(pressed));
    }

    /// Sends one input event. The compositor drops whatever arrives while
    /// control is not granted, so checking here only saves the round trip.
    pub fn inject(&self, event: &InputEvent) {
        if !self.granted() {
            return;
        }
        match event {
            InputEvent::PointerMove { x, y, .. } => self.move_to(*x, *y),
            InputEvent::PointerButton {
                button, pressed, ..
            } => self.button(*button, *pressed),
            InputEvent::PointerScroll { dx, dy, .. } => {
                for (axis, notches) in scroll(*dx, *dy) {
                    self.control.pointer_axis(axis, notches);
                }
            }
            InputEvent::Key { keycode, pressed } => self.key(*keycode, *pressed),
            InputEvent::Text { text } => {
                for c in text.chars() {
                    let Some(&(code, shift)) = self.typeable.get(&c) else {
                        continue;
                    };
                    if shift {
                        self.key(KEY_LEFTSHIFT, true);
                    }
                    self.key(code, true);
                    self.key(code, false);
                    if shift {
                        self.key(KEY_LEFTSHIFT, false);
                    }
                }
            }
            InputEvent::Touch { x, y, phase, .. } => {
                self.move_to(*x, *y);
                match phase {
                    TouchPhase::Start => self.button(PointerButton::Left, true),
                    TouchPhase::End | TouchPhase::Cancel => self.button(PointerButton::Left, false),
                    TouchPhase::Move => {}
                }
            }
            InputEvent::Gamepad { .. } | InputEvent::GamepadGone { .. } => {}
        }
        let _ = self.conn.flush();
    }
}

/// A normalized coordinate as a pixel of a picture `size` pixels across,
/// kept inside the picture.
fn pixel(normalized: f32, size: f64) -> f64 {
    let normalized = if normalized.is_finite() {
        normalized
    } else {
        0.0
    };
    (f64::from(normalized).clamp(0.0, 1.0) * size).min(size - 1.0)
}

/// Wheel notches per axis. A positive `dy` scrolls content up; the
/// compositor's vertical axis, like wl_pointer's, runs down.
fn scroll(dx: f32, dy: f32) -> Vec<(Axis, f64)> {
    let mut axes = Vec::new();
    if dy != 0.0 && dy.is_finite() {
        axes.push((Axis::Vertical, -f64::from(dy)));
    }
    if dx != 0.0 && dx.is_finite() {
        axes.push((Axis::Horizontal, f64::from(dx)));
    }
    axes
}

fn state(pressed: bool) -> State {
    if pressed {
        State::Pressed
    } else {
        State::Released
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_land_inside_the_picture() {
        assert_eq!(pixel(0.0, 1920.0), 0.0);
        assert_eq!(pixel(0.5, 1920.0), 960.0);
        assert_eq!(pixel(1.0, 1920.0), 1919.0);
        assert_eq!(pixel(-3.0, 1920.0), 0.0);
        assert_eq!(pixel(7.0, 1080.0), 1079.0);
        assert_eq!(pixel(f32::NAN, 1080.0), 0.0);
    }

    #[test]
    fn the_wheel_scrolls_the_way_the_viewer_turned_it() {
        assert_eq!(scroll(0.0, 1.0), vec![(Axis::Vertical, -1.0)]);
        assert_eq!(scroll(-2.0, 0.0), vec![(Axis::Horizontal, -2.0)]);
        assert!(scroll(0.0, 0.0).is_empty());
        assert!(scroll(f32::INFINITY, f32::NAN).is_empty());
    }

    #[test]
    fn the_protocol_matches_the_compositor() {
        use wayland_client::Proxy;
        assert_eq!(
            MytopWindowControlManagerV1::interface().name,
            "mytop_window_control_manager_v1"
        );
        assert_eq!(
            MytopWindowControlV1::interface().name,
            "mytop_window_control_v1"
        );
        assert_eq!(State::Pressed as u32, 1);
        assert_eq!(Axis::Horizontal as u32, 1);
    }
}
