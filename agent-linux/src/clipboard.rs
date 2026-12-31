//! The clipboard on Wayland, through the compositor's data-control
//! protocol (`ext-data-control-v1`, or `zwlr-data-control-v1` where only
//! that is offered: sway, other wlroots compositors and KWin). Off unless
//! the host's owner turns it on ([`crate::Options::clipboard`]); when off,
//! the agent never binds the protocol and never reads the clipboard.
//!
//! Text only, bounded by [`MAX_CLIPBOARD_BYTES`] both ways. A selection
//! that offers no text, or more text than that, is not shared, and the
//! client keeps what it had. Which client gets the text, and whether its
//! text may be written here, is host-core's decision for each
//! authenticated session (its input grant, revocation and end).

use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use wayland_client::backend::ObjectId;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
pub use windowcast_host::MAX_CLIPBOARD_BYTES;

/// The text types offered and accepted, most preferred first.
pub const TEXT_TYPES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];

/// How long another program may take to hand over its clipboard text.
const READ_TIMEOUT: Duration = Duration::from_secs(1);
/// How often the event thread looks up from the compositor's socket.
const TICK: Duration = Duration::from_millis(200);

/// The text type to ask for among those `offered`, if any.
pub fn text_type(offered: &[String]) -> Option<&'static str> {
    TEXT_TYPES
        .into_iter()
        .find(|wanted| offered.iter().any(|offered| offered == wanted))
}

/// Why a selection was not shared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// It offers no text type.
    NotText,
    /// More than [`MAX_CLIPBOARD_BYTES`].
    TooLarge,
    /// Its bytes are not UTF-8 text.
    NotUtf8,
    /// The program holding it did not hand it over in time.
    TimedOut,
}

/// `bytes` as clipboard text, within the bound.
pub fn accept_text(bytes: Vec<u8>) -> Result<String, Refusal> {
    if bytes.len() > MAX_CLIPBOARD_BYTES {
        return Err(Refusal::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| Refusal::NotUtf8)
}

/// The text shared now and a counter that changes with it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Snapshot {
    counter: u64,
    text: String,
}

#[derive(Default)]
struct Shared {
    snapshot: Mutex<Snapshot>,
    /// Bumped on every selection, so a slow read of an older one is
    /// thrown away.
    selection: AtomicU64,
    /// The text this agent put on the clipboard (the client's), while
    /// its source is still the selection.
    own: Mutex<Option<(ObjectId, Arc<str>)>>,
    /// The latest refusal, for tests and the log.
    refused: Mutex<Option<Refusal>>,
    stop: AtomicBool,
    finished: AtomicBool,
}

impl Shared {
    fn publish(&self, text: &str) {
        let mut snapshot = self.snapshot.lock().expect("clipboard");
        snapshot.counter += 1;
        snapshot.text = text.to_owned();
    }

    fn refuse(&self, refusal: Refusal) {
        let mut refused = self.refused.lock().expect("clipboard");
        if refused.as_ref() != Some(&refusal) {
            eprintln!("clipboard not shared: {refusal:?}");
        }
        *refused = Some(refusal);
    }
}

/// The mime types an offer advertises, gathered as they arrive.
#[derive(Default)]
struct OfferTypes(Mutex<Vec<String>>);

/// An offer of either protocol.
enum Offer {
    Ext(ext::Offer),
    Wlr(wlr::Offer),
}

impl Offer {
    fn types(&self) -> Vec<String> {
        let types = match self {
            Offer::Ext(offer) => offer.data::<OfferTypes>(),
            Offer::Wlr(offer) => offer.data::<OfferTypes>(),
        };
        types.map_or_else(Vec::new, |types| {
            types.0.lock().expect("offer types").clone()
        })
    }

    fn receive(&self, mime_type: &str, fd: std::os::fd::BorrowedFd<'_>) {
        match self {
            Offer::Ext(offer) => offer.receive(mime_type.to_owned(), fd),
            Offer::Wlr(offer) => offer.receive(mime_type.to_owned(), fd),
        }
    }

    fn destroy(&self) {
        match self {
            Offer::Ext(offer) => offer.destroy(),
            Offer::Wlr(offer) => offer.destroy(),
        }
    }
}

/// The manager and this seat's device, of either protocol.
#[derive(Clone)]
enum Device {
    Ext(ext::Manager, ext::Device),
    Wlr(wlr::Manager, wlr::Device),
}

struct State {
    conn: Connection,
    shared: Arc<Shared>,
    /// The offer behind the current selection, destroyed when the next
    /// one arrives.
    current: Option<Offer>,
}

impl State {
    fn selection(&mut self, offer: Option<Offer>) {
        if let Some(previous) = self.current.take() {
            previous.destroy();
        }
        let serial = self.shared.selection.fetch_add(1, Ordering::SeqCst) + 1;
        let Some(offer) = offer else {
            // Cleared: the client keeps what it had.
            return;
        };
        if let Some((_, text)) = self.shared.own.lock().expect("clipboard").clone() {
            // Our own source is the selection: the client's text, which
            // host-core recognises and does not send back.
            self.shared.publish(&text);
            self.current = Some(offer);
            return;
        }
        let Some(mime_type) = text_type(&offer.types()) else {
            self.shared.refuse(Refusal::NotText);
            self.current = Some(offer);
            return;
        };
        let (reader, writer) = match std::io::pipe() {
            Ok(pipe) => pipe,
            Err(e) => {
                eprintln!("clipboard: pipe: {e}");
                return;
            }
        };
        offer.receive(mime_type, writer.as_fd());
        let _ = self.conn.flush();
        drop(writer);
        self.current = Some(offer);
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || {
            let result = read_bounded(OwnedFd::from(reader), READ_TIMEOUT).and_then(accept_text);
            if shared.selection.load(Ordering::SeqCst) != serial {
                return;
            }
            match result {
                Ok(text) => shared.publish(&text),
                Err(refusal) => shared.refuse(refusal),
            }
        });
    }

    fn cancelled(&mut self, source: ObjectId) {
        let mut own = self.shared.own.lock().expect("clipboard");
        if own.as_ref().is_some_and(|(id, _)| *id == source) {
            *own = None;
        }
    }
}

/// Reads at most one byte past [`MAX_CLIPBOARD_BYTES`] from `fd`, until
/// its writer closes it or `timeout` passes.
fn read_bounded(fd: OwnedFd, timeout: Duration) -> Result<Vec<u8>, Refusal> {
    let deadline = Instant::now() + timeout;
    let mut file = std::fs::File::from(fd);
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Refusal::TimedOut);
        }
        let mut fds = [PollFd::new(&file, PollFlags::IN)];
        let timespec = Timespec {
            tv_sec: left.as_secs() as _,
            tv_nsec: left.subsec_nanos() as _,
        };
        match poll(&mut fds, Some(&timespec)) {
            Ok(0) => return Err(Refusal::TimedOut),
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return Err(Refusal::TimedOut),
        }
        match file.read(&mut chunk) {
            Ok(0) => return Ok(bytes),
            Ok(read) => {
                bytes.extend_from_slice(&chunk[..read]);
                if bytes.len() > MAX_CLIPBOARD_BYTES {
                    return Err(Refusal::TooLarge);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Ok(bytes),
        }
    }
}

/// Hands our text to a program that pasted it, on a thread of its own so
/// a slow reader never holds up the event thread.
fn send_text(fd: OwnedFd, text: Arc<str>) {
    std::thread::spawn(move || {
        let mut file = std::fs::File::from(fd);
        let _ = file.write_all(text.as_bytes());
    });
}

/// Dispatch for one data-control protocol; both have the same shape.
macro_rules! data_control {
    ($module:ident, $variant:ident, $($protocol:ident)::+,
     $manager_mod:ident :: $manager:ident, $device_mod:ident :: $device:ident,
     $source_mod:ident :: $source:ident, $offer_mod:ident :: $offer:ident) => {
        mod $module {
            use super::*;
            use $($protocol)::+::{$device_mod, $manager_mod, $offer_mod, $source_mod};
            pub(super) use $device_mod::$device as Device;
            pub(super) use $manager_mod::$manager as Manager;
            pub(super) use $offer_mod::$offer as Offer;
            pub(super) use $source_mod::$source as Source;

            impl Dispatch<Manager, ()> for State {
                fn event(
                    _: &mut Self,
                    _: &Manager,
                    _: $manager_mod::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                }
            }

            impl Dispatch<Device, ()> for State {
                fn event(
                    state: &mut Self,
                    _: &Device,
                    event: $device_mod::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                    match event {
                        $device_mod::Event::Selection { id } => {
                            state.selection(id.map(super::Offer::$variant))
                        }
                        // The primary selection is never shared.
                        $device_mod::Event::PrimarySelection { id: Some(offer) } => {
                            offer.destroy()
                        }
                        $device_mod::Event::Finished => {
                            state.shared.finished.store(true, Ordering::SeqCst)
                        }
                        _ => {}
                    }
                }

                event_created_child!(State, Device, [
                    $device_mod::EVT_DATA_OFFER_OPCODE => (Offer, OfferTypes::default()),
                ]);
            }

            impl Dispatch<Offer, OfferTypes> for State {
                fn event(
                    _: &mut Self,
                    _: &Offer,
                    event: $offer_mod::Event,
                    types: &OfferTypes,
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                    if let $offer_mod::Event::Offer { mime_type } = event {
                        types.0.lock().expect("offer types").push(mime_type);
                    }
                }
            }

            impl Dispatch<Source, Arc<str>> for State {
                fn event(
                    state: &mut Self,
                    source: &Source,
                    event: $source_mod::Event,
                    text: &Arc<str>,
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                    match event {
                        $source_mod::Event::Send { fd, .. } => send_text(fd, Arc::clone(text)),
                        $source_mod::Event::Cancelled => {
                            state.cancelled(source.id());
                            source.destroy();
                        }
                        _ => {}
                    }
                }
            }
        }
    };
}

data_control!(
    ext,
    Ext,
    wayland_protocols::ext::data_control::v1::client,
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_device_v1::ExtDataControlDeviceV1,
    ext_data_control_source_v1::ExtDataControlSourceV1,
    ext_data_control_offer_v1::ExtDataControlOfferV1
);

data_control!(
    wlr,
    Wlr,
    wayland_protocols_wlr::data_control::v1::client,
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1
);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// The clipboard of the display the agent serves, watched on a thread of
/// its own. Dropping it stops watching and gives up any text it holds.
pub struct Clipboard {
    conn: Connection,
    qh: QueueHandle<State>,
    device: Device,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Clipboard {
    /// Watches the clipboard of the display [`crate::display::connect`]
    /// reaches. Fails when the compositor has neither data-control
    /// protocol.
    pub fn start() -> Result<Self, String> {
        let conn = crate::display::connect().map_err(|e| format!("wayland: {e}"))?;
        let (globals, mut queue): (_, EventQueue<State>) =
            registry_queue_init(&conn).map_err(|e| format!("wayland: {e}"))?;
        let qh = queue.handle();
        let seat: wl_seat::WlSeat = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| "no wl_seat".to_owned())?;
        let device = if let Ok(manager) = globals.bind::<ext::Manager, _, _>(&qh, 1..=1, ()) {
            let device = manager.get_data_device(&seat, &qh, ());
            Device::Ext(manager, device)
        } else if let Ok(manager) = globals.bind::<wlr::Manager, _, _>(&qh, 1..=2, ()) {
            let device = manager.get_data_device(&seat, &qh, ());
            Device::Wlr(manager, device)
        } else {
            return Err(
                "the compositor offers no clipboard protocol (ext-data-control-v1 or \
                 zwlr-data-control-v1)"
                    .into(),
            );
        };
        let shared = Arc::new(Shared::default());
        let mut state = State {
            conn: conn.clone(),
            shared: Arc::clone(&shared),
            current: None,
        };
        // The current selection arrives on the first roundtrip.
        queue
            .roundtrip(&mut state)
            .map_err(|e| format!("wayland: {e}"))?;
        let thread_conn = conn.clone();
        let thread = std::thread::Builder::new()
            .name("windowcast-clipboard".into())
            .spawn(move || run(thread_conn, queue, state))
            .map_err(|e| format!("clipboard thread: {e}"))?;
        Ok(Clipboard {
            conn,
            qh,
            device,
            shared,
            thread: Some(thread),
        })
    }

    /// The clipboard's text and a counter that changes whenever the text
    /// shared does. `None` once the compositor has withdrawn the device.
    pub fn text(&self) -> Option<(u64, String)> {
        if self.shared.finished.load(Ordering::SeqCst) {
            return None;
        }
        let snapshot = self.shared.snapshot.lock().expect("clipboard").clone();
        Some((snapshot.counter, snapshot.text))
    }

    /// Why the last selection was not shared, if it was not.
    pub fn refused(&self) -> Option<Refusal> {
        self.shared.refused.lock().expect("clipboard").clone()
    }

    /// Puts `text` on the clipboard, for the compositor's other programs
    /// to paste. Text over [`MAX_CLIPBOARD_BYTES`] is refused.
    pub fn set_text(&self, text: &str) -> Result<(), Refusal> {
        if text.len() > MAX_CLIPBOARD_BYTES {
            return Err(Refusal::TooLarge);
        }
        let text: Arc<str> = Arc::from(text);
        let mut own = self.shared.own.lock().expect("clipboard");
        match &self.device {
            Device::Ext(manager, device) => {
                let source = manager.create_data_source(&self.qh, Arc::clone(&text));
                for mime_type in TEXT_TYPES {
                    source.offer(mime_type.to_owned());
                }
                *own = Some((source.id(), text));
                device.set_selection(Some(&source));
            }
            Device::Wlr(manager, device) => {
                let source = manager.create_data_source(&self.qh, Arc::clone(&text));
                for mime_type in TEXT_TYPES {
                    source.offer(mime_type.to_owned());
                }
                *own = Some((source.id(), text));
                device.set_selection(Some(&source));
            }
        }
        drop(own);
        let _ = self.conn.flush();
        Ok(())
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        match &self.device {
            Device::Ext(manager, device) => {
                device.destroy();
                manager.destroy();
            }
            Device::Wlr(manager, device) => {
                device.destroy();
                manager.destroy();
            }
        }
        let _ = self.conn.flush();
    }
}

/// The clipboard of whichever display the agent serves now (the seat's,
/// or a private session's), started on first use while sharing is on and
/// started again when the display changes. What it reports keeps one
/// counter across displays, and a new display's clipboard is reported
/// only once something has been read from it, so a switch never clears
/// the client's clipboard.
#[derive(Default)]
pub struct DisplayClipboard {
    current: Mutex<Option<(u64, Result<Clipboard, String>)>>,
    reported: Mutex<Reported>,
}

/// What [`DisplayClipboard::text`] last reported, and the (display
/// generation, counter) of the clipboard it came from.
#[derive(Default)]
struct Reported {
    counter: u64,
    text: String,
    from: (u64, u64),
}

impl DisplayClipboard {
    fn with<R>(&self, use_it: impl FnOnce(u64, &Clipboard) -> R) -> Option<R> {
        let generation = crate::display::generation();
        let mut current = self.current.lock().expect("clipboard");
        if current.as_ref().is_none_or(|(made, _)| *made != generation) {
            *current = None;
            let started = Clipboard::start();
            if let Err(e) = &started {
                eprintln!("clipboard not shared: {e}");
            }
            *current = Some((generation, started));
        }
        match current.as_ref() {
            Some((_, Ok(clipboard))) => Some(use_it(generation, clipboard)),
            _ => None,
        }
    }

    /// The clipboard's text and a counter, when sharing is `enabled` and
    /// the compositor lets the agent at its clipboard.
    pub fn text(&self, enabled: bool) -> Option<(u64, String)> {
        if !enabled {
            *self.current.lock().expect("clipboard") = None;
            return None;
        }
        let (generation, (counter, text)) =
            self.with(|generation, clipboard| clipboard.text().map(|now| (generation, now)))??;
        let mut reported = self.reported.lock().expect("clipboard");
        if counter > 0 && reported.from != (generation, counter) {
            reported.from = (generation, counter);
            reported.counter += 1;
            reported.text = text;
        }
        Some((reported.counter, reported.text.clone()))
    }

    /// Puts the client's `text` on the clipboard, when sharing is
    /// `enabled`.
    pub fn set_text(&self, enabled: bool, text: &str) {
        if !enabled {
            return;
        }
        if let Some(Err(refusal)) = self.with(|_, clipboard| clipboard.set_text(text)) {
            eprintln!("client clipboard not applied: {refusal:?}");
        }
    }
}

/// The event thread: dispatches until told to stop or the compositor goes.
fn run(conn: Connection, mut queue: EventQueue<State>, mut state: State) {
    while !state.shared.stop.load(Ordering::SeqCst) {
        if queue.dispatch_pending(&mut state).is_err() || conn.flush().is_err() {
            break;
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let fd = guard.connection_fd();
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        let timespec = Timespec {
            tv_sec: TICK.as_secs() as _,
            tv_nsec: TICK.subsec_nanos() as _,
        };
        let ready = matches!(poll(&mut fds, Some(&timespec)), Ok(n) if n > 0);
        if ready && guard.read().is_err() {
            break;
        }
    }
    if let Some(offer) = state.current.take() {
        offer.destroy();
    }
    state.shared.finished.store(true, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(types: &[&str]) -> Vec<String> {
        types.iter().map(|t| (*t).to_owned()).collect()
    }

    #[test]
    fn utf8_text_is_preferred_over_older_names() {
        assert_eq!(
            text_type(&offered(&[
                "STRING",
                "text/plain;charset=utf-8",
                "text/html"
            ])),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(
            text_type(&offered(&["TEXT", "UTF8_STRING"])),
            Some("UTF8_STRING")
        );
    }

    #[test]
    fn selections_without_text_are_not_shared() {
        assert_eq!(text_type(&offered(&["image/png", "text/uri-list"])), None);
        assert_eq!(text_type(&[]), None);
    }

    #[test]
    fn text_is_bounded_and_must_be_utf8() {
        assert_eq!(accept_text(b"hello".to_vec()), Ok("hello".into()));
        assert_eq!(
            accept_text(vec![b'a'; MAX_CLIPBOARD_BYTES]).map(|t| t.len()),
            Ok(MAX_CLIPBOARD_BYTES)
        );
        assert_eq!(
            accept_text(vec![b'a'; MAX_CLIPBOARD_BYTES + 1]),
            Err(Refusal::TooLarge)
        );
        assert_eq!(accept_text(vec![0xff, 0xfe]), Err(Refusal::NotUtf8));
    }

    #[test]
    fn a_pipe_read_stops_at_the_bound_and_on_time() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        let big = vec![b'x'; MAX_CLIPBOARD_BYTES + 10];
        let feeder = std::thread::spawn(move || {
            let _ = writer.write_all(&big);
        });
        assert_eq!(
            read_bounded(OwnedFd::from(reader), Duration::from_secs(5)),
            Err(Refusal::TooLarge)
        );
        feeder.join().unwrap();

        // A writer that never closes its end is given up on.
        let (reader, writer) = std::io::pipe().unwrap();
        let started = Instant::now();
        assert_eq!(
            read_bounded(OwnedFd::from(reader), Duration::from_millis(200)),
            Err(Refusal::TimedOut)
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(writer);

        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all("héllo".as_bytes()).unwrap();
        drop(writer);
        assert_eq!(
            read_bounded(OwnedFd::from(reader), Duration::from_secs(5)),
            Ok("héllo".as_bytes().to_vec())
        );
    }
}
