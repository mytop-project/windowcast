//! The life of one portal ScreenCast session, as a state machine with no
//! D-Bus in it, so the order of calls and the meaning of every answer are
//! tested without a compositor.
//!
//! The portal's order is fixed: `CreateSession`, `SelectSources`, `Start`
//! (this is where KDE shows its dialog unless a restore token covers it),
//! then PipeWire streams until the session closes. Each portal request
//! answers with a response code: 0 success, 1 the user cancelled, 2 anything
//! else.

use super::CaptureError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    Idle,
    Created,
    Selected,
    /// `Start` is out; KDE's dialog may be on screen.
    Starting,
    Streaming,
    Closed(Closed),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closed {
    /// The user dismissed or refused the dialog.
    Cancelled,
    /// The portal gave an error.
    Error(String),
    /// The session ended after it had streamed: the user stopped sharing in
    /// KDE, or the monitor went away.
    Revoked,
    /// The host stopped it.
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// `CreateSession` answered with this response code.
    Created(u32),
    /// `SelectSources` answered.
    Selected(u32),
    /// `Start` answered with its response code and how many streams it
    /// granted.
    Started(u32, usize),
    /// The portal's `Closed` signal.
    PortalClosed,
    /// The host is done.
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lifecycle {
    stage: Stage,
}

impl Default for Lifecycle {
    fn default() -> Self {
        Lifecycle { stage: Stage::Idle }
    }
}

impl Lifecycle {
    pub fn stage(&self) -> &Stage {
        &self.stage
    }

    /// Moves on one portal event. An event out of order is an error and
    /// closes the session: the portal is not being driven correctly.
    pub fn apply(&mut self, event: Event) -> Result<(), String> {
        let next = match (&self.stage, event) {
            (Stage::Closed(_), Event::Stop) => return Ok(()),
            (Stage::Closed(_), other) => {
                return Err(format!("{other:?} after the session closed"));
            }
            (_, Event::Stop) => Stage::Closed(Closed::Stopped),
            (Stage::Streaming, Event::PortalClosed) => Stage::Closed(Closed::Revoked),
            (_, Event::PortalClosed) => {
                Stage::Closed(Closed::Error("the portal closed the session early".into()))
            }
            (Stage::Idle, Event::Created(code)) => answer(code, Stage::Created),
            (Stage::Created, Event::Selected(code)) => answer(code, Stage::Selected),
            (Stage::Selected, Event::Started(0, 0)) => {
                Stage::Closed(Closed::Error("the portal granted no monitor".into()))
            }
            (Stage::Selected, Event::Started(code, _)) => answer(code, Stage::Streaming),
            (stage, event) => {
                let why = format!("{event:?} while {stage:?}");
                self.stage = Stage::Closed(Closed::Error(why.clone()));
                return Err(why);
            }
        };
        self.stage = next;
        Ok(())
    }

    /// Whether the restore token the portal returned is worth saving: only
    /// after a session actually streamed.
    pub fn token_worth_saving(&self) -> bool {
        self.stage == Stage::Streaming
    }

    /// Whether the saved restore token must be dropped: KDE no longer
    /// honours it once the user revoked the share or the portal refused it.
    pub fn token_is_stale(&self) -> bool {
        matches!(
            self.stage,
            Stage::Closed(Closed::Revoked) | Stage::Closed(Closed::Error(_))
        )
    }

    /// The reason to give the caller once the session is closed.
    pub fn error(&self) -> Option<CaptureError> {
        match &self.stage {
            Stage::Closed(Closed::Cancelled) => Some(CaptureError::Denied(
                "the screen share was not approved".into(),
            )),
            Stage::Closed(Closed::Error(why)) => Some(CaptureError::Failed(why.clone())),
            Stage::Closed(Closed::Revoked) => {
                Some(CaptureError::Ended("sharing was stopped".into()))
            }
            Stage::Closed(Closed::Stopped) => Some(CaptureError::Ended("stopped by the host".into())),
            _ => None,
        }
    }
}

fn answer(code: u32, ok: Stage) -> Stage {
    match code {
        0 => ok,
        1 => Stage::Closed(Closed::Cancelled),
        other => Stage::Closed(Closed::Error(format!("the portal answered {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn streaming() -> Lifecycle {
        let mut s = Lifecycle::default();
        s.apply(Event::Created(0)).unwrap();
        s.apply(Event::Selected(0)).unwrap();
        s.apply(Event::Started(0, 1)).unwrap();
        s
    }

    #[test]
    fn the_happy_path_streams_and_saves_its_token() {
        let s = streaming();
        assert_eq!(s.stage(), &Stage::Streaming);
        assert!(s.token_worth_saving());
        assert!(!s.token_is_stale());
        assert_eq!(s.error(), None);
    }

    #[test]
    fn a_dismissed_dialog_is_a_denial_not_an_error() {
        let mut s = Lifecycle::default();
        s.apply(Event::Created(0)).unwrap();
        s.apply(Event::Selected(0)).unwrap();
        s.apply(Event::Started(1, 0)).unwrap();
        assert_eq!(s.stage(), &Stage::Closed(Closed::Cancelled));
        assert!(matches!(s.error(), Some(CaptureError::Denied(_))));
        assert!(!s.token_worth_saving());
    }

    #[test]
    fn granting_no_monitor_fails() {
        let mut s = Lifecycle::default();
        s.apply(Event::Created(0)).unwrap();
        s.apply(Event::Selected(0)).unwrap();
        s.apply(Event::Started(0, 0)).unwrap();
        assert!(matches!(s.error(), Some(CaptureError::Failed(_))));
    }

    #[test]
    fn a_portal_error_code_closes_with_it() {
        let mut s = Lifecycle::default();
        s.apply(Event::Created(2)).unwrap();
        assert!(matches!(s.error(), Some(CaptureError::Failed(why)) if why.contains('2')));
    }

    #[test]
    fn calls_out_of_order_are_refused_and_close() {
        let mut s = Lifecycle::default();
        assert!(s.apply(Event::Started(0, 1)).is_err());
        assert!(matches!(s.stage(), Stage::Closed(Closed::Error(_))));
        assert!(s.apply(Event::Created(0)).is_err());
    }

    #[test]
    fn revoking_after_streaming_makes_the_token_stale() {
        let mut s = streaming();
        s.apply(Event::PortalClosed).unwrap();
        assert_eq!(s.stage(), &Stage::Closed(Closed::Revoked));
        assert!(s.token_is_stale());
        assert!(matches!(s.error(), Some(CaptureError::Ended(_))));
    }

    #[test]
    fn closing_before_streaming_is_an_error() {
        let mut s = Lifecycle::default();
        s.apply(Event::Created(0)).unwrap();
        s.apply(Event::PortalClosed).unwrap();
        assert!(matches!(s.stage(), Stage::Closed(Closed::Error(_))));
    }

    #[test]
    fn stopping_is_final_and_repeatable() {
        let mut s = streaming();
        s.apply(Event::Stop).unwrap();
        assert_eq!(s.stage(), &Stage::Closed(Closed::Stopped));
        assert!(!s.token_is_stale());
        s.apply(Event::Stop).unwrap();
    }
}
