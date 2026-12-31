//! A window's sound: everything its application plays, captured by a
//! ScreenCaptureKit stream filtered to that application (macOS 13 or
//! later), converted to 48 kHz stereo for host-core's Opus track.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use objc2::AnyThread;
use objc2_core_media::{CMAudioFormatDescriptionGetStreamBasicDescription, CMSampleBuffer, CMTime};
use objc2_foundation::NSArray;
use objc2_screen_capture_kit::{
    SCContentFilter, SCStreamConfiguration, SCStreamOutputType, SCWindow,
};
use windowcast_host::audio::{AudioSource, CHANNELS, RATE};

use crate::pcm::{self, Layout};
use crate::sck::{self, Sink, Stream};

/// At most this much sound waits for the encoder; older sound is dropped
/// so a stalled reader does not fall ever further behind.
const MAX_QUEUED: usize = RATE as usize * CHANNELS / 2;
/// How long [`AudioSource::next_samples`] waits for sound.
const WAIT: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Queue {
    samples: VecDeque<i16>,
    stopped: bool,
    complained: bool,
}

#[derive(Default)]
struct Sound {
    queue: Mutex<Queue>,
    arrived: Condvar,
}

impl Sink for Sound {
    fn sample(&self, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
        if kind != SCStreamOutputType::Audio {
            return;
        }
        let converted = samples(sample);
        let mut queue = self.queue.lock().expect("sound queue");
        match converted {
            Ok(samples) => {
                queue.samples.extend(samples);
                let excess = queue.samples.len().saturating_sub(MAX_QUEUED);
                queue.samples.drain(..excess);
                self.arrived.notify_all();
            }
            Err(e) if !queue.complained => {
                queue.complained = true;
                eprintln!("window sound dropped: {e}");
            }
            Err(_) => {}
        }
    }

    fn stopped(&self, reason: String) {
        eprintln!("window sound stopped: {reason}");
        self.queue.lock().expect("sound queue").stopped = true;
        self.arrived.notify_all();
    }
}

/// `sample`'s sound as 48 kHz interleaved stereo.
fn samples(sample: &CMSampleBuffer) -> Result<Vec<i16>, String> {
    // SAFETY: reads of a live sample buffer; the copy is bounded by the
    // block buffer's own length.
    unsafe {
        let format = sample
            .format_description()
            .ok_or("sound without a format")?;
        let description = CMAudioFormatDescriptionGetStreamBasicDescription(&format);
        let description = description.as_ref().ok_or("sound format is not audio")?;
        let layout = Layout {
            format: description.mFormatID,
            sample_rate: description.mSampleRate,
            flags: description.mFormatFlags,
            channels: description.mChannelsPerFrame,
            bits: description.mBitsPerChannel,
        };
        let frames = usize::try_from(sample.num_samples()).map_err(|_| "negative sample count")?;
        let block = sample.data_buffer().ok_or("sound without data")?;
        let length = block.data_length();
        let mut bytes = vec![0u8; length];
        if length > 0 {
            let status = block.copy_data_bytes(
                0,
                length,
                std::ptr::NonNull::new(bytes.as_mut_ptr().cast()).expect("a vector's buffer"),
            );
            if status != 0 {
                return Err(format!("copying sound failed ({status})"));
            }
        }
        pcm::to_stereo_i16(&bytes, frames, layout)
    }
}

/// The running capture of one application's sound.
pub struct AppSound {
    sound: Arc<Sound>,
    stream: Option<Stream>,
}

impl AppSound {
    /// Starts capturing the sound of the application that owns `window`.
    pub fn open(window: &SCWindow) -> Result<Self, String> {
        if !sck::permitted() {
            return Err(sck::NOT_PERMITTED.into());
        }
        let content = sck::shareable()?;
        // SAFETY: property reads, and the designated initializer of an
        // application filter, on live ScreenCaptureKit objects.
        let filter = unsafe {
            let app = window
                .owningApplication()
                .ok_or("the window has no application to capture sound from")?;
            let display = content
                .displays()
                .to_vec()
                .into_iter()
                .next()
                .ok_or("no display to anchor the sound capture to")?;
            SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::from_slice(&[&*app]),
                &NSArray::new(),
            )
        };
        // SAFETY: setters on a fresh configuration object. The picture is
        // kept tiny and rare: only the sound is taken from this stream.
        let config = unsafe {
            let config = SCStreamConfiguration::new();
            config.setCapturesAudio(true);
            config.setExcludesCurrentProcessAudio(true);
            config.setSampleRate(RATE as isize);
            config.setChannelCount(CHANNELS as isize);
            config.setWidth(2);
            config.setHeight(2);
            config.setMinimumFrameInterval(CMTime::new(1, 1));
            config
        };
        let sound = Arc::new(Sound::default());
        let stream = Stream::start(
            &filter,
            &config,
            SCStreamOutputType::Audio,
            Arc::clone(&sound) as Arc<dyn Sink>,
        )?;
        Ok(AppSound {
            sound,
            stream: Some(stream),
        })
    }
}

impl AudioSource for AppSound {
    fn next_samples(&mut self) -> Option<Vec<i16>> {
        let mut queue = self.sound.queue.lock().expect("sound queue");
        if queue.samples.is_empty() && !queue.stopped {
            queue = self
                .sound
                .arrived
                .wait_timeout(queue, WAIT)
                .expect("sound queue")
                .0;
        }
        if queue.stopped {
            return None;
        }
        // Whole frames only: a frame's two samples always go together.
        let take = queue.samples.len() / CHANNELS * CHANNELS;
        Some(queue.samples.drain(..take).collect())
    }
}

impl Drop for AppSound {
    fn drop(&mut self) {
        drop(self.stream.take());
    }
}
