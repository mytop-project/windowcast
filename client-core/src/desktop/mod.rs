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

/// The selected adapter's picture format, independent of its transport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PictureFormat {
    Encoded(VideoCodec),
    Framebuffer,
}

pub struct Selection {
    pub backend: Backend,
    pub picture_format: PictureFormat,
    pub reason: &'static str,
}

/// Owns the same verified target across backend requests and reconnects.
pub struct DesktopSession {
    targets: Vec<Box<dyn PreparedAdapter>>,
    active: Option<Box<dyn ActiveAdapter>>,
    required: Requirements,
    input_enabled: bool,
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
        Self::open_host(
            data,
            &address.to_string(),
            preference,
            required,
            allow_pairing,
            show_pin,
        )
    }

    pub fn open_host(
        data: &Path,
        address: &str,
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
        Self::start(vec![Box::new(target)], preference, required)
    }

    fn start(
        targets: Vec<Box<dyn PreparedAdapter>>,
        preference: Preference,
        required: Requirements,
    ) -> Result<Self, String> {
        let (index, selection) = Self::choose(&targets, preference, required)?;
        let active = Some(targets[index].prepare_open(required)?()?);
        Ok(Self {
            targets,
            active,
            required,
            input_enabled: false,
            selection,
        })
    }

    fn choose(
        targets: &[Box<dyn PreparedAdapter>],
        preference: Preference,
        required: Requirements,
    ) -> Result<(usize, Selection), String> {
        let candidates: Vec<_> = targets.iter().map(|target| target.capabilities()).collect();
        if let Preference::Force(backend) = preference {
            if !candidates
                .iter()
                .any(|candidate| candidate.backend == backend)
            {
                check_preference(preference)?;
            }
        }
        let backend = select(preference, required, &candidates)?;
        let index = candidates
            .iter()
            .position(|candidate| candidate.backend == backend)
            .expect("selected registered adapter");
        let reason = match preference {
            Preference::Auto => {
                "The pinned endpoint advertises Desktop and matches the requested viewer capabilities."
            }
            Preference::Force(_) => "Manually selected and verified against the endpoint.",
        };
        Ok((
            index,
            Selection {
                backend,
                picture_format: targets[index].picture_format(),
                reason,
            },
        ))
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
        let (index, selection) = Self::choose(&self.targets, preference, self.required)?;
        let target = &mut self.targets[index];
        target.reverify()?;
        let open = target.prepare_open(self.required)?;
        let previous = self.selection.backend;
        let restore = selection.backend != previous && !self.ended();
        self.disconnect();
        match open() {
            Ok(active) => {
                self.active = Some(active);
                self.selection = selection;
                Ok(())
            }
            Err(error) if restore => {
                let message = match self.restore_backend(previous) {
                    Ok(()) => format!(
                        "{} could not open: {error}. Reconnected using {previous}.",
                        selection.backend
                    ),
                    Err(restore_error) => format!(
                        "{} could not open: {error}. Could not restore {previous}: {restore_error}",
                        selection.backend
                    ),
                };
                Err(message)
            }
            Err(error) => Err(error),
        }
    }

    fn restore_backend(&mut self, backend: Backend) -> Result<(), String> {
        let (index, selection) =
            Self::choose(&self.targets, Preference::Force(backend), self.required)?;
        let target = &mut self.targets[index];
        target.reverify()?;
        self.active = Some(target.prepare_open(self.required)?()?);
        self.selection = selection;
        Ok(())
    }

    pub fn next_picture(&mut self) -> Result<Option<Picture>, String> {
        let Some(active) = &mut self.active else {
            return Ok(None);
        };
        active.next_picture()
    }

    /// Enables local input forwarding for this live session. A reconnect
    /// always starts with forwarding disabled.
    pub fn enable_input(&mut self) -> bool {
        self.input_enabled = self.required.input && !self.ended();
        self.input_enabled
    }

    pub fn input(&mut self, event: DesktopInput) {
        if self.input_enabled {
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

    pub fn audio_received(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.audio_received())
    }

    pub fn audio_error(&mut self) -> Option<String> {
        self.active.as_mut().and_then(|active| active.audio_error())
    }

    pub fn ended(&self) -> bool {
        self.active.as_ref().is_none_or(|active| active.ended())
    }

    pub fn release_input(&mut self) {
        self.input_enabled = false;
        if let Some(active) = &mut self.active {
            active.release_input();
        }
    }

    pub fn disconnect(&mut self) {
        self.release_input();
        self.active.take();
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

type PendingOpen = Box<dyn FnOnce() -> Result<Box<dyn ActiveAdapter>, String> + Send>;

trait PreparedAdapter: Send {
    fn capabilities(&self) -> Candidate;
    fn picture_format(&self) -> PictureFormat;
    /// Recheck the pinned endpoint without enrolling or authenticating a new identity.
    fn reverify(&mut self) -> Result<(), String>;
    fn prepare_open(&self, required: Requirements) -> Result<PendingOpen, String>;
}

trait ActiveAdapter: Send {
    fn next_picture(&mut self) -> Result<Option<Picture>, String>;
    fn input(&mut self, event: DesktopInput);
    fn set_muted(&self, muted: bool);
    fn audio_error(&mut self) -> Option<String>;
    fn audio_received(&self) -> bool;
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

    fn picture_format(&self) -> PictureFormat {
        PictureFormat::Encoded(VideoCodec::H264)
    }

    fn reverify(&mut self) -> Result<(), String> {
        self.verify_target()
    }

    fn prepare_open(&self, required: Requirements) -> Result<PendingOpen, String> {
        let open = PreparedDesktop::prepare_open(self, required.audio)?;
        Ok(Box::new(move || {
            Ok(Box::new(open()?) as Box<dyn ActiveAdapter>)
        }))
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

    fn audio_received(&self) -> bool {
        Desktop::audio_received(self)
    }

    fn audio_error(&mut self) -> Option<String> {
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
        preflight_error: bool,
        open_error: bool,
        actions: Vec<&'static str>,
    }

    struct Fixture(Arc<Mutex<Events>>, Backend);

    impl PreparedAdapter for Fixture {
        fn capabilities(&self) -> Candidate {
            Candidate {
                backend: self.1,
                verified: true,
                reachable: true,
                desktop_video: true,
                audio: false,
                input: true,
            }
        }

        fn picture_format(&self) -> PictureFormat {
            if self.1 == Backend::Vnc {
                PictureFormat::Framebuffer
            } else {
                PictureFormat::Encoded(VideoCodec::H264)
            }
        }

        fn reverify(&mut self) -> Result<(), String> {
            let mut events = self.0.lock().unwrap();
            events.actions.push("verify pin");
            if events.trust_error {
                return Err("certificate pin changed".into());
            }
            Ok(())
        }

        fn prepare_open(&self, required: Requirements) -> Result<PendingOpen, String> {
            assert!(!required.audio);
            if self.0.lock().unwrap().preflight_error {
                return Err("playback setup failed".into());
            }
            let events = Arc::clone(&self.0);
            let backend = self.1;
            Ok(Box::new(move || {
                {
                    let mut state = events.lock().unwrap();
                    state.actions.push("open");
                    if state.open_error {
                        return Err("stream setup failed".into());
                    }
                }
                Ok(Box::new(Fixture(events, backend)) as Box<dyn ActiveAdapter>)
            }))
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

        fn audio_received(&self) -> bool {
            false
        }

        fn audio_error(&mut self) -> Option<String> {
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
            vec![Box::new(Fixture(Arc::clone(&events), Backend::GameStream))],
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
    fn control_requires_opt_in_again_after_reconnecting() {
        let events = Arc::new(Mutex::new(Events::default()));
        let mut session = DesktopSession::start(
            vec![Box::new(Fixture(Arc::clone(&events), Backend::GameStream))],
            Preference::Auto,
            Requirements {
                audio: false,
                input: true,
            },
        )
        .unwrap();
        let key = DesktopInput::Key {
            keycode: 30,
            pressed: true,
        };
        session.input(key);
        assert!(session.enable_input());
        session.input(DesktopInput::Key {
            keycode: 30,
            pressed: true,
        });
        session.switch(Preference::Auto).unwrap();
        session.input(DesktopInput::Key {
            keycode: 30,
            pressed: true,
        });
        assert_eq!(
            events.lock().unwrap().actions,
            ["open", "input", "verify pin", "release input", "open"]
        );
    }

    #[test]
    fn reconnect_checks_the_existing_pin_before_releasing_input_and_opening() {
        let events = Arc::new(Mutex::new(Events::default()));
        let mut session = DesktopSession::start(
            vec![Box::new(Fixture(Arc::clone(&events), Backend::GameStream))],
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
    fn switching_preflights_the_new_adapter_before_detaching() {
        let direct = Arc::new(Mutex::new(Events::default()));
        let gamestream = Arc::new(Mutex::new(Events::default()));
        let mut session = DesktopSession::start(
            vec![
                Box::new(Fixture(Arc::clone(&gamestream), Backend::GameStream)),
                Box::new(Fixture(Arc::clone(&direct), Backend::Direct)),
            ],
            Preference::Auto,
            Requirements {
                audio: false,
                input: true,
            },
        )
        .unwrap();
        assert_eq!(session.selection().backend, Backend::Direct);
        assert!(session.enable_input());
        gamestream.lock().unwrap().preflight_error = true;
        assert_eq!(
            session
                .switch(Preference::Force(Backend::GameStream))
                .unwrap_err(),
            "playback setup failed"
        );
        session.input(DesktopInput::Key {
            keycode: 30,
            pressed: true,
        });
        assert_eq!(direct.lock().unwrap().actions, ["open", "input"]);
        assert_eq!(session.selection().backend, Backend::Direct);

        gamestream.lock().unwrap().preflight_error = false;
        session
            .switch(Preference::Force(Backend::GameStream))
            .unwrap();
        assert_eq!(session.selection().backend, Backend::GameStream);
        session.input(DesktopInput::Key {
            keycode: 30,
            pressed: true,
        });
        assert_eq!(
            direct.lock().unwrap().actions,
            ["open", "input", "release input"]
        );
        assert_eq!(
            gamestream.lock().unwrap().actions,
            ["verify pin", "verify pin", "open"]
        );
    }

    #[test]
    fn failed_replacement_restores_only_the_original_pinned_backend() {
        let original = Arc::new(Mutex::new(Events::default()));
        let replacement = Arc::new(Mutex::new(Events {
            open_error: true,
            ..Events::default()
        }));
        let mut session = DesktopSession::start(
            vec![
                Box::new(Fixture(Arc::clone(&original), Backend::GameStream)),
                Box::new(Fixture(Arc::clone(&replacement), Backend::Vnc)),
            ],
            Preference::Auto,
            Requirements {
                audio: false,
                input: true,
            },
        )
        .unwrap();
        assert!(session.enable_input());
        let key = || DesktopInput::Key {
            keycode: 30,
            pressed: true,
        };
        session.input(key());
        let error = session.switch(Preference::Force(Backend::Vnc)).unwrap_err();
        assert!(error.contains("Reconnected using GameStream"));
        assert_eq!(session.selection().backend, Backend::GameStream);
        assert!(!session.ended());
        session.input(key());
        assert_eq!(
            original.lock().unwrap().actions,
            ["open", "input", "release input", "verify pin", "open"]
        );

        original.lock().unwrap().trust_error = true;
        let error = session.switch(Preference::Force(Backend::Vnc)).unwrap_err();
        assert!(error.contains("certificate pin changed"));
        assert!(session.ended());
    }

    #[test]
    fn framebuffer_switch_reports_the_new_picture_format() {
        let events = Arc::new(Mutex::new(Events::default()));
        let mut session = DesktopSession::start(
            vec![
                Box::new(Fixture(Arc::clone(&events), Backend::GameStream)),
                Box::new(Fixture(events, Backend::Vnc)),
            ],
            Preference::Auto,
            Requirements {
                audio: false,
                input: false,
            },
        )
        .unwrap();
        assert_eq!(
            session.selection().picture_format,
            PictureFormat::Encoded(VideoCodec::H264)
        );
        session.switch(Preference::Force(Backend::Vnc)).unwrap();
        assert_eq!(
            session.selection().picture_format,
            PictureFormat::Framebuffer
        );
        assert!(!session.enable_input());
    }

    #[test]
    fn required_audio_refuses_a_video_only_adapter_before_opening() {
        let events = Arc::new(Mutex::new(Events::default()));
        let session = DesktopSession::start(
            vec![Box::new(Fixture(Arc::clone(&events), Backend::GameStream))],
            Preference::Auto,
            Requirements::default(),
        );
        assert!(matches!(session, Err(error) if error.contains("audio")));
        assert!(events.lock().unwrap().actions.is_empty());
    }
}
