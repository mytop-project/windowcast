//! The agent's `WindowSource`: the Mac's shareable windows, and per
//! streamed window a ScreenCaptureKit capture encoded with host-core's
//! software H.264 path. Which client may see, drive or hear what is
//! host-core's decision (pairing, per-peer grants); this source only
//! answers for what the Mac lets it capture.

use std::sync::atomic::{AtomicBool, Ordering};

use windowcast_host::video::EncodedPictures;
use windowcast_host::{audio::AudioSource, FrameSource, PictureSource, WindowSource};
use windowcast_protocol::{VideoCodec, WindowId, WindowInfo};

use crate::audio::AppSound;
use crate::capture::WindowCapture;
use crate::listing;
use crate::sck;

/// Agent options, from the command line or a host application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Frames a second captured (host-core's software encoder sends at
    /// most 30).
    pub fps: u32,
    /// Capture each window's application sound beside its picture.
    pub sound: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            fps: 30,
            sound: true,
        }
    }
}

pub struct MacSource {
    options: Options,
    /// Whether the missing permission was already reported.
    told: AtomicBool,
}

impl MacSource {
    /// A source for this Mac. Connects to the window server; does not
    /// ask for the Screen Recording permission (see
    /// [`sck::request_permission`]).
    pub fn new(options: Options) -> Self {
        sck::connect_window_server();
        MacSource {
            options,
            told: AtomicBool::new(false),
        }
    }

    /// Whether capture is allowed now, reporting once when it is not.
    fn permitted(&self) -> bool {
        let permitted = sck::permitted();
        if !permitted && !self.told.swap(true, Ordering::Relaxed) {
            eprintln!("{}", sck::NOT_PERMITTED);
        } else if permitted {
            self.told.store(false, Ordering::Relaxed);
        }
        permitted
    }

    fn capture(&self, window: WindowId) -> Result<WindowCapture, String> {
        if !self.permitted() {
            return Err(sck::NOT_PERMITTED.into());
        }
        let id = listing::cg_window_id(window).ok_or("no such window")?;
        WindowCapture::open(id, self.options.fps)
    }
}

impl WindowSource for MacSource {
    fn list_windows(&self) -> Vec<WindowInfo> {
        if !self.permitted() {
            return Vec::new();
        }
        let content = match sck::shareable() {
            Ok(content) => content,
            Err(e) => {
                eprintln!("listing windows failed: {e}");
                return Vec::new();
            }
        };
        let own = std::process::id() as i32;
        // SAFETY: property reads on a live shareable-content snapshot.
        let windows = unsafe { content.windows() }.to_vec();
        windows
            .iter()
            .filter_map(|window| {
                let candidate = sck::candidate(window);
                listing::listable(&candidate, own).then(|| {
                    let scale = sck::pixel_scale(&sck::window_filter(window));
                    listing::info(&candidate, scale)
                })
            })
            .collect()
    }

    fn encoders(&self) -> Vec<VideoCodec> {
        vec![VideoCodec::H264]
    }

    fn open(&self, window: WindowId, _codec: VideoCodec) -> Result<Box<dyn FrameSource>, String> {
        let capture = self.capture(window)?;
        Ok(Box::new(EncodedPictures::new(Box::new(capture))))
    }

    fn open_pictures(&self, window: WindowId) -> Option<Result<Box<dyn PictureSource>, String>> {
        Some(
            self.capture(window)
                .map(|capture| Box::new(capture) as Box<dyn PictureSource>),
        )
    }

    fn open_audio(&self, window: WindowId) -> Option<Result<Box<dyn AudioSource>, String>> {
        if !self.options.sound {
            return None;
        }
        if !self.permitted() {
            return Some(Err(sck::NOT_PERMITTED.into()));
        }
        let id = listing::cg_window_id(window)?;
        let found = sck::shareable()
            .and_then(|content| sck::find_window(&content, id).ok_or("the window is gone".into()));
        Some(
            found
                .and_then(|window| AppSound::open(&window))
                .map(|sound| Box::new(sound) as Box<dyn AudioSource>),
        )
    }

    /// No input yet: the Mac host only shows windows. Saying so keeps
    /// host-core from offering control it cannot deliver.
    fn accepts_remote_input(&self) -> bool {
        false
    }
}
