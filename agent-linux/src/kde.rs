//! The host under KDE Plasma, through what KWin itself offers.
//!
//! KWin does not implement ext-image-copy-capture or the ext toplevel list
//! (KDE has said it will not), so the agent's usual path finds nothing to
//! capture there. KWin has its own protocols for the same jobs, the ones
//! Plasma's own remote desktop uses:
//!
//! - `org_kde_plasma_window_management` lists the windows, with a stable
//!   uuid, title, application id, geometry and state each;
//! - `zkde_screencast_unstable_v1` streams one window, a region or a whole
//!   output to a PipeWire node, which the agent reads as BGRx pictures;
//! - `org_kde_kwin_fake_input` moves the pointer to a position on the
//!   desktop, presses buttons and keys and touches.
//!
//! KWin keeps these from sandboxed (Flatpak) clients and, in older
//! releases, from programs whose desktop file does not list them under
//! `X-KDE-Wayland-Interfaces`; the Linux packages install that desktop
//! file.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::spa;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1,
};
use wayland_protocols_plasma::fake_input::client::org_kde_kwin_fake_input::OrgKdeKwinFakeInput;
use wayland_protocols_plasma::plasma_window_management::client::org_kde_plasma_window::{
    self, OrgKdePlasmaWindow,
};
use wayland_protocols_plasma::plasma_window_management::client::org_kde_plasma_window_management::{
    self, OrgKdePlasmaWindowManagement,
};
use wayland_protocols_plasma::screencast::v1::client::zkde_screencast_stream_unstable_v1::{
    self, ZkdeScreencastStreamUnstableV1,
};
use wayland_protocols_plasma::screencast::v1::client::zkde_screencast_unstable_v1::ZkdeScreencastUnstableV1;
use windowcast_host::video::Bgra;
use windowcast_host::{FrameSource, WindowSource};
use windowcast_protocol::{
    selection, BackendKind, InputEvent, PointerButton, TouchPhase, VideoCodec, WindowId,
    WindowInfo, WindowKind,
};
use xkbcommon::xkb;

use crate::source::{Grabber, Options, WindowStream};
use crate::toplevels::window_id;

const ACTIVE: u32 = 0x1;
const MINIMIZED: u32 = 0x2;
const SKIP_TASKBAR: u32 = 0x1000;
const SKIP_SWITCHER: u32 = 0x40000;

/// zkde_screencast pointer modes: the cursor drawn into the picture.
const POINTER_EMBEDDED: u32 = 2;

/// One of KWin's windows, as its window management reports it.
#[derive(Clone, Default)]
struct Window {
    uuid: String,
    title: String,
    app_id: String,
    /// Frame geometry in the desktop's logical coordinates.
    geometry: (i32, i32, u32, u32),
    state: u32,
    pid: u32,
    /// Set by `initial_state`: before it the window's properties are not
    /// all known yet.
    ready: bool,
}

/// A display, as KWin describes it.
#[derive(Clone, Default)]
struct Display {
    name: String,
    description: String,
    /// Its place and size on the desktop, in the logical pixels fake input
    /// and window geometry use.
    logical: (i32, i32, i32, i32),
}

type OutputInfo = Arc<Mutex<Display>>;

#[derive(Default)]
struct Shared {
    windows: HashMap<u32, (OrgKdePlasmaWindow, Window)>,
    /// The displays, in the order KWin announced them.
    outputs: Vec<(wl_output::WlOutput, OutputInfo)>,
}

struct State {
    shared: Arc<Mutex<Shared>>,
}

/// What a stream request heard back from KWin.
#[derive(Default)]
struct Slot {
    node: Mutex<Option<Result<u32, String>>>,
    ready: Condvar,
    closed: AtomicBool,
}

/// The connection to KWin, with its event queue on a thread of its own.
pub struct Kwin {
    conn: Connection,
    qh: QueueHandle<State>,
    shared: Arc<Mutex<Shared>>,
    screencast: ZkdeScreencastUnstableV1,
    fake_input: Option<OrgKdeKwinFakeInput>,
}

impl Kwin {
    /// Connects when the compositor is KWin with its window management and
    /// screencast protocols available to this program; `Err` says why not.
    pub fn connect() -> Result<Arc<Self>, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("wayland: {e}"))?;
        let (globals, mut queue) =
            registry_queue_init::<State>(&conn).map_err(|e| format!("wayland: {e}"))?;
        let qh = queue.handle();
        let screencast: ZkdeScreencastUnstableV1 = globals.bind(&qh, 1..=3, ()).map_err(|_| {
            "the compositor offers no zkde_screencast_unstable_v1 (not KWin, or not allowed)"
                .to_owned()
        })?;
        let _management: OrgKdePlasmaWindowManagement =
            globals.bind(&qh, 13..=16, ()).map_err(|_| {
                "the compositor offers no org_kde_plasma_window_management 13 or later".to_owned()
            })?;
        let fake_input: Option<OrgKdeKwinFakeInput> = globals.bind(&qh, 4..=5, ()).ok();
        if let Some(fake) = &fake_input {
            fake.authenticate(
                "windowcast".into(),
                "Paired windowcast clients drive the windows they stream".into(),
            );
        }
        let shared = Arc::new(Mutex::new(Shared::default()));
        let xdg_outputs: Option<ZxdgOutputManagerV1> = globals.bind(&qh, 2..=3, ()).ok();
        for global in globals.contents().clone_list() {
            if global.interface == wl_output::WlOutput::interface().name {
                let info = OutputInfo::default();
                let output: wl_output::WlOutput = globals.registry().bind(
                    global.name,
                    global.version.min(4),
                    &qh,
                    Arc::clone(&info),
                );
                if let Some(manager) = &xdg_outputs {
                    manager.get_xdg_output(&output, &qh, Arc::clone(&info));
                }
                shared.lock().expect("kwin").outputs.push((output, info));
            }
        }
        let mut state = State {
            shared: Arc::clone(&shared),
        };
        // Two round trips: the window list, then each window's properties.
        for _ in 0..2 {
            queue
                .roundtrip(&mut state)
                .map_err(|e| format!("wayland: {e}"))?;
        }
        thread::Builder::new()
            .name("kwin".into())
            .spawn(move || loop {
                if let Err(e) = queue.blocking_dispatch(&mut state) {
                    eprintln!("kwin connection ended: {e}");
                    return;
                }
            })
            .map_err(|e| format!("thread: {e}"))?;
        Ok(Arc::new(Kwin {
            conn,
            qh,
            shared,
            screencast,
            fake_input,
        }))
    }

    fn windows(&self) -> Vec<Window> {
        self.shared
            .lock()
            .expect("kwin")
            .windows
            .values()
            .map(|(_, w)| w.clone())
            .filter(|w| w.ready && w.state & (SKIP_TASKBAR | SKIP_SWITCHER) == 0)
            .collect()
    }

    fn window(&self, id: WindowId) -> Option<(OrgKdePlasmaWindow, Window)> {
        self.shared
            .lock()
            .expect("kwin")
            .windows
            .values()
            .find(|(_, w)| w.ready && window_id(&w.uuid) == id)
            .cloned()
    }

    /// The displays, in KWin's order.
    fn displays(&self) -> Vec<Display> {
        self.shared
            .lock()
            .expect("kwin")
            .outputs
            .iter()
            .map(|(_, info)| info.lock().expect("output").clone())
            .collect()
    }

    fn stream(
        &self,
        ask: impl FnOnce(&QueueHandle<State>, Arc<Slot>) -> ZkdeScreencastStreamUnstableV1,
    ) -> Result<KwinStream, String> {
        let slot = Arc::new(Slot::default());
        let stream = ask(&self.qh, Arc::clone(&slot));
        self.conn.flush().map_err(|e| format!("wayland: {e}"))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut node = slot.node.lock().expect("slot");
        while node.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                stream.close();
                let _ = self.conn.flush();
                return Err("KWin did not start the screencast".into());
            }
            node = slot.ready.wait_timeout(node, left).expect("slot").0;
        }
        let node = node.take().expect("node")?;
        let pipewire = PipewireStream::open(node)?;
        Ok(KwinStream {
            pipewire,
            stream,
            slot: Arc::clone(&slot),
            conn: self.conn.clone(),
        })
    }

    /// One window as KWin shows it.
    fn stream_window(&self, uuid: &str) -> Result<KwinStream, String> {
        let uuid = uuid.to_owned();
        self.stream(|qh, slot| {
            self.screencast
                .stream_window(uuid, POINTER_EMBEDDED, qh, slot)
        })
    }

    /// A rectangle of the desktop, with whatever covers it: the desktop
    /// backend's view of a window.
    fn stream_region(
        &self,
        (x, y, width, height): (i32, i32, u32, u32),
    ) -> Result<KwinStream, String> {
        if self.screencast.version() < 3 {
            return Err("this KWin cannot stream a region of the desktop".into());
        }
        self.stream(|qh, slot| {
            self.screencast
                .stream_region(x, y, width, height, 1.0, POINTER_EMBEDDED, qh, slot)
        })
    }

    /// The whole of display `index`.
    fn stream_output(&self, index: usize) -> Result<KwinStream, String> {
        let output = self
            .shared
            .lock()
            .expect("kwin")
            .outputs
            .get(index)
            .map(|(output, _)| output.clone())
            .ok_or("no such display")?;
        self.stream(|qh, slot| {
            self.screencast
                .stream_output(&output, POINTER_EMBEDDED, qh, slot)
        })
    }

    fn activate(&self, window: &OrgKdePlasmaWindow) {
        window.set_state(ACTIVE | MINIMIZED, ACTIVE);
        let _ = self.conn.flush();
    }
}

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

impl Dispatch<wl_output::WlOutput, OutputInfo> for State {
    fn event(
        _: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        info: &OutputInfo,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut info = info.lock().expect("output");
        match event {
            wl_output::Event::Name { name } => info.name = name,
            wl_output::Event::Description { description } => info.description = description,
            // Without xdg-output (which KWin has), the mode's size at the
            // output's position: right for unscaled displays.
            wl_output::Event::Geometry { x, y, .. } if info.logical.2 == 0 => {
                info.logical.0 = x;
                info.logical.1 = y;
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                ..
            } if info.logical.2 == 0
                && flags
                    .into_result()
                    .is_ok_and(|f| f.contains(wl_output::Mode::Current)) =>
            {
                info.logical.2 = width;
                info.logical.3 = height;
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, OutputInfo> for State {
    fn event(
        _: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        info: &OutputInfo,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut info = info.lock().expect("output");
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                info.logical.0 = x;
                info.logical.1 = y;
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                info.logical.2 = width;
                info.logical.3 = height;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZxdgOutputManagerV1,
        _: <ZxdgOutputManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<OrgKdePlasmaWindowManagement, ()> for State {
    fn event(
        state: &mut Self,
        management: &OrgKdePlasmaWindowManagement,
        event: org_kde_plasma_window_management::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let org_kde_plasma_window_management::Event::WindowWithUuid { id, uuid } = event {
            let window = management.get_window_by_uuid(uuid.clone(), qh, id);
            state.shared.lock().expect("kwin").windows.insert(
                id,
                (
                    window,
                    Window {
                        uuid,
                        ..Window::default()
                    },
                ),
            );
        }
    }
}

impl Dispatch<OrgKdePlasmaWindow, u32> for State {
    fn event(
        state: &mut Self,
        _: &OrgKdePlasmaWindow,
        event: org_kde_plasma_window::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut shared = state.shared.lock().expect("kwin");
        if let org_kde_plasma_window::Event::Unmapped = event {
            if let Some((window, _)) = shared.windows.remove(id) {
                window.destroy();
            }
            return;
        }
        let Some((_, window)) = shared.windows.get_mut(id) else {
            return;
        };
        match event {
            org_kde_plasma_window::Event::TitleChanged { title } => window.title = title,
            org_kde_plasma_window::Event::AppIdChanged { app_id } => window.app_id = app_id,
            org_kde_plasma_window::Event::StateChanged { flags } => window.state = flags,
            org_kde_plasma_window::Event::Geometry {
                x,
                y,
                width,
                height,
            } => window.geometry = (x, y, width, height),
            org_kde_plasma_window::Event::PidChanged { pid } => window.pid = pid,
            org_kde_plasma_window::Event::InitialState => window.ready = true,
            _ => {}
        }
    }
}

impl Dispatch<ZkdeScreencastUnstableV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZkdeScreencastUnstableV1,
        _: <ZkdeScreencastUnstableV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZkdeScreencastStreamUnstableV1, Arc<Slot>> for State {
    fn event(
        _: &mut Self,
        _: &ZkdeScreencastStreamUnstableV1,
        event: zkde_screencast_stream_unstable_v1::Event,
        slot: &Arc<Slot>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let result = match event {
            zkde_screencast_stream_unstable_v1::Event::Created { node } => Ok(node),
            zkde_screencast_stream_unstable_v1::Event::Failed { error } => Err(error),
            zkde_screencast_stream_unstable_v1::Event::Closed => {
                slot.closed.store(true, Ordering::Release);
                Err("KWin closed the screencast".into())
            }
            _ => return,
        };
        let mut node = slot.node.lock().expect("slot");
        if node.is_none() {
            *node = Some(result);
            slot.ready.notify_all();
        }
    }
}

impl Dispatch<OrgKdeKwinFakeInput, ()> for State {
    fn event(
        _: &mut Self,
        _: &OrgKdeKwinFakeInput,
        _: <OrgKdeKwinFakeInput as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// The latest picture a PipeWire stream delivered.
#[derive(Default)]
struct Picture {
    data: Vec<u8>,
    width: usize,
    height: usize,
    stride: usize,
    /// Counts pictures, so a reader knows a new one came.
    serial: u64,
}

#[derive(Default)]
struct Frames {
    picture: Mutex<Picture>,
    arrived: Condvar,
    ended: AtomicBool,
}

/// Reads a PipeWire video node on a thread of its own.
struct PipewireStream {
    frames: Arc<Frames>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl PipewireStream {
    fn open(node: u32) -> Result<Self, String> {
        let frames = Arc::new(Frames::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (started, ready) = std::sync::mpsc::channel();
        let thread = {
            let frames = Arc::clone(&frames);
            let stop = Arc::clone(&stop);
            thread::Builder::new()
                .name("pipewire".into())
                .spawn(move || {
                    let ended = Arc::clone(&frames);
                    if let Err(e) = run_pipewire(node, frames, &stop, &started) {
                        let _ = started.send(Err(e.clone()));
                        eprintln!("pipewire: {e}");
                    }
                    ended.ended.store(true, Ordering::Release);
                    ended.arrived.notify_all();
                })
                .map_err(|e| format!("thread: {e}"))?
        };
        match ready.recv() {
            Ok(Ok(())) => Ok(PipewireStream {
                frames,
                stop,
                thread: Some(thread),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("the PipeWire thread ended".into()),
        }
    }
}

impl Drop for PipewireStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_pipewire(
    node: u32,
    frames: Arc<Frames>,
    stop: &AtomicBool,
    started: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context
        .connect_rc(None)
        .map_err(|e| format!("cannot reach PipeWire: {e}"))?;
    let stream = pw::stream::StreamBox::new(
        &core,
        "windowcast",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(|e| e.to_string())?;
    let _listener = stream
        .add_local_listener_with_user_data(spa::param::video::VideoInfoRaw::default())
        .param_changed(|_, format, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            if let Err(e) = format.parse(param) {
                eprintln!("pipewire: unreadable video format: {e:?}");
            }
        })
        .process(move |stream, format| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let (offset, size, stride) = {
                let chunk = data.chunk();
                (
                    chunk.offset() as usize,
                    chunk.size() as usize,
                    chunk.stride().max(0) as usize,
                )
            };
            let width = format.size().width as usize;
            let height = format.size().height as usize;
            let Some(bytes) = data.data() else { return };
            if width == 0 || height == 0 || size == 0 || offset + size > bytes.len() {
                return;
            }
            let stride = if stride == 0 { width * 4 } else { stride };
            let bytes = &bytes[offset..offset + size];
            if stride * height > bytes.len() {
                return;
            }
            let swap = matches!(
                format.format(),
                spa::param::video::VideoFormat::RGBx | spa::param::video::VideoFormat::RGBA
            );
            let mut picture = frames.picture.lock().expect("picture");
            picture.data.resize(width * height * 4, 0);
            for row in 0..height {
                let from = &bytes[row * stride..row * stride + width * 4];
                let to = &mut picture.data[row * width * 4..(row + 1) * width * 4];
                to.copy_from_slice(from);
                if swap {
                    for pixel in to.as_chunks_mut::<4>().0 {
                        pixel.swap(0, 2);
                    }
                }
            }
            picture.width = width;
            picture.height = height;
            picture.stride = width * 4;
            picture.serial += 1;
            drop(picture);
            frames.arrived.notify_all();
        })
        .register()
        .map_err(|e| e.to_string())?;

    let format = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRA,
            spa::param::video::VideoFormat::RGBx,
            spa::param::video::VideoFormat::RGBA
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle {
                width: 1920,
                height: 1080
            },
            spa::utils::Rectangle {
                width: 1,
                height: 1
            },
            spa::utils::Rectangle {
                width: 8192,
                height: 8192
            }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 60, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction {
                num: 1000,
                denom: 1
            }
        ),
    );
    let bytes: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(format),
    )
    .map_err(|e| format!("{e:?}"))?
    .0
    .into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&bytes).ok_or("format pod")?];
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|e| format!("cannot connect to PipeWire node {node}: {e}"))?;
    let _ = started.send(Ok(()));
    while !stop.load(Ordering::Acquire) {
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(50)));
        if matches!(stream.state(), pw::stream::StreamState::Error(_)) {
            return Err("the PipeWire stream failed".into());
        }
    }
    let _ = stream.disconnect();
    Ok(())
}

/// A KWin screencast: the Wayland stream object and its PipeWire node.
pub struct KwinStream {
    pipewire: PipewireStream,
    stream: ZkdeScreencastStreamUnstableV1,
    slot: Arc<Slot>,
    conn: Connection,
}

impl Drop for KwinStream {
    fn drop(&mut self) {
        self.stream.close();
        let _ = self.conn.flush();
    }
}

/// A `Grabber` over a KWin screencast, keeping a copy of the latest
/// picture for the encoder.
pub(crate) struct KwinGrabber {
    stream: KwinStream,
    seen: u64,
    copy: Vec<u8>,
    size: (usize, usize),
}

impl KwinGrabber {
    pub(crate) fn new(stream: KwinStream) -> Self {
        KwinGrabber {
            stream,
            seen: 0,
            copy: Vec::new(),
            size: (0, 0),
        }
    }
}

impl Grabber for KwinGrabber {
    fn poll(&mut self, timeout: Duration) -> Result<bool, String> {
        let frames = &self.stream.pipewire.frames;
        if self.stream.slot.closed.load(Ordering::Acquire) {
            return Err("KWin ended the screencast (the window closed)".into());
        }
        let mut picture = frames.picture.lock().expect("picture");
        if picture.serial == self.seen {
            if frames.ended.load(Ordering::Acquire) {
                return Err("the PipeWire stream ended".into());
            }
            picture = frames
                .arrived
                .wait_timeout(picture, timeout)
                .expect("picture")
                .0;
        }
        if picture.serial == self.seen {
            return Ok(false);
        }
        self.seen = picture.serial;
        self.copy.clear();
        self.copy.extend_from_slice(&picture.data);
        self.size = (picture.width, picture.height);
        Ok(true)
    }

    fn picture(&mut self) -> Option<Bgra<'_>> {
        (self.size.0 > 0).then(|| Bgra {
            data: &self.copy,
            width: self.size.0,
            height: self.size.1,
            stride: self.size.0 * 4,
        })
    }
}

/// Input through KWin's fake input: positions on the desktop, mapped from
/// the window's picture by its geometry.
struct Keys {
    typeable: HashMap<char, (u32, bool)>,
}

impl Keys {
    fn new() -> Self {
        let mut typeable = HashMap::new();
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        if let Some(keymap) = xkb::Keymap::new_from_names(
            &context,
            "",
            "",
            "us",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        ) {
            let (min, max) = (keymap.min_keycode().raw(), keymap.max_keycode().raw());
            for code in min..=max {
                for (level, shift) in [(0, false), (1, true)] {
                    for sym in keymap.key_get_syms_by_level(xkb::Keycode::new(code), 0, level) {
                        if let Some(c) = char::from_u32(xkb::keysym_to_utf32(*sym)) {
                            if c != '\0' && code >= 8 {
                                typeable.entry(c).or_insert((code - 8, shift));
                            }
                        }
                    }
                }
            }
        }
        Keys { typeable }
    }
}

const KEY_LEFTSHIFT: u32 = 42;

fn button_code(button: PointerButton) -> u32 {
    match button {
        PointerButton::Left => 0x110,
        PointerButton::Right => 0x111,
        PointerButton::Middle => 0x112,
        PointerButton::Back => 0x113,
        PointerButton::Forward => 0x114,
    }
}

/// The host's `WindowSource` under KDE Plasma.
pub struct KdeSource {
    kwin: Arc<Kwin>,
    options: RwLock<Options>,
    keys: Keys,
    clipboard: crate::clipboard::DisplayClipboard,
}

impl KdeSource {
    /// `Err` when this is not a KWin session that lets the agent in.
    pub fn new(options: Options) -> Result<Self, String> {
        Ok(KdeSource {
            kwin: Kwin::connect()?,
            options: RwLock::new(options),
            keys: Keys::new(),
            clipboard: Default::default(),
        })
    }

    pub fn set_options(&self, options: Options) {
        *self.options.write().expect("options") = options;
    }

    fn options(&self) -> Options {
        self.options.read().expect("options").clone()
    }

    /// A picture position of `window` (or a whole display) on the desktop.
    fn place(&self, window: WindowId, x: f32, y: f32) -> Option<(f64, f64)> {
        let (wx, wy, ww, wh) = match window.display_index() {
            Some(index) => {
                let (x, y, w, h) = self.kwin.displays().get(usize::from(index))?.logical;
                (x, y, w.max(0) as u32, h.max(0) as u32)
            }
            None => self.kwin.window(window)?.1.geometry,
        };
        Some((
            f64::from(wx) + f64::from(x.clamp(0.0, 1.0)) * f64::from(ww),
            f64::from(wy) + f64::from(y.clamp(0.0, 1.0)) * f64::from(wh),
        ))
    }

    fn focus(&self, window: WindowId) -> bool {
        // On a whole display, keys go wherever KWin's focus is.
        if window.display_index().is_some() {
            return true;
        }
        match self.kwin.window(window) {
            Some((proxy, w)) => {
                if w.state & ACTIVE == 0 {
                    self.kwin.activate(&proxy);
                }
                true
            }
            None => false,
        }
    }
}

impl WindowSource for KdeSource {
    fn clipboard(&self) -> Option<(u64, String)> {
        self.clipboard.text(self.options().clipboard)
    }

    fn set_clipboard(&self, text: &str) {
        self.clipboard.set_text(self.options().clipboard, text);
    }

    fn list_windows(&self) -> Vec<WindowInfo> {
        let displays = self.kwin.displays();
        let several = displays.len() > 1;
        let displays = displays
            .into_iter()
            .enumerate()
            .map(|(index, d)| WindowInfo {
                id: WindowId::display(index as u8),
                title: display_title(&d, index, several),
                app_id: "display".into(),
                width: d.logical.2.max(0) as u32,
                height: d.logical.3.max(0) as u32,
                focused: false,
                content: windowcast_protocol::ContentHint::General,
                owner: None,
                kind: WindowKind::Display,
                position: Some((d.logical.0, d.logical.1)),
            });
        self.kwin
            .windows()
            .into_iter()
            .map(|w| WindowInfo {
                id: window_id(&w.uuid),
                content: selection::classify(&w.app_id, &w.title),
                title: w.title,
                app_id: w.app_id,
                width: w.geometry.2,
                height: w.geometry.3,
                focused: w.state & ACTIVE != 0,
                owner: None,
                kind: WindowKind::Normal,
                position: Some((w.geometry.0, w.geometry.1)),
            })
            .chain(displays)
            .collect()
    }

    fn encoders(&self) -> Vec<VideoCodec> {
        vec![VideoCodec::H264]
    }

    fn backends(&self) -> Vec<BackendKind> {
        vec![BackendKind::Native, BackendKind::Desktop]
    }

    fn open(&self, window: WindowId, _codec: VideoCodec) -> Result<Box<dyn FrameSource>, String> {
        let stream = match window.display_index() {
            Some(index) => self.kwin.stream_output(usize::from(index))?,
            None => {
                let (_, w) = self.kwin.window(window).ok_or("no such window")?;
                self.kwin.stream_window(&w.uuid)?
            }
        };
        Ok(Box::new(WindowStream::new(
            KwinGrabber::new(stream),
            &self.options(),
        )))
    }

    fn open_desktop(
        &self,
        window: WindowId,
        codec: VideoCodec,
    ) -> Result<Box<dyn FrameSource>, String> {
        if window.display_index().is_some() {
            return self.open(window, codec);
        }
        let (_, w) = self.kwin.window(window).ok_or("no such window")?;
        let stream = self.kwin.stream_region(w.geometry)?;
        Ok(Box::new(WindowStream::new(
            KwinGrabber::new(stream),
            &self.options(),
        )))
    }

    fn open_audio(
        &self,
        window: WindowId,
    ) -> Option<Result<Box<dyn windowcast_host::audio::AudioSource>, String>> {
        // A whole display's sound is the desktop's: not captured yet.
        let (_, w) = self.kwin.window(window)?;
        if w.pid == 0 {
            return None;
        }
        Some(Ok(Box::new(crate::audio::WindowAudio::for_process(w.pid))))
    }

    fn open_display_audio(
        &self,
        window: WindowId,
    ) -> Option<Result<Box<dyn windowcast_host::audio::AudioSource>, String>> {
        let index = usize::from(window.display_index()?);
        if index >= self.kwin.displays().len() {
            return None;
        }
        Some(crate::audio::DesktopAudio::open().map(|audio| Box::new(audio) as _))
    }

    fn microphone(
        &self,
    ) -> Option<Result<Box<dyn windowcast_host::audio::MicrophoneSink>, String>> {
        Some(crate::microphone::LinuxMicrophone::open().map(|mic| Box::new(mic) as _))
    }

    fn gamepads(&self) -> Option<Result<Box<dyn windowcast_host::gamepad::GamepadSink>, String>> {
        Some(crate::gamepad::LinuxPads::open().map(|pads| Box::new(pads) as _))
    }

    fn accepts_remote_input(&self) -> bool {
        self.kwin.fake_input.is_some()
    }

    fn input(&self, event: &InputEvent, focus: Option<WindowId>) {
        let Some(fake) = &self.kwin.fake_input else {
            return;
        };
        match event {
            InputEvent::PointerMove { window, x, y } => {
                if let Some((x, y)) = self.place(*window, *x, *y) {
                    fake.pointer_motion_absolute(x, y);
                }
            }
            InputEvent::PointerButton {
                window,
                button,
                pressed,
            } => {
                if *pressed {
                    self.focus(*window);
                }
                fake.button(button_code(*button), u32::from(*pressed));
            }
            InputEvent::PointerScroll { dx, dy, .. } => {
                // Wheel notches as 15 units each, content up for a positive dy.
                if *dy != 0.0 {
                    fake.axis(0, -f64::from(*dy) * 15.0);
                }
                if *dx != 0.0 {
                    fake.axis(1, f64::from(*dx) * 15.0);
                }
            }
            InputEvent::Key { keycode, pressed } => {
                if focus.is_some_and(|window| self.focus(window)) {
                    fake.keyboard_key(*keycode, u32::from(*pressed));
                }
            }
            InputEvent::Text { text } => {
                if !focus.is_some_and(|window| self.focus(window)) {
                    return;
                }
                for c in text.chars() {
                    let Some(&(code, shift)) = self.keys.typeable.get(&c) else {
                        continue;
                    };
                    if shift {
                        fake.keyboard_key(KEY_LEFTSHIFT, 1);
                    }
                    fake.keyboard_key(code, 1);
                    fake.keyboard_key(code, 0);
                    if shift {
                        fake.keyboard_key(KEY_LEFTSHIFT, 0);
                    }
                }
            }
            InputEvent::Touch {
                window,
                id,
                x,
                y,
                phase,
            } => {
                let Some((x, y)) = self.place(*window, *x, *y) else {
                    return;
                };
                match phase {
                    TouchPhase::Start => {
                        self.focus(*window);
                        fake.touch_down(*id, x, y);
                    }
                    TouchPhase::Move => fake.touch_motion(*id, x, y),
                    TouchPhase::End => fake.touch_up(*id),
                    TouchPhase::Cancel => fake.touch_cancel(),
                }
                fake.touch_frame();
            }
            // Gamepads go through `gamepads()`.
            InputEvent::Gamepad { .. } | InputEvent::GamepadGone { .. } => {}
        }
        let _ = self.kwin.conn.flush();
    }
}

/// "Whole desktop", or with several displays, which one.
fn display_title(display: &Display, index: usize, several: bool) -> String {
    if !several {
        return "Whole desktop".into();
    }
    let name = if display.description.is_empty() {
        display.name.as_str()
    } else {
        display.description.as_str()
    };
    if name.is_empty() {
        format!("Display {}", index + 1)
    } else {
        format!("Display {}: {name}", index + 1)
    }
}
