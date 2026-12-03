//! The authorization boundary for a session's input: which events from a
//! client reach the host, decided from the session's policy decision and
//! from what the session is streaming. Pure logic, so the boundary is
//! tested on its own (docs/INPUT-AND-AUDIO.md).
//!
//! Two kinds of stream take input, and they are authorized separately:
//!
//! - a window (or RemoteApp window) stream takes input unless the policy
//!   bars input (`input: Some(false)`), as it always has;
//! - a whole-desktop stream takes input only when the policy also grants
//!   `desktop_input`, because a desktop shows and reaches everything on
//!   the screen, not the one window the user picked.
//!
//! An event that names a window is judged by that window's stream; keys,
//! text and gamepads, which name none, are judged by the session's input
//! focus. Nothing else on the host can be reached.

use windowcast_accounts::Decision;
use windowcast_protocol::{InputEvent, WindowId};

/// What a stream the session runs shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamScope {
    /// One window (or one RemoteApp window).
    Window,
    /// A whole desktop (a monitor).
    Desktop,
}

/// Why an event was not delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The policy bars this session's input.
    InputBarred,
    /// The event reaches a whole desktop and the session has no grant for
    /// input to it.
    DesktopInputNotGranted,
    /// The event names a window this session does not stream.
    NotStreamed,
    /// The event names no window and the session has no input focus on a
    /// stream it runs.
    NoFocus,
}

/// What to do with one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Deliver it, with this window as the session's input focus.
    Deliver {
        focus: WindowId,
    },
    Drop(Refusal),
}

/// The policy half of the decision, copied out so the gate does not hold
/// the account machinery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputGate {
    window_input: bool,
    desktop_input: bool,
}

impl InputGate {
    pub fn new(decision: &Decision) -> Self {
        InputGate {
            window_input: decision.allow && decision.input != Some(false),
            desktop_input: decision.desktop_input_allowed(),
        }
    }

    fn scope_allowed(&self, scope: StreamScope) -> Result<(), Refusal> {
        match scope {
            StreamScope::Window if self.window_input => Ok(()),
            StreamScope::Window => Err(Refusal::InputBarred),
            StreamScope::Desktop if self.desktop_input => Ok(()),
            StreamScope::Desktop => Err(Refusal::DesktopInputNotGranted),
        }
    }

    /// Judges `event`. `scope_of` gives the scope of a window this session
    /// streams (`None`: not streamed); `focus` is the session's input
    /// focus so far.
    pub fn check(
        &self,
        event: &InputEvent,
        focus: Option<WindowId>,
        scope_of: impl Fn(WindowId) -> Option<StreamScope>,
    ) -> Verdict {
        let target = match named_window(event) {
            Some(window) => window,
            None => match focus {
                Some(window) => window,
                None => return Verdict::Drop(Refusal::NoFocus),
            },
        };
        let named = named_window(event).is_some();
        let Some(scope) = scope_of(target) else {
            let refusal = if named {
                Refusal::NotStreamed
            } else {
                Refusal::NoFocus
            };
            return Verdict::Drop(refusal);
        };
        match self.scope_allowed(scope) {
            Ok(()) => Verdict::Deliver { focus: target },
            Err(refusal) => Verdict::Drop(refusal),
        }
    }

    /// Whether the clipboard may be shared into the host while the session
    /// streams something of `scope`. A clipboard write reaches whatever
    /// reads the host's clipboard, so it follows the same grants as input.
    pub fn clipboard_allowed(&self, scope: StreamScope) -> bool {
        self.scope_allowed(scope).is_ok()
    }
}

fn named_window(event: &InputEvent) -> Option<WindowId> {
    match event {
        InputEvent::PointerMove { window, .. }
        | InputEvent::PointerButton { window, .. }
        | InputEvent::PointerScroll { window, .. }
        | InputEvent::Touch { window, .. } => Some(*window),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windowcast_accounts::{Policy, Rule};
    use windowcast_protocol::{GamepadState, PointerButton};

    const WINDOW: WindowId = WindowId(1);
    const DESKTOP: WindowId = WindowId(2);
    const STRANGER: WindowId = WindowId(3);

    fn scopes(window: WindowId) -> Option<StreamScope> {
        match window {
            WINDOW => Some(StreamScope::Window),
            DESKTOP => Some(StreamScope::Desktop),
            _ => None,
        }
    }

    fn gate(rule: Rule) -> InputGate {
        let policy = Policy {
            rules: vec![Rule {
                who: vec!["*".into()],
                ..rule
            }],
        };
        InputGate::new(&policy.decide(None, "host"))
    }

    fn click(window: WindowId) -> InputEvent {
        InputEvent::PointerButton {
            window,
            button: PointerButton::Left,
            pressed: true,
        }
    }

    fn key() -> InputEvent {
        InputEvent::Key {
            keycode: 30,
            pressed: true,
        }
    }

    #[test]
    fn windows_take_input_by_default_and_desktops_do_not() {
        let gate = InputGate::new(&Policy::default().decide(None, "host"));
        assert_eq!(
            gate.check(&click(WINDOW), None, scopes),
            Verdict::Deliver { focus: WINDOW }
        );
        // Even with the desktop streamed, no grant means no input to it.
        assert_eq!(
            gate.check(&click(DESKTOP), None, scopes),
            Verdict::Drop(Refusal::DesktopInputNotGranted)
        );
    }

    #[test]
    fn a_desktop_needs_its_own_grant() {
        let granted = gate(Rule {
            desktop: Some(true),
            desktop_input: Some(true),
            ..Rule::default()
        });
        assert_eq!(
            granted.check(&click(DESKTOP), None, scopes),
            Verdict::Deliver { focus: DESKTOP }
        );
        // View-only desktop: shown, not driven.
        let view = gate(Rule {
            desktop: Some(true),
            ..Rule::default()
        });
        assert_eq!(
            view.check(&click(DESKTOP), None, scopes),
            Verdict::Drop(Refusal::DesktopInputNotGranted)
        );
        // Window input is untouched by the desktop being view-only.
        assert_eq!(
            view.check(&click(WINDOW), None, scopes),
            Verdict::Deliver { focus: WINDOW }
        );
    }

    #[test]
    fn barring_input_bars_both_kinds() {
        let barred = gate(Rule {
            desktop: Some(true),
            desktop_input: Some(true),
            input: Some(false),
            ..Rule::default()
        });
        assert_eq!(
            barred.check(&click(WINDOW), None, scopes),
            Verdict::Drop(Refusal::InputBarred)
        );
        assert_eq!(
            barred.check(&click(DESKTOP), None, scopes),
            Verdict::Drop(Refusal::DesktopInputNotGranted)
        );
        assert!(!barred.clipboard_allowed(StreamScope::Window));
        assert!(!barred.clipboard_allowed(StreamScope::Desktop));
    }

    #[test]
    fn a_window_the_session_does_not_stream_is_unreachable() {
        let gate = InputGate::new(&Policy::default().decide(None, "host"));
        assert_eq!(
            gate.check(&click(STRANGER), Some(WINDOW), scopes),
            Verdict::Drop(Refusal::NotStreamed)
        );
    }

    #[test]
    fn keys_text_and_gamepads_follow_the_focus() {
        let granted = gate(Rule {
            desktop: Some(true),
            desktop_input: Some(true),
            ..Rule::default()
        });
        let pad = InputEvent::Gamepad {
            pad: 0,
            state: GamepadState::default(),
        };
        let text = InputEvent::Text { text: "x".into() };
        for event in [key(), pad.clone(), text.clone()] {
            assert_eq!(
                granted.check(&event, None, scopes),
                Verdict::Drop(Refusal::NoFocus)
            );
            // A focus that is no longer streamed reaches nothing.
            assert_eq!(
                granted.check(&event, Some(STRANGER), scopes),
                Verdict::Drop(Refusal::NoFocus)
            );
            assert_eq!(
                granted.check(&event, Some(DESKTOP), scopes),
                Verdict::Deliver { focus: DESKTOP }
            );
        }
        // Focus on a desktop the session may only view: keys do not pass.
        let view = gate(Rule {
            desktop: Some(true),
            ..Rule::default()
        });
        assert_eq!(
            view.check(&key(), Some(DESKTOP), scopes),
            Verdict::Drop(Refusal::DesktopInputNotGranted)
        );
        assert_eq!(
            view.check(&pad, Some(DESKTOP), scopes),
            Verdict::Drop(Refusal::DesktopInputNotGranted)
        );
    }

    #[test]
    fn an_event_judges_by_the_window_it_names_not_the_focus() {
        // Focus is a desktop the session may drive; an event naming a
        // stranger still drops, and one naming a view-only desktop too.
        let view = gate(Rule {
            desktop: Some(true),
            ..Rule::default()
        });
        assert_eq!(
            view.check(&click(DESKTOP), Some(WINDOW), scopes),
            Verdict::Drop(Refusal::DesktopInputNotGranted)
        );
    }
}
