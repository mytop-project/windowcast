//! The host for whatever compositor the session runs: KWin's own protocols
//! under KDE Plasma ([`KdeSource`]), the ext protocols elsewhere
//! ([`LinuxSource`], wlroots compositors such as sway).

use windowcast_host::{
    audio, gamepad, CursorState, FrameSource, Handoff, PictureSource, PrivateRefusal, WindowSource,
};
use windowcast_protocol::{
    BackendKind, CursorImage, HostState, InputEvent, VideoCodec, WindowId, WindowInfo,
};

use crate::{KdeSource, LinuxSource, Options};

/// The seat's windows, through the compositor's own way of sharing them.
pub enum SeatSource {
    Kde(Box<KdeSource>),
    Ext(Box<LinuxSource>),
}

impl SeatSource {
    /// KWin's protocols when the session is KDE Plasma's and lets this
    /// program use them, the ext protocols otherwise.
    /// `WINDOWCAST_LINUX_CAPTURE=ext` or `=kde` picks one.
    pub fn new(options: Options) -> Result<Self, String> {
        let choice = std::env::var("WINDOWCAST_LINUX_CAPTURE").unwrap_or_default();
        match choice.as_str() {
            "ext" => Ok(SeatSource::Ext(Box::new(LinuxSource::new(options)))),
            "kde" => KdeSource::new(options).map(|kde| SeatSource::Kde(Box::new(kde))),
            _ => match KdeSource::new(options.clone()) {
                Ok(kde) => Ok(SeatSource::Kde(Box::new(kde))),
                Err(reason) => {
                    if is_kde() {
                        // KWin is running but turned the agent away: say
                        // why, since the ext path finds nothing there.
                        Err(format!("KDE Plasma did not let the host in: {reason}"))
                    } else {
                        Ok(SeatSource::Ext(Box::new(LinuxSource::new(options))))
                    }
                }
            },
        }
    }

    pub fn set_options(&self, options: Options) {
        match self {
            SeatSource::Kde(kde) => kde.set_options(options),
            SeatSource::Ext(ext) => ext.set_options(options),
        }
    }

    /// Which way this host captures, for the app's status line.
    pub fn compositor(&self) -> &'static str {
        match self {
            SeatSource::Kde(_) => "KDE Plasma",
            SeatSource::Ext(_) => "Wayland",
        }
    }
}

fn is_kde() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d == "KDE"))
}

macro_rules! each {
    ($self:ident, $source:ident => $body:expr) => {
        match $self {
            SeatSource::Kde($source) => $body,
            SeatSource::Ext($source) => $body,
        }
    };
}

impl WindowSource for SeatSource {
    fn list_windows(&self) -> Vec<WindowInfo> {
        each!(self, s => s.list_windows())
    }
    fn encoders(&self) -> Vec<VideoCodec> {
        each!(self, s => s.encoders())
    }
    fn backends(&self) -> Vec<BackendKind> {
        each!(self, s => s.backends())
    }
    fn open(&self, window: WindowId, codec: VideoCodec) -> Result<Box<dyn FrameSource>, String> {
        each!(self, s => s.open(window, codec))
    }
    fn open_desktop(
        &self,
        window: WindowId,
        codec: VideoCodec,
    ) -> Result<Box<dyn FrameSource>, String> {
        each!(self, s => s.open_desktop(window, codec))
    }
    fn handoff(&self, kind: BackendKind, window: WindowId) -> Option<Result<Handoff, String>> {
        each!(self, s => s.handoff(kind, window))
    }
    fn open_pictures(&self, window: WindowId) -> Option<Result<Box<dyn PictureSource>, String>> {
        each!(self, s => s.open_pictures(window))
    }
    fn open_audio(&self, window: WindowId) -> Option<Result<Box<dyn audio::AudioSource>, String>> {
        each!(self, s => s.open_audio(window))
    }
    fn open_display_audio(
        &self,
        window: WindowId,
    ) -> Option<Result<Box<dyn audio::AudioSource>, String>> {
        each!(self, s => s.open_display_audio(window))
    }
    fn microphone(&self) -> Option<Result<Box<dyn audio::MicrophoneSink>, String>> {
        each!(self, s => s.microphone())
    }
    fn input(&self, event: &InputEvent, focus: Option<WindowId>) {
        each!(self, s => s.input(event, focus))
    }
    fn accepts_remote_input(&self) -> bool {
        each!(self, s => s.accepts_remote_input())
    }
    fn allows_compatibility(&self) -> bool {
        each!(self, s => s.allows_compatibility())
    }
    fn gamepads(&self) -> Option<Result<Box<dyn gamepad::GamepadSink>, String>> {
        each!(self, s => s.gamepads())
    }
    fn clipboard(&self) -> Option<(u64, String)> {
        each!(self, s => s.clipboard())
    }
    fn cursor(&self) -> Option<CursorState> {
        each!(self, s => s.cursor())
    }
    fn cursor_image(&self, shape: u64) -> Option<CursorImage> {
        each!(self, s => s.cursor_image(shape))
    }
    fn set_clipboard(&self, text: &str) {
        each!(self, s => s.set_clipboard(text))
    }
    fn host_state(&self) -> HostState {
        each!(self, s => s.host_state())
    }
    fn set_private_session(
        &self,
        start: bool,
        password: Option<&str>,
    ) -> Result<(), PrivateRefusal> {
        each!(self, s => s.set_private_session(start, password))
    }
}
