//! ScreenCaptureKit underneath the agent: the Screen Recording
//! permission, the shareable windows, and running streams whose sample
//! buffers go to a [`Sink`]. Its calls answer on their own queues; these
//! helpers wait for the answer so the rest of the agent stays plain
//! blocking code on host-core's threads.

use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use block2::{DynBlock, RcBlock};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_core_media::CMSampleBuffer;
use objc2_foundation::{NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamOutput, SCStreamOutputType, SCWindow,
};

use crate::listing::Candidate;

/// How long a ScreenCaptureKit call may take to answer.
const ANSWER: Duration = Duration::from_secs(5);

/// Whether the person at the Mac has given this program the Screen
/// Recording permission (System Settings, Privacy & Security). Asks
/// nothing.
pub fn permitted() -> bool {
    objc2_core_graphics::CGPreflightScreenCaptureAccess()
}

/// Asks the system to offer the Screen Recording permission for this
/// program (it shows its own prompt once, and the program must be started
/// again after the permission is given). Returns whether it is granted.
pub fn request_permission() -> bool {
    objc2_core_graphics::CGRequestScreenCaptureAccess()
}

/// What a refused capture tells the client and the log.
pub const NOT_PERMITTED: &str =
    "this Mac has not given windowcast the Screen Recording permission \
     (System Settings > Privacy & Security > Screen Recording); nothing is captured until it does";

/// Connects this process to the window server, which ScreenCaptureKit
/// expects of a program without an application object (a command-line
/// agent) before its first call.
pub fn connect_window_server() {
    let _ = objc2_core_graphics::CGMainDisplayID();
}

fn describe(error: *mut NSError) -> String {
    // SAFETY: ScreenCaptureKit passes a valid NSError or null.
    match unsafe { error.as_ref() } {
        Some(error) => error.localizedDescription().to_string(),
        None => "ScreenCaptureKit gave no reason".into(),
    }
}

/// An Objective-C object handed from ScreenCaptureKit's queue to the
/// waiting thread. ScreenCaptureKit's content objects are immutable
/// snapshots, safe to use from any thread.
struct Handed<T>(T);
// SAFETY: see above; only immutable ScreenCaptureKit snapshots are handed.
unsafe impl<T> Send for Handed<T> {}

/// The windows and displays shareable now (on screen, desktop excluded).
pub fn shareable() -> Result<Retained<SCShareableContent>, String> {
    let (sender, answer) = mpsc::channel::<Result<Handed<Retained<SCShareableContent>>, String>>();
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: a valid object or null, retained here for the waiter.
            let result = match unsafe { Retained::retain(content) } {
                Some(content) => Ok(Handed(content)),
                None => Err(describe(error)),
            };
            let _ = sender.send(result);
        },
    );
    // SAFETY: the handler is a block of the type the method declares.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, true, &handler,
        );
    }
    match answer.recv_timeout(ANSWER) {
        Ok(result) => result.map(|handed| handed.0),
        Err(_) => Err("ScreenCaptureKit did not list the windows in time".into()),
    }
}

/// `window` as plain data for [`crate::listing`].
pub fn candidate(window: &SCWindow) -> Candidate {
    // SAFETY: plain property reads on a live SCWindow.
    unsafe {
        let frame = window.frame();
        let app = window.owningApplication();
        Candidate {
            id: window.windowID(),
            title: window.title().map(|title| title.to_string()),
            app_name: app
                .as_ref()
                .map(|app| app.applicationName().to_string())
                .unwrap_or_default(),
            bundle_id: app
                .as_ref()
                .map(|app| app.bundleIdentifier().to_string())
                .unwrap_or_default(),
            pid: app.as_ref().map_or(-1, |app| app.processID()),
            layer: window.windowLayer() as i64,
            on_screen: window.isOnScreen(),
            frame: (
                frame.origin.x,
                frame.origin.y,
                frame.size.width,
                frame.size.height,
            ),
        }
    }
}

/// The shareable window with CGWindowID `id`, if it is still there.
pub fn find_window(content: &SCShareableContent, id: u32) -> Option<Retained<SCWindow>> {
    // SAFETY: plain property reads on live ScreenCaptureKit objects.
    unsafe {
        content
            .windows()
            .to_vec()
            .into_iter()
            .find(|window| window.windowID() == id)
    }
}

/// A filter that captures `window` alone, wherever it is and whatever
/// covers it.
pub fn window_filter(window: &SCWindow) -> Retained<SCContentFilter> {
    // SAFETY: the designated initializer for a single-window filter.
    unsafe { SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), window) }
}

/// Pixels a point for what `filter` captures: ScreenCaptureKit says so
/// from macOS 14 on; earlier, 1 (a Retina window is captured at half its
/// pixels there).
pub fn pixel_scale(filter: &SCContentFilter) -> f64 {
    if objc2::available!(macos = 14.0) {
        // SAFETY: a property read, present from macOS 14.
        f64::from(unsafe { filter.pointPixelScale() })
    } else {
        1.0
    }
}

/// Where a stream's sample buffers go. Called on the stream's own queue.
pub trait Sink: Send + Sync {
    fn sample(&self, sample: &CMSampleBuffer, kind: SCStreamOutputType);
    /// The stream stopped by itself: the window closed, the display went
    /// away, or the permission was taken back.
    fn stopped(&self, reason: String);
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Output`
    // does not implement Drop.
    #[unsafe(super(NSObject))]
    #[ivars = Arc<dyn Sink>]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            self.ivars().sample(sample, kind);
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            self.ivars().stopped(error.localizedDescription().to_string());
        }
    }
);

impl Output {
    fn new(sink: Arc<dyn Sink>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(sink);
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// Waits for a ScreenCaptureKit call that answers with an optional error.
fn wait_for(call: impl FnOnce(&DynBlock<dyn Fn(*mut NSError)>)) -> Result<(), String> {
    let (sender, answer) = mpsc::channel::<Result<(), String>>();
    let handler = RcBlock::new(move |error: *mut NSError| {
        let result = if error.is_null() {
            Ok(())
        } else {
            Err(describe(error))
        };
        let _ = sender.send(result);
    });
    call(&handler);
    answer
        .recv_timeout(ANSWER)
        .unwrap_or_else(|_| Err("ScreenCaptureKit did not answer in time".into()))
}

/// A running capture. Dropping it stops the capture and waits for that.
pub struct Stream {
    stream: Retained<SCStream>,
    output: Retained<Output>,
    kind: SCStreamOutputType,
    _queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: SCStream's methods may be called from any thread; the output
// object only holds a thread-safe sink.
unsafe impl Send for Stream {}

impl Stream {
    /// Starts capturing what `filter` selects, as `config` says, sending
    /// samples of `kind` to `sink`.
    pub fn start(
        filter: &SCContentFilter,
        config: &SCStreamConfiguration,
        kind: SCStreamOutputType,
        sink: Arc<dyn Sink>,
    ) -> Result<Self, String> {
        let output = Output::new(sink);
        let queue = DispatchQueue::new("dev.windowcast.agent.capture", None);
        // SAFETY: the designated initializer, given live objects; the
        // delegate and output conform to their protocols.
        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                filter,
                config,
                Some(ProtocolObject::from_ref(&*output)),
            )
        };
        // SAFETY: a serial queue of our own handles the samples.
        unsafe {
            stream.addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(&*output),
                kind,
                Some(&queue),
            )
        }
        .map_err(|error| error.localizedDescription().to_string())?;
        // SAFETY: the handler is a block of the declared type.
        wait_for(|handler| unsafe { stream.startCaptureWithCompletionHandler(Some(handler)) })?;
        Ok(Stream {
            stream,
            output,
            kind,
            _queue: queue,
        })
    }

    /// Changes the running capture's configuration (its picture size).
    pub fn update(&self, config: &SCStreamConfiguration) -> Result<(), String> {
        // SAFETY: the handler is a block of the declared type.
        wait_for(|handler| unsafe {
            self.stream
                .updateConfiguration_completionHandler(config, Some(handler))
        })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the handler is a block of the declared type.
        let _ = wait_for(|handler| unsafe {
            self.stream.stopCaptureWithCompletionHandler(Some(handler))
        });
        // SAFETY: removing the output this stream was given.
        let _ = unsafe {
            self.stream
                .removeStreamOutput_type_error(ProtocolObject::from_ref(&*self.output), self.kind)
        };
    }
}
