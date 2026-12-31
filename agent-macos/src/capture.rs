//! One window's pictures through ScreenCaptureKit, as host-core's
//! [`PictureSource`]: BGRA at the window's own pixel size, paced to the
//! stream's rate, the last picture repeated once a second while the
//! window does not change (ScreenCaptureKit sends nothing then), and
//! reconfigured when the window is resized.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVPixelFormatType_32BGRA, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_screen_capture_kit::{SCStreamConfiguration, SCStreamOutputType};
use windowcast_host::video::Pacer;
use windowcast_host::{Picture, PictureSource};

use crate::listing;
use crate::sck::{self, Sink, Stream};

/// A picture is sent again after this long without a new one, so a
/// still window keeps its stream alive and a late client gets a picture.
const REPEAT: Duration = Duration::from_secs(1);
/// How often the window's size is checked.
const SIZE_CHECK: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Slot {
    latest: Option<Picture>,
    seq: u64,
    stopped: Option<String>,
}

#[derive(Default)]
struct Pictures {
    slot: Mutex<Slot>,
    arrived: Condvar,
}

impl Sink for Pictures {
    fn sample(&self, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
        if kind != SCStreamOutputType::Screen {
            return;
        }
        // Idle and blank frames carry no picture.
        let Some(picture) = picture(sample) else {
            return;
        };
        let mut slot = self.slot.lock().expect("capture slot");
        slot.latest = Some(picture);
        slot.seq += 1;
        self.arrived.notify_all();
    }

    fn stopped(&self, reason: String) {
        self.slot.lock().expect("capture slot").stopped = Some(reason);
        self.arrived.notify_all();
    }
}

/// The BGRA picture in `sample`, copied out of its pixel buffer.
fn picture(sample: &CMSampleBuffer) -> Option<Picture> {
    // SAFETY: the buffer is locked for reading while its bytes are copied,
    // and the copy stays within its rows.
    unsafe {
        let buffer = sample.image_buffer()?;
        if CVPixelBufferGetPixelFormatType(&buffer) != kCVPixelFormatType_32BGRA {
            return None;
        }
        if CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly) != 0 {
            return None;
        }
        let width = CVPixelBufferGetWidth(&buffer);
        let height = CVPixelBufferGetHeight(&buffer);
        let stride = CVPixelBufferGetBytesPerRow(&buffer);
        let base = CVPixelBufferGetBaseAddress(&buffer)
            .cast::<u8>()
            .cast_const();
        let data = (!base.is_null() && width > 0 && height > 0 && stride >= width * 4)
            .then(|| std::slice::from_raw_parts(base, stride * height).to_vec());
        CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly);
        Some(Picture {
            width: width as u32,
            height: height as u32,
            stride,
            data: data?,
        })
    }
}

/// A stream configuration for `size` pixels at `fps`.
fn configuration(size: (u32, u32), fps: u32) -> objc2::rc::Retained<SCStreamConfiguration> {
    // SAFETY: setters on a fresh configuration object.
    unsafe {
        let config = SCStreamConfiguration::new();
        config.setWidth(size.0 as usize);
        config.setHeight(size.1 as usize);
        config.setPixelFormat(kCVPixelFormatType_32BGRA);
        config.setMinimumFrameInterval(CMTime::new(1, fps.max(1) as i32));
        config.setShowsCursor(true);
        config.setQueueDepth(5);
        config.setCapturesAudio(false);
        if objc2::available!(macos = 14.0) {
            config.setIgnoreShadowsSingleWindow(true);
        }
        config
    }
}

/// A running capture of one window.
pub struct WindowCapture {
    id: u32,
    fps: u32,
    size: (u32, u32),
    pictures: Arc<Pictures>,
    stream: Option<Stream>,
    pacer: Pacer,
    seen: u64,
    last: Option<Picture>,
    last_sent: Instant,
    size_checked: Instant,
}

impl WindowCapture {
    /// Starts capturing the window with CGWindowID `id` at `fps`. Refused
    /// without the Screen Recording permission, before anything is asked
    /// of ScreenCaptureKit.
    pub fn open(id: u32, fps: u32) -> Result<Self, String> {
        if !sck::permitted() {
            return Err(sck::NOT_PERMITTED.into());
        }
        let content = sck::shareable()?;
        let window =
            sck::find_window(&content, id).ok_or("the window is gone or cannot be shared")?;
        let filter = sck::window_filter(&window);
        let (_, _, width, height) = sck::candidate(&window).frame;
        let size = listing::pixel_size(width, height, sck::pixel_scale(&filter));
        let pictures = Arc::new(Pictures::default());
        let stream = Stream::start(
            &filter,
            &configuration(size, fps),
            SCStreamOutputType::Screen,
            Arc::clone(&pictures) as Arc<dyn Sink>,
        )?;
        Ok(WindowCapture {
            id,
            fps,
            size,
            pictures,
            stream: Some(stream),
            pacer: Pacer::new(),
            seen: 0,
            last: None,
            last_sent: Instant::now(),
            size_checked: Instant::now(),
        })
    }

    /// Follows the window's size: when it has changed, the capture is
    /// reconfigured to the new size so the picture is never stretched.
    fn follow_size(&mut self) {
        if self.size_checked.elapsed() < SIZE_CHECK {
            return;
        }
        self.size_checked = Instant::now();
        let Ok(content) = sck::shareable() else {
            return;
        };
        let Some(window) = sck::find_window(&content, self.id) else {
            return;
        };
        let filter = sck::window_filter(&window);
        let (_, _, width, height) = sck::candidate(&window).frame;
        let size = listing::pixel_size(width, height, sck::pixel_scale(&filter));
        if size == self.size {
            return;
        }
        if let Some(stream) = &self.stream {
            match stream.update(&configuration(size, self.fps)) {
                Ok(()) => self.size = size,
                Err(e) => eprintln!("resizing the capture of window {} failed: {e}", self.id),
            }
        }
    }
}

impl PictureSource for WindowCapture {
    fn next_picture(&mut self) -> Option<Picture> {
        self.pacer.wait();
        self.follow_size();
        let deadline = self.last_sent + REPEAT;
        let pictures = Arc::clone(&self.pictures);
        let mut slot = pictures.slot.lock().expect("capture slot");
        loop {
            if let Some(reason) = &slot.stopped {
                eprintln!("the capture of window {} stopped: {reason}", self.id);
                return None;
            }
            if slot.seq != self.seen {
                self.seen = slot.seq;
                self.last = slot.latest.clone();
                break;
            }
            let now = Instant::now();
            if now >= deadline && self.last.is_some() {
                break;
            }
            // Before the first picture, wait as long as it takes, a
            // second at a time so a stop is noticed.
            let wait = if self.last.is_some() {
                deadline - now
            } else {
                REPEAT
            };
            slot = pictures
                .arrived
                .wait_timeout(slot, wait)
                .expect("capture slot")
                .0;
        }
        drop(slot);
        self.pacer.tick(Pacer::interval(self.fps));
        self.last_sent = Instant::now();
        self.last.clone()
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        // Stop the stream before the shared picture slot goes.
        drop(self.stream.take());
    }
}
