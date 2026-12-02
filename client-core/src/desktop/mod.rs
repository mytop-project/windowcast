//! Open a live desktop independently of the transport used to reach it.

pub mod rdp;
mod selection;

use std::net::IpAddr;
use std::path::Path;

use windowcast_gamestream::desktop::{Desktop, PreparedDesktop};
use windowcast_gamestream::input::Input;
use windowcast_protocol::{PointerButton, VideoCodec};

use selection::{select, Candidate};
pub use selection::{Backend, Preference, Requirements};

pub struct Picture {
    pub size: [usize; 2],
    pub rgb: Vec<u8>,
}

pub enum DesktopInput {
    PointerTo {
        x: f32,
        y: f32,
    },
    Button {
        button: PointerButton,
        pressed: bool,
    },
    Scroll {
        dx: f32,
        dy: f32,
    },
    Key {
        keycode: u32,
        pressed: bool,
    },
}

pub struct Selection {
    pub backend: Backend,
    pub codec: VideoCodec,
    pub reason: &'static str,
}

/// Owns the same verified target across backend requests and reconnects.
pub struct DesktopSession {
    target: Box<dyn PreparedAdapter>,
    active: Option<Box<dyn ActiveAdapter>>,
    required: Requirements,
    selection: Selection,
}

impl DesktopSession {
    pub fn open(
        data: &Path,
        address: IpAddr,
        preference: Preference,
        required: Requirements,
        allow_pairing: bool,
        show_pin: impl FnOnce(&str),
    ) -> Result<Self, String> {
        check_preference(preference)?;
        if required.audio && !PreparedDesktop::audio_available() {
            return Err("Requested audio is unavailable. Install PipeWire playback support or explicitly open without audio.".into());
        }
        let target = PreparedDesktop::verify(data, address, allow_pairing, show_pin)
            .map_err(|error| format!("GameStream cannot open Desktop: {error}"))?;
        Self::start(Box::new(target), preference, required)
    }

    fn start(
        target: Box<dyn PreparedAdapter>,
        preference: Preference,
        required: Requirements,
    ) -> Result<Self, String> {
        let selection = Self::choose(&*target, preference, required)?;
        let active = Some(target.open(required)?);
        Ok(Self {
            target,
            active,
            required,
            selection,
        })
    }

    fn choose(
        target: &dyn PreparedAdapter,
        preference: Preference,
        required: Requirements,
    ) -> Result<Selection, String> {
        check_preference(preference)?;
        let backend = select(preference, required, &[target.capabilities()])?;
        let reason = match preference {
            Preference::Auto => {
                "The pinned endpoint advertises Desktop and matches the requested viewer capabilities."
            }
            Preference::Force(_) => "Manually selected and verified against the endpoint.",
        };
        Ok(Selection {
            backend,
            codec: target.codec(),
            reason,
        })
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    pub fn requirements(&self) -> Requirements {
        self.required
    }

    /// Preflight before detaching. A refused override keeps the old session.
    /// The prepared target retains its pinned identity and requested features.
    pub fn switch(&mut self, preference: Preference) -> Result<(), String> {
        let selection = Self::choose(&*self.target, preference, self.required)?;
        self.target.reverify()?;
        self.disconnect();
        self.active = Some(self.target.open(self.required)?);
        self.selection = selection;
        Ok(())
    }

    pub fn next_picture(&mut self) -> Result<Option<Picture>, String> {
        let Some(active) = &mut self.active else {
            return Ok(None);
        };
        active.next_picture()
    }

    pub fn input(&mut self, event: DesktopInput) {
        if self.required.input {
            if let Some(active) = &mut self.active {
                active.input(event);
            }
        }
    }

    pub fn set_muted(&self, muted: bool) {
        if let Some(active) = &self.active {
            active.set_muted(muted);
        }
    }

    pub fn audio_error(&self) -> Option<String> {
        self.active.as_ref().and_then(|active| active.audio_error())
    }

    pub fn ended(&self) -> bool {
        self.active.as_ref().is_none_or(|active| active.ended())
    }

    pub fn release_input(&mut self) {
        if let Some(active) = &mut self.active {
            active.release_input();
        }
    }

    pub fn disconnect(&mut self) {
        if let Some(mut active) = self.active.take() {
            active.release_input();
        }
    }
}

impl Drop for DesktopSession {
    fn drop(&mut self) {
        self.disconnect();
    }
}

fn check_preference(preference: Preference) -> Result<(), String> {
    if let Preference::Force(backend) = preference {
        if let Some(reason) = backend.unavailable_reason() {
            return Err(reason.into());
        }
    }
    Ok(())
}

trait PreparedAdapter: Send {
    fn capabilities(&self) -> Candidate;
    fn codec(&self) -> VideoCodec;
    /// Recheck the pinned endpoint without enrolling or authenticating a new identity.
    fn reverify(&self) -> Result<(), String>;
    fn open(&self, required: Requirements) -> Result<Box<dyn ActiveAdapter>, String>;
}

trait ActiveAdapter: Send {
    fn next_picture(&mut self) -> Result<Option<Picture>, String>;
    fn input(&mut self, event: DesktopInput);
    fn set_muted(&self, muted: bool);
    fn audio_error(&self) -> Option<String>;
    fn ended(&self) -> bool;
    fn release_input(&mut self);
}

impl PreparedAdapter for PreparedDesktop {
    fn capabilities(&self) -> Candidate {
        Candidate {
            backend: Backend::GameStream,
            verified: true,
            reachable: true,
            desktop_video: true,
            audio: PreparedDesktop::audio_available(),
            input: true,
        }
    }

    fn codec(&self) -> VideoCodec {
        VideoCodec::H264
    }

    fn reverify(&self) -> Result<(), String> {
        self.verify_video()
    }

    fn open(&self, required: Requirements) -> Result<Box<dyn ActiveAdapter>, String> {
        PreparedDesktop::open(self, required.audio)
            .map(|active| Box::new(active) as Box<dyn ActiveAdapter>)
    }
}

impl ActiveAdapter for Desktop {
    fn next_picture(&mut self) -> Result<Option<Picture>, String> {
        Desktop::next_picture(self)
            .map(|picture| {
                picture.map(|picture| Picture {
                    size: picture.size,
                    rgb: picture.rgb,
                })
            })
            .map_err(|error| error.to_string())
    }

    fn input(&mut self, event: DesktopInput) {
        let event = match event {
            DesktopInput::PointerTo { x, y } => Input::PointerTo { x, y },
            DesktopInput::Button { button, pressed } => Input::Button { button, pressed },
            DesktopInput::Scroll { dx, dy } => Input::Scroll { dx, dy },
            DesktopInput::Key { keycode, pressed } => Input::Key { keycode, pressed },
        };
        Desktop::input(self, &event);
    }

    fn set_muted(&self, muted: bool) {
        Desktop::set_muted(self, muted);
    }

    fn audio_error(&self) -> Option<String> {
        Desktop::audio_error(self)
    }

    fn ended(&self) -> bool {
        Desktop::ended(self)
    }

    fn release_input(&mut self) {
        Desktop::release_input(self);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Default)]
    struct Events {
        trust_error: bool,
        actions: Vec<&'static str>,
    }

    struct Fixture(Arc<Mutex<Events>>);

    impl PreparedAdapter for Fixture {
        fn capabilities(&self) -> Candidate {
            Candidate {
                backend: Backend::GameStream,
                verified: true,
                reachable: true,
                desktop_video: true,
                audio: false,
                input: true,
            }
        }

        fn codec(&self) -> VideoCodec {
            VideoCodec::H264
        }

        fn reverify(&self) -> Result<(), String> {
            let mut events = self.0.lock().unwrap();
            events.actions.push("verify pin");
            if events.trust_error {
                return Err("certificate pin changed".into());
            }
            Ok(())
        }

        fn open(&self, required: Requirements) -> Result<Box<dyn ActiveAdapter>, String> {
            assert!(!required.audio);
            self.0.lock().unwrap().actions.push("open");
            Ok(Box::new(Fixture(Arc::clone(&self.0))))
        }
    }

    impl ActiveAdapter for Fixture {
        fn next_picture(&mut self) -> Result<Option<Picture>, String> {
            Ok(Some(Picture {
                size: [1, 1],
                rgb: vec![1, 2, 3],
            }))
        }

        fn input(&mut self, _: DesktopInput) {
            self.0.lock().unwrap().actions.push("input");
        }

        fn set_muted(&self, _: bool) {}

        fn audio_error(&self) -> Option<String> {
            None
        }

        fn ended(&self) -> bool {
            false
        }

        fn release_input(&mut self) {
            self.0.lock().unwrap().actions.push("release input");
        }
    }

    #[test]
    fn live_session_refuses_an_adapter_for_a_different_target_before_detaching() {
        let events = Arc::new(Mutex::new(Events::default()));
        let mut session = DesktopSession::start(
            Box::new(Fixture(Arc::clone(&events))),
            Preference::Auto,
            Requirements {
                audio: false,
                input: true,
            },
        )
        .unwrap();
        let error = session.switch(Preference::Force(Backend::Rdp)).unwrap_err();
        assert!(error.contains("separate remote login"));
        assert_eq!(events.lock().unwrap().actions, ["open"]);
        assert!(!session.ended());
    }

    #[test]
    fn reconnect_checks_the_existing_pin_before_releasing_input_and_opening() {
        let events = Arc::new(Mutex::new(Events::default()));
        let mut session = DesktopSession::start(
            Box::new(Fixture(Arc::clone(&events))),
            Preference::Auto,
            Requirements {
                audio: false,
                input: false,
            },
        )
        .unwrap();
        session.input(DesktopInput::Key {
            keycode: 30,
            pressed: true,
        });
        events.lock().unwrap().trust_error = true;
        assert_eq!(
            session.switch(Preference::Auto).unwrap_err(),
            "certificate pin changed"
        );
        assert!(!session.ended());
        assert_eq!(events.lock().unwrap().actions, ["open", "verify pin"]);

        events.lock().unwrap().trust_error = false;
        session.switch(Preference::Auto).unwrap();
        assert_eq!(
            events.lock().unwrap().actions,
            ["open", "verify pin", "verify pin", "release input", "open"]
        );
        assert!(!session.requirements().input);
        assert_eq!(session.next_picture().unwrap().unwrap().rgb, [1, 2, 3]);
    }

    #[test]
    fn required_audio_refuses_a_video_only_adapter_before_opening() {
        let events = Arc::new(Mutex::new(Events::default()));
        let session = DesktopSession::start(
            Box::new(Fixture(Arc::clone(&events))),
            Preference::Auto,
            Requirements::default(),
        );
        assert!(matches!(session, Err(error) if error.contains("audio")));
        assert!(events.lock().unwrap().actions.is_empty());
    }
}
