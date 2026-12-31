//! The agent's `WindowSource`: the compositor's windows, per streamed
//! window a capture (`capture.rs`) plus OpenH264 on the stream's own
//! thread, and input through virtual devices (`input.rs`).

use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use windowcast_host::quality::Quality;
use windowcast_host::video::{self, Pacer};

use crate::encode::{self, Engine, Rate};
use windowcast_host::{EncodedFrame, FrameSource, WindowSource};
use windowcast_protocol::{
    BackendKind, HostState, InputEvent, PrivateSession, VideoCodec, WindowId, WindowInfo,
};

use crate::capture::Capture;
use crate::clipboard::DisplayClipboard;
use crate::control::RemoteControl;
use crate::display;
use crate::input::Injector;
use crate::private::{self, Headless};
use crate::sway::Sway;
use crate::toplevels;

/// Agent options, from the command line.
#[derive(Debug, Clone)]
pub struct Options {
    pub fps: u32,
    /// Bits per second at 1920x1080; scaled by area for other sizes.
    pub bitrate_1080p: u32,
    /// Offer clients a private session (docs/BACKENDS.md, "A private
    /// session"); off unless the host's owner turns it on.
    pub private_session: bool,
    /// Share the clipboard's text with clients that may send input
    /// (`crate::clipboard`); off unless the host's owner turns it on.
    pub clipboard: bool,
    /// The encoder: `auto` (the first GPU encoder that opens, else
    /// OpenH264), `nvenc`, `vaapi`, `amf` or `openh264` (`encode::ENCODERS`).
    pub encoder: String,
    /// Which FFmpeg the GPU encoders come from: `auto` (the system's, then
    /// the bundled one), `system`, `bundled`, or a folder with the
    /// libraries.
    pub ffmpeg: String,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            fps: 30,
            bitrate_1080p: 8_000_000,
            private_session: false,
            clipboard: false,
            encoder: "auto".into(),
            ffmpeg: "auto".into(),
        }
    }
}

#[derive(PartialEq, Eq)]
enum SourceMode {
    Full,
    WindowOnly,
    VideoOnly,
}

/// One compositor-approved window and one encoded stream. Opening the
/// stream consumes the grant. To share again, request a new socket.
pub struct GrantedWindowSource {
    window: WindowInfo,
    capture: Mutex<Option<Capture>>,
    alive: Arc<AtomicBool>,
    options: Options,
    /// Remote control, where the compositor offers it: a second grant the
    /// person at the computer gives and takes back, for this window only.
    control: Option<RemoteControl>,
}

impl GrantedWindowSource {
    pub fn from_socket(socket: UnixStream, options: Options) -> Result<Self, String> {
        let (window, capture, control) = Capture::granted_window(socket)?;
        Ok(Self {
            window,
            capture: Mutex::new(Some(capture)),
            alive: Arc::new(AtomicBool::new(true)),
            options,
            control,
        })
    }
}

impl WindowSource for GrantedWindowSource {
    /// Only while the compositor grants control, and never after the share
    /// ends. Host-core asks again on every host-state poll, so the viewer
    /// learns when control is granted or taken back.
    fn accepts_remote_input(&self) -> bool {
        self.alive.load(Ordering::Acquire)
            && self.control.as_ref().is_some_and(RemoteControl::granted)
    }

    /// Compatibility mode hands a window's input to other programs; a
    /// compositor grant is for this source alone.
    fn allows_compatibility(&self) -> bool {
        false
    }

    fn input(&self, event: &InputEvent, focus: Option<WindowId>) {
        // Host-core only passes events for streamed windows; this source
        // streams one.
        let named = match event {
            InputEvent::PointerMove { window, .. }
            | InputEvent::PointerButton { window, .. }
            | InputEvent::PointerScroll { window, .. }
            | InputEvent::Touch { window, .. } => Some(*window),
            _ => focus,
        };
        if named != Some(self.window.id) || !self.accepts_remote_input() {
            return;
        }
        if let Some(control) = &self.control {
            control.inject(event);
        }
    }

    fn list_windows(&self) -> Vec<WindowInfo> {
        let mut capture = self.capture.lock().expect("granted capture");
        if capture
            .as_mut()
            .is_some_and(|capture| !capture.grant_alive())
        {
            *capture = None;
            self.alive.store(false, Ordering::Release);
        }
        if self.alive.load(Ordering::Acquire) {
            vec![self.window.clone()]
        } else {
            Vec::new()
        }
    }

    fn encoders(&self) -> Vec<VideoCodec> {
        vec![VideoCodec::H264]
    }

    fn open(&self, window: WindowId, codec: VideoCodec) -> Result<Box<dyn FrameSource>, String> {
        if window != self.window.id || codec != VideoCodec::H264 {
            return Err("the grant does not permit that window or codec".into());
        }
        let mut capture = self.capture.lock().expect("granted capture");
        let mut capture = capture
            .take()
            .ok_or("the capture grant has already been used or revoked")?;
        if !capture.grant_alive() {
            self.alive.store(false, Ordering::Release);
            return Err("the compositor revoked the capture grant".into());
        }
        let mut stream = WindowStream::new(capture, &self.options);
        stream.grant_alive = Some(Arc::clone(&self.alive));
        Ok(Box::new(stream))
    }
}

pub struct LinuxSource {
    mode: SourceMode,
    /// Taken by each stream when it starts.
    options: RwLock<Options>,
    /// Made on first use, on the session's input thread, for the
    /// compositor of that display generation.
    injector: Mutex<Option<(u64, Result<Injector, String>)>>,
    /// The private session's headless sway, once started, and whether the
    /// agent serves it now.
    private: Mutex<(Option<Headless>, bool)>,
    clipboard: DisplayClipboard,
}

impl LinuxSource {
    pub fn new(options: Options) -> Self {
        LinuxSource {
            mode: SourceMode::Full,
            options: RwLock::new(options),
            injector: Mutex::new(None),
            private: Mutex::new((None, false)),
            clipboard: DisplayClipboard::default(),
        }
    }

    /// Creates a source that captures windows through their compositor-provided
    /// sources and never uses the desktop crop backend.
    pub fn window_only(options: Options) -> Self {
        Self {
            mode: SourceMode::WindowOnly,
            ..Self::new(options)
        }
    }

    /// Creates a per-window video source without audio, input, or remote
    /// session switching. The host still decides which windows each peer can see.
    pub fn video_only(options: Options) -> Self {
        Self {
            mode: SourceMode::VideoOnly,
            ..Self::new(options)
        }
    }

    /// Changes the frame rate and bitrate of streams started from now on.
    pub fn set_options(&self, options: Options) {
        *self.options.write().expect("options") = options;
    }

    fn options(&self) -> Options {
        self.options.read().expect("options").clone()
    }

    /// `window`'s own capture, or a whole display's (in full mode, with
    /// sway naming the displays).
    fn capture(&self, window: WindowId) -> Result<Capture, String> {
        let Some(index) = window.display_index() else {
            return Capture::window(window);
        };
        if self.mode != SourceMode::Full {
            return Err("this host does not stream whole displays".into());
        }
        let (name, _) = Sway::connect()
            .ok_or("whole displays need sway (no $SWAYSOCK)")?
            .displays()
            .map_err(|e| format!("sway: {e}"))?
            .into_iter()
            .nth(usize::from(index))
            .ok_or("no such display")?;
        Capture::output(&name)
    }
}

/// sway's displays as whole-desktop entries.
fn sway_displays() -> Vec<WindowInfo> {
    let Some(displays) = Sway::connect().and_then(|mut sway| sway.displays().ok()) else {
        return Vec::new();
    };
    let several = displays.len() > 1;
    displays
        .into_iter()
        .enumerate()
        .map(|(index, (name, rect))| WindowInfo {
            id: WindowId::display(index as u8),
            title: if several {
                format!("Display {}: {name}", index + 1)
            } else {
                "Whole desktop".into()
            },
            app_id: "display".into(),
            width: rect.width.max(0) as u32,
            height: rect.height.max(0) as u32,
            focused: false,
            content: windowcast_protocol::ContentHint::General,
            owner: None,
            kind: windowcast_protocol::WindowKind::Display,
            position: Some((rect.x, rect.y)),
        })
        .collect()
}

impl WindowSource for LinuxSource {
    fn accepts_remote_input(&self) -> bool {
        self.mode != SourceMode::VideoOnly
    }

    fn clipboard(&self) -> Option<(u64, String)> {
        let enabled = self.mode != SourceMode::VideoOnly && self.options().clipboard;
        self.clipboard.text(enabled)
    }

    fn set_clipboard(&self, text: &str) {
        let enabled = self.mode != SourceMode::VideoOnly && self.options().clipboard;
        self.clipboard.set_text(enabled, text);
    }

    fn list_windows(&self) -> Vec<WindowInfo> {
        let mut windows = toplevels::list_windows().unwrap_or_else(|e| {
            eprintln!("failed to list windows: {e}");
            Vec::new()
        });
        if self.mode == SourceMode::Full {
            windows.extend(sway_displays());
        }
        windows
    }

    fn encoders(&self) -> Vec<VideoCodec> {
        vec![VideoCodec::H264]
    }

    fn backends(&self) -> Vec<BackendKind> {
        let mut backends = vec![BackendKind::Native];
        // Desktop needs Sway geometry to cut a window out of the output.
        // Other compositors can still serve the window's own capture source.
        if self.mode == SourceMode::Full && Sway::connect().is_some() {
            backends.push(BackendKind::Desktop);
        }
        backends
    }

    fn open(&self, window: WindowId, _codec: VideoCodec) -> Result<Box<dyn FrameSource>, String> {
        let capture = self.capture(window)?;
        Ok(Box::new(WindowStream::new(capture, &self.options())))
    }

    fn open_desktop(
        &self,
        window: WindowId,
        _codec: VideoCodec,
    ) -> Result<Box<dyn FrameSource>, String> {
        if self.mode != SourceMode::Full {
            return Err("desktop crop capture is disabled for this source".into());
        }
        let capture = match window.display_index() {
            Some(_) => self.capture(window)?,
            None => Capture::desktop(window)?,
        };
        Ok(Box::new(WindowStream::new(capture, &self.options())))
    }

    fn open_audio(
        &self,
        window: WindowId,
    ) -> Option<Result<Box<dyn windowcast_host::audio::AudioSource>, String>> {
        // A whole display's sound is the desktop's: not captured yet.
        if self.mode == SourceMode::VideoOnly || window.display_index().is_some() {
            return None;
        }
        Some(crate::audio::WindowAudio::open(window).map(|audio| Box::new(audio) as _))
    }

    fn open_pictures(
        &self,
        window: WindowId,
    ) -> Option<Result<Box<dyn windowcast_host::PictureSource>, String>> {
        let fps = self.options().fps.max(1);
        Some(self.capture(window).map(|capture| {
            Box::new(WindowPictures {
                capture,
                frame_time: Pacer::interval(fps),
                pacer: Pacer::new(),
                last_sent: None,
            }) as _
        }))
    }

    fn open_display_audio(
        &self,
        window: WindowId,
    ) -> Option<Result<Box<dyn windowcast_host::audio::AudioSource>, String>> {
        if self.mode != SourceMode::Full
            || self.options().private_session
            || window.display_index().is_none()
            || !sway_displays().iter().any(|display| display.id == window)
        {
            return None;
        }
        Some(crate::audio::DesktopAudio::open().map(|audio| Box::new(audio) as _))
    }

    fn microphone(
        &self,
    ) -> Option<Result<Box<dyn windowcast_host::audio::MicrophoneSink>, String>> {
        if self.mode == SourceMode::VideoOnly {
            return None;
        }
        Some(crate::microphone::LinuxMicrophone::open().map(|mic| Box::new(mic) as _))
    }

    fn gamepads(&self) -> Option<Result<Box<dyn windowcast_host::gamepad::GamepadSink>, String>> {
        if self.mode == SourceMode::VideoOnly {
            return None;
        }
        Some(crate::gamepad::LinuxPads::open().map(|pads| Box::new(pads) as _))
    }

    fn input(&self, event: &InputEvent, focus: Option<WindowId>) {
        if self.mode == SourceMode::VideoOnly {
            return;
        }
        let mut injector = self.injector.lock().expect("injector");
        // Made again, here on the input thread, after the compositor served
        // changed (a private session started or ended).
        let generation = display::generation();
        if injector
            .as_ref()
            .is_some_and(|(made, _)| *made != generation)
        {
            *injector = None;
        }
        let (_, injector) = injector.get_or_insert_with(|| {
            (
                generation,
                Injector::new().inspect_err(|e| eprintln!("no input on this host: {e}")),
            )
        });
        if let Ok(injector) = injector {
            injector.inject(event, focus);
        }
    }

    fn host_state(&self) -> HostState {
        let mut private = self.private.lock().expect("private session");
        let (headless, on) = &mut *private;
        if *on && !headless.as_mut().is_some_and(Headless::running) {
            // Its sway stopped: back to the seat's windows.
            *on = false;
            *headless = None;
            serve(None);
        }
        HostState {
            // The seat's lock screen cannot be asked about.
            locked: false,
            remote_input_blocked: false,
            private_session: if *on {
                PrivateSession::Active
            } else if self.mode == SourceMode::VideoOnly || !self.options().private_session {
                PrivateSession::Off
            } else {
                match private::available() {
                    Ok(()) => PrivateSession::Available,
                    Err(reason) => PrivateSession::Unavailable(reason),
                }
            },
        }
    }

    fn set_private_session(
        &self,
        start: bool,
        _password: Option<&str>,
    ) -> Result<(), windowcast_host::PrivateRefusal> {
        if self.mode == SourceMode::VideoOnly {
            return Err(windowcast_host::PrivateRefusal::new(
                "This host does not offer a private session.",
            ));
        }
        let mut private = self.private.lock().expect("private session");
        let (headless, on) = &mut *private;
        if !start {
            *on = false;
            serve(None);
            return Ok(());
        }
        if !self.options().private_session {
            return Err(windowcast_host::PrivateRefusal::new(
                "This host does not offer a private session.",
            ));
        }
        if !headless.as_mut().is_some_and(Headless::running) {
            *headless = Some(Headless::start().map_err(windowcast_host::PrivateRefusal::new)?);
        }
        *on = true;
        serve(headless.as_ref().map(Headless::display));
        Ok(())
    }
}

/// A static window still gets a frame this often, so a client that just
/// joined or lost a packet is never left without a picture.
const REFRESH: Duration = Duration::from_secs(1);

/// A window's pictures as captured, for backends that encode their own
/// way: one when the window changes (and once a second regardless), never
/// faster than the frame rate.
struct WindowPictures {
    capture: Capture,
    frame_time: Duration,
    pacer: Pacer,
    last_sent: Option<Instant>,
}

impl windowcast_host::PictureSource for WindowPictures {
    fn next_picture(&mut self) -> Option<windowcast_host::Picture> {
        loop {
            self.pacer.wait();
            let changed = match self.capture.poll(self.frame_time) {
                Ok(changed) => changed,
                Err(e) => {
                    eprintln!("capture stopped: {e}");
                    return None;
                }
            };
            let due = self.last_sent.is_none_or(|sent| sent.elapsed() >= REFRESH);
            if !(changed || due) {
                continue;
            }
            let Some(picture) = self.capture.picture() else {
                continue;
            };
            self.pacer.tick(self.frame_time);
            self.last_sent = Some(Instant::now());
            return Some(copy_picture(&picture));
        }
    }
}

/// A captured picture, copied out tightly packed.
fn copy_picture(picture: &video::Bgra<'_>) -> windowcast_host::Picture {
    let row = picture.width * 4;
    let mut data = Vec::with_capacity(row * picture.height);
    for y in 0..picture.height {
        data.extend_from_slice(&picture.data[y * picture.stride..][..row]);
    }
    windowcast_host::Picture {
        width: picture.width as u32,
        height: picture.height as u32,
        stride: row,
        data,
    }
}

/// Where a stream's pictures come from: an ext-image-copy-capture
/// session (`Capture`), or KWin's screencast over PipeWire (`kde.rs`).
pub(crate) trait Grabber: Send {
    /// Waits up to `timeout` for a new picture; true when one came.
    fn poll(&mut self, timeout: Duration) -> Result<bool, String>;
    /// The latest picture, once there is one.
    fn picture(&mut self) -> Option<windowcast_host::video::Bgra<'_>>;
    // Only a grabber that can revalidate a compositor grant may attest to it.
    fn grant_alive(&mut self) -> bool {
        false
    }
}

impl Grabber for Capture {
    fn grant_alive(&mut self) -> bool {
        Capture::grant_alive(self)
    }

    fn poll(&mut self, timeout: Duration) -> Result<bool, String> {
        Capture::poll(self, timeout)
    }

    fn picture(&mut self) -> Option<windowcast_host::video::Bgra<'_>> {
        Capture::picture(self)
    }
}

pub(crate) struct WindowStream {
    capture: Box<dyn Grabber>,
    grant_alive: Option<Arc<AtomicBool>>,
    options: Options,
    encoder: Option<Engine>,
    /// What the encoder is, for the host's status.
    description: String,
    size: (usize, usize),
    pacer: Pacer,
    last_sent: Instant,
    /// What adaptive quality holds the stream to.
    quality: Quality,
    /// The bitrate and frame rate the encoder runs at now.
    rate: (u32, u32),
    /// The picture scaled down, when the quality scales it.
    scaled: Vec<u8>,
}

impl WindowStream {
    pub(crate) fn new(capture: impl Grabber + 'static, options: &Options) -> Self {
        WindowStream {
            capture: Box::new(capture),
            grant_alive: None,
            options: options.clone(),
            encoder: None,
            description: "not started".into(),
            size: (0, 0),
            pacer: Pacer::new(),
            last_sent: Instant::now(),
            quality: Quality::default(),
            rate: (0, 0),
            scaled: Vec::new(),
        }
    }
}

impl Drop for WindowStream {
    fn drop(&mut self) {
        if let Some(alive) = &self.grant_alive {
            alive.store(false, Ordering::Release);
        }
    }
}

/// The frame rate in force: the setting, or less under adaptive quality.
fn fps(options: &Options, quality: &Quality) -> u32 {
    quality
        .fps
        .map_or(options.fps, |fps| fps.min(options.fps))
        .max(1)
}

/// The bitrate for a picture of `size`: the setting scaled by area, or less
/// under adaptive quality.
fn bitrate(options: &Options, quality: &Quality, size: (usize, usize)) -> u32 {
    let area = (size.0 * size.1) as u64;
    let nominal =
        (u64::from(options.bitrate_1080p) * area / (1920 * 1080)).clamp(500_000, 50_000_000) as u32;
    quality.bitrate.map_or(nominal, |held| held.min(nominal))
}

impl FrameSource for WindowStream {
    fn describe(&self) -> String {
        self.description.clone()
    }

    fn frame_rate(&self) -> u32 {
        self.options.fps
    }

    fn set_quality(&mut self, quality: Quality) {
        self.quality = quality;
    }

    fn next_frame(&mut self, keyframe: bool) -> Option<EncodedFrame> {
        self.next_frame_until(keyframe, &AtomicBool::new(false))
    }

    fn next_frame_until(&mut self, mut keyframe: bool, stop: &AtomicBool) -> Option<EncodedFrame> {
        while !stop.load(Ordering::Relaxed) {
            let frame_time = Pacer::interval(fps(&self.options, &self.quality));
            // Never faster than the frame rate.
            self.pacer.wait();
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            let changed = match self.capture.poll(frame_time) {
                Ok(changed) => changed,
                Err(e) => {
                    eprintln!("capture stopped: {e}");
                    return None;
                }
            };
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            if !(changed || keyframe || self.last_sent.elapsed() >= REFRESH) {
                continue;
            }
            let Some(picture) = self.capture.picture() else {
                continue;
            };
            let size = video::scaled(picture.width, picture.height, self.quality.scale);
            let rate = (
                bitrate(&self.options, &self.quality, size),
                fps(&self.options, &self.quality),
            );
            let mut announce = None;
            if size != self.size || self.encoder.is_none() {
                let wanted = Rate {
                    bitrate: rate.0,
                    fps: rate.1,
                };
                match encode::open(&self.options.encoder, &self.options.ffmpeg, size, wanted) {
                    Ok((encoder, description)) => {
                        println!("streaming {}x{} with {description}", size.0, size.1);
                        self.encoder = Some(encoder);
                        self.description = description;
                    }
                    Err(e) => {
                        eprintln!("encoder: {e}");
                        return None;
                    }
                }
                self.size = size;
                self.rate = rate;
                announce = Some((size.0 as u32, size.1 as u32));
                keyframe = true;
            }
            let encoder = self.encoder.as_mut().expect("encoder");
            if rate != self.rate {
                let wanted = Rate {
                    bitrate: rate.0,
                    fps: rate.1,
                };
                match encoder.set_rate(&self.options.ffmpeg, size, wanted) {
                    Ok(reopened) => keyframe |= reopened,
                    Err(e) => {
                        eprintln!("encoder: {e}");
                        return None;
                    }
                }
                self.rate = rate;
            }
            self.pacer.tick(frame_time);
            let picture = if size == video::even(picture.width, picture.height) {
                picture
            } else {
                video::scale_bgra(&picture, size, &mut self.scaled)
            };
            let encoded = encode::encode_or_fall_back(
                encoder,
                &mut self.description,
                &self.options.encoder,
                &self.options.ffmpeg,
                Rate {
                    bitrate: rate.0,
                    fps: rate.1,
                },
                &picture,
                keyframe,
            );
            match encoded {
                Ok(Some(data)) => {
                    // Encoding may finish after the viewer disconnects or the compositor
                    // revokes a private grant. Drop that frame instead of handing it off.
                    if stop.load(Ordering::Relaxed)
                        || (self.grant_alive.is_some() && !self.capture.grant_alive())
                    {
                        return None;
                    }
                    let duration = self.last_sent.elapsed();
                    self.last_sent = Instant::now();
                    return Some(EncodedFrame {
                        data,
                        duration,
                        size: announce,
                    });
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("encoding failed: {e}");
                    return None;
                }
            }
        }
        None
    }
}

/// Serves `display` (a private session's; `None` for the seat's), and
/// starts the programs, shells and commands clients start there too.
fn serve(served: Option<display::Display>) {
    let env = match &served {
        Some(d) => vec![
            ("WAYLAND_DISPLAY".to_owned(), d.name.clone()),
            ("SWAYSOCK".to_owned(), d.sway.to_string_lossy().into_owned()),
        ],
        None => Vec::new(),
    };
    windowcast_host::command::set_launch_env(env);
    display::set(served);
}
