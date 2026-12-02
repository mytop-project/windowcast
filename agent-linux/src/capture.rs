//! Capture with `ext-image-copy-capture-v1`: one window by its toplevel
//! (the `ext_foreign_toplevel_image_capture_source_manager_v1` source), or,
//! for the desktop backend, the whole output a window is on with the
//! window's rectangle (from sway) cut out of each picture, or one whole
//! output (`Capture::output`): a monitor, uncropped, with no window and no
//! sway involved (the whole-desktop path, mytop-project/tracker#112). Pictures land in
//! a shared-memory buffer as BGRA; each capture is its own Wayland
//! connection on the stream's thread.

use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{ftruncate, memfd_create, MemfdFlags};
use rustix::mm::{mmap, munmap, MapFlags, ProtFlags};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{delegate_dispatch, Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
    ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use windowcast_host::video::Bgra;
use windowcast_protocol::{selection, WindowId, WindowInfo};

use crate::display;
use crate::sway::{self, Sway};
use crate::toplevels::{self, Toplevels};

type Result<T> = std::result::Result<T, String>;

#[derive(Default)]
struct BufferConstraints {
    size: Option<(u32, u32)>,
    formats: Vec<wl_shm::Format>,
}

/// What the session and the frame in flight have said.
#[derive(Default)]
struct State {
    toplevels: Toplevels,
    /// wl_output name events, by object.
    outputs: Vec<(wl_output::WlOutput, Option<String>)>,
    pending_constraints: BufferConstraints,
    constraints: Option<BufferConstraints>,
    stopped: bool,
    ready: bool,
    transform: Option<WEnum<wl_output::Transform>>,
    failed: Option<WEnum<ext_image_copy_capture_frame_v1::FailureReason>>,
}

impl AsMut<Toplevels> for State {
    fn as_mut(&mut self) -> &mut Toplevels {
        &mut self.toplevels
    }
}

delegate_dispatch!(State: [ExtForeignToplevelListV1: ()] => Toplevels);
delegate_dispatch!(State: [ExtForeignToplevelHandleV1: ()] => Toplevels);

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

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            if let Some(entry) = state.outputs.iter_mut().find(|(o, _)| o == proxy) {
                entry.1 = Some(name);
            }
        }
    }
}

macro_rules! ignore_events {
    ($($proxy:ty),*) => {$(
        impl Dispatch<$proxy, ()> for State {
            fn event(
                _: &mut Self,
                _: &$proxy,
                _: <$proxy as wayland_client::Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}

ignore_events!(
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    ExtImageCopyCaptureManagerV1,
    ExtForeignToplevelImageCaptureSourceManagerV1,
    ExtOutputImageCaptureSourceManagerV1,
    ExtImageCaptureSourceV1
);

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::BufferSize { width, height } => {
                state.pending_constraints.size = Some((width, height));
            }
            Event::ShmFormat {
                format: WEnum::Value(format),
            } => state.pending_constraints.formats.push(format),
            // The protocol allows size and format events in either order.
            Event::Done => {
                state.constraints = Some(std::mem::take(&mut state.pending_constraints));
            }
            Event::Stopped => state.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_frame_v1::Event::Transform { transform } => {
                state.transform = Some(transform);
            }
            ext_image_copy_capture_frame_v1::Event::Ready => state.ready = true,
            ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                state.failed = Some(reason)
            }
            _ => {}
        }
    }
}

/// A shared-memory buffer the compositor copies pictures into.
struct Buffer {
    _fd: OwnedFd,
    map: *mut core::ffi::c_void,
    len: usize,
    pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
    width: usize,
    height: usize,
    format: wl_shm::Format,
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
        unsafe {
            let _ = munmap(self.map, self.len);
        }
    }
}

/// What a capture cuts out of its pictures: nothing (a window's own
/// capture), or one window's rectangle on its output (the desktop backend).
enum Cut {
    Whole,
    Window {
        sway: Sway,
        identifier: String,
        output: String,
    },
}

type Crop = (usize, usize, usize, usize);

impl Cut {
    fn rectangle(&mut self, width: usize, height: usize) -> Option<Crop> {
        match self {
            Self::Whole => Some((0, 0, width, height)),
            Self::Window {
                sway,
                identifier,
                output,
            } => cut_rect(sway, identifier, output, width, height),
        }
    }
}

pub struct Capture {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    shm: wl_shm::WlShm,
    _list: Option<ExtForeignToplevelListV1>,
    session: ExtImageCopyCaptureSessionV1,
    _source: ExtImageCaptureSourceV1,
    target: Target,
    /// The next capture target. The compositor owns its writes until Ready.
    /// Both buffers are absent while waiting for replacement constraints.
    back: Option<Buffer>,
    /// A completed picture that is never attached to an in-flight frame.
    front: Option<Buffer>,
    front_crop: Option<Crop>,
    pending_crop: Option<Crop>,
    constraints_deadline: Option<Instant>,
    frame: Option<ExtImageCopyCaptureFrameV1>,
    cut: Cut,
    /// Captures a whole output rather than a window: there is no toplevel to
    /// track, and the target is that output's name.
    whole_output: bool,
}

/// Identity on this listing connection, pinned to the compositor generation
/// on which it was opened. A later object or display is never substituted.
struct Target {
    generation: Option<u64>,
    object: u32,
    identifier: String,
}

// The connection and its objects are only used from the stream's thread
// after the move; the raw map pointer is owned by `Buffer`.
unsafe impl Send for Capture {}

fn wayland(e: impl std::fmt::Display) -> String {
    format!("wayland: {e}")
}

impl Capture {
    /// Captures the window `window` names.
    pub fn window(window: WindowId) -> Result<Self> {
        let generation = display::generation();
        let conn = display::connect().map_err(wayland)?;
        Self::open(conn, Some(generation), Some(window), false)
    }

    /// Captures the output `window` is on and cuts the window out (needs
    /// sway, for where the window is).
    pub fn desktop(window: WindowId) -> Result<Self> {
        let generation = display::generation();
        let conn = display::connect().map_err(wayland)?;
        Self::open(conn, Some(generation), Some(window), true)
    }

    /// Captures one whole output (a monitor) with no cropping: `name` is the
    /// output's `wl_output` name (`DP-1`), or `None` when the compositor has
    /// exactly one output. With several outputs and no name this fails and
    /// lists them: no output is ever picked on the caller's behalf and
    /// then called "the desktop".
    pub fn output(name: Option<&str>) -> Result<Self> {
        let generation = display::generation();
        let conn = display::connect().map_err(wayland)?;
        Self::open_output(conn, Some(generation), name)
    }

    /// The names of the outputs on the compositor the agent serves, in the
    /// order the compositor announced them. An output without a name is not
    /// listed (and cannot be chosen by name).
    pub fn output_names() -> Result<Vec<String>> {
        let conn = display::connect().map_err(wayland)?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(wayland)?;
        let qh = queue.handle();
        let mut state = State::default();
        bind_outputs(&globals, &qh, &mut state);
        queue.roundtrip(&mut state).map_err(wayland)?;
        queue.roundtrip(&mut state).map_err(wayland)?;
        Ok(state
            .outputs
            .into_iter()
            .filter_map(|(_, name)| name)
            .collect())
    }

    fn open_output(
        conn: Connection,
        generation: Option<u64>,
        wanted: Option<&str>,
    ) -> Result<Self> {
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(wayland)?;
        let qh = queue.handle();
        let manager: ExtImageCopyCaptureManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| "the compositor has no ext_image_copy_capture_manager_v1".to_owned())?;
        let shm: wl_shm::WlShm = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| "the compositor has no wl_shm".to_owned())?;
        let sources: ExtOutputImageCaptureSourceManagerV1 =
            globals.bind(&qh, 1..=1, ()).map_err(|_| {
                "the compositor has no ext_output_image_capture_source_manager_v1".to_owned()
            })?;
        let mut state = State::default();
        bind_outputs(&globals, &qh, &mut state);
        // The outputs' names.
        for _ in 0..2 {
            queue.roundtrip(&mut state).map_err(wayland)?;
        }
        let names: Vec<Option<&str>> = state.outputs.iter().map(|(_, n)| n.as_deref()).collect();
        let index = select_output(&names, wanted)?;
        let (output, name) = &state.outputs[index];
        let name = name.clone().unwrap_or_default();
        let source = sources.create_source(output, &qh, ());
        let session = manager.create_session(
            &source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &qh,
            (),
        );
        let mut capture = Capture {
            conn,
            queue,
            state,
            shm,
            _list: None,
            session,
            _source: source,
            target: Target {
                generation,
                object: 0,
                identifier: name,
            },
            back: None,
            front: None,
            front_crop: None,
            pending_crop: None,
            constraints_deadline: None,
            frame: None,
            cut: Cut::Whole,
            whole_output: true,
        };
        capture.wait_for_constraints()?;
        Ok(capture)
    }

    /// The size of the pictures this capture produces, once it has buffers.
    pub fn picture_size(&self) -> Option<(usize, usize)> {
        self.front
            .as_ref()
            .or(self.back.as_ref())
            .map(|buffer| (buffer.width, buffer.height))
    }

    /// Consumes a private Wayland socket on which the compositor grants
    /// capture of exactly one window. Uses that socket for both discovery
    /// and capture. A closed grant is never reopened on another display.
    pub fn granted_window(socket: UnixStream) -> Result<(WindowInfo, Self)> {
        let conn = Connection::from_socket(socket).map_err(wayland)?;
        let mut capture = Self::open(conn, None, None, false)?;
        if !capture.grant_alive() {
            return Err("the compositor revoked the capture grant during startup".into());
        }
        let target = capture
            .state
            .toplevels
            .by_object
            .get(&capture.target.object)
            .ok_or("the granted window closed during capture setup")?;
        let buffer = capture.back.as_ref().ok_or("no capture buffer")?;
        let window = WindowInfo {
            id: toplevels::window_id(&target.identifier),
            content: selection::classify(&target.app_id, &target.title),
            title: target.title.clone(),
            app_id: target.app_id.clone(),
            width: buffer.width as u32,
            height: buffer.height as u32,
            focused: target.focused,
            owner: None,
            kind: windowcast_protocol::WindowKind::Normal,
            position: None,
        };
        Ok((window, capture))
    }

    pub(crate) fn grant_alive(&mut self) -> bool {
        self.dispatch(Duration::ZERO).is_ok() && self.require_target().is_ok()
    }

    fn open(
        conn: Connection,
        generation: Option<u64>,
        window: Option<WindowId>,
        desktop: bool,
    ) -> Result<Self> {
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(wayland)?;
        let qh = queue.handle();
        let list: ExtForeignToplevelListV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| "the compositor has no ext_foreign_toplevel_list_v1".to_owned())?;
        let manager: ExtImageCopyCaptureManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| "the compositor has no ext_image_copy_capture_manager_v1".to_owned())?;
        let shm: wl_shm::WlShm = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| "the compositor has no wl_shm".to_owned())?;
        let mut state = State::default();
        if desktop {
            bind_outputs(&globals, &qh, &mut state);
        }
        // The toplevels (and their identifiers), and the outputs' names.
        for _ in 0..2 {
            queue.roundtrip(&mut state).map_err(wayland)?;
        }
        let mut matches = state.toplevels.by_object.iter().filter(|(_, target)| {
            !target.closed
                && window.is_none_or(|id| {
                    !target.identifier.is_empty() && toplevels::window_id(&target.identifier) == id
                })
        });
        let (object, identifier) = matches
            .next()
            .map(|(object, t)| (*object, t.identifier.clone()))
            .ok_or_else(|| "no such window".to_owned())?;
        if identifier.is_empty() || matches.next().is_some() {
            return Err("the capture connection did not identify exactly one window".into());
        }

        let (source, cut) = if desktop {
            let mut sway =
                Sway::connect().ok_or("the desktop backend needs sway (no $SWAYSOCK)")?;
            let placed = sway
                .windows()
                .map_err(|e| format!("sway: {e}"))?
                .into_iter()
                .find(|w| w.identifier == identifier)
                .ok_or("sway does not know this window")?;
            let output = state
                .outputs
                .iter()
                .find(|(_, name)| name.as_deref() == Some(placed.output.as_str()))
                .map(|(output, _)| output.clone())
                .ok_or("the window's output is not on this connection")?;
            let sources: ExtOutputImageCaptureSourceManagerV1 =
                globals.bind(&qh, 1..=1, ()).map_err(|_| {
                    "the compositor has no ext_output_image_capture_source_manager_v1".to_owned()
                })?;
            (
                sources.create_source(&output, &qh, ()),
                Cut::Window {
                    sway,
                    identifier: identifier.clone(),
                    output: placed.output,
                },
            )
        } else {
            let sources: ExtForeignToplevelImageCaptureSourceManagerV1 =
                globals.bind(&qh, 1..=1, ()).map_err(|_| {
                    "the compositor cannot capture single windows (no ext_foreign_toplevel_image_capture_source_manager_v1)".to_owned()
                })?;
            let handle = state.toplevels.handles[&object].clone();
            (sources.create_source(&handle, &qh, ()), Cut::Whole)
        };
        let session = manager.create_session(
            &source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &qh,
            (),
        );
        let mut capture = Capture {
            conn,
            queue,
            state,
            shm,
            _list: Some(list),
            session,
            _source: source,
            target: Target {
                generation,
                object,
                identifier,
            },
            back: None,
            front: None,
            front_crop: None,
            pending_crop: None,
            constraints_deadline: None,
            frame: None,
            cut,
            whole_output: false,
        };
        capture.wait_for_constraints()?;
        Ok(capture)
    }

    fn wait_for_constraints(&mut self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.state.constraints.is_none() {
            self.require_target()?;
            if Instant::now() >= deadline {
                return Err("the compositor sent no buffer constraints".into());
            }
            self.dispatch(Duration::from_millis(100))?;
        }
        self.require_target()?;
        let constraints = self
            .state
            .constraints
            .take()
            .ok_or("no buffer constraints")?;
        self.allocate(constraints)
    }

    fn require_target(&self) -> Result<()> {
        if self
            .target
            .generation
            .is_some_and(|generation| generation != display::generation())
        {
            return Err("the compositor session changed".into());
        }
        if self.whole_output {
            return if self.state.stopped {
                Err("the output went away".into())
            } else {
                Ok(())
            };
        }
        let current = self.state.toplevels.by_object.get(&self.target.object);
        if self.state.stopped
            || !current.is_some_and(|t| !t.closed && t.identifier == self.target.identifier)
        {
            return Err("the window went away".into());
        }
        Ok(())
    }

    /// A buffer at the session's size in a format we read (XRGB or ARGB,
    /// both BGRA bytes in memory).
    fn allocate(&mut self, constraints: BufferConstraints) -> Result<()> {
        let (width, height) = constraints.size.ok_or("no buffer size")?;
        let format = pick_format(&constraints.formats)
            .ok_or("the compositor offers no 32-bit RGB shared-memory format")?;
        self.back = None;
        self.front = None;
        self.back = Some(self.new_buffer(width as usize, height as usize, format)?);
        Ok(())
    }

    fn new_buffer(&self, width: usize, height: usize, format: wl_shm::Format) -> Result<Buffer> {
        // wl_shm takes signed 32-bit sizes and strides.
        let len = buffer_bytes(width, height)
            .ok_or("the compositor's buffer size is outside wl_shm limits")?;
        let fd = memfd_create("windowcast-capture", MemfdFlags::CLOEXEC)
            .map_err(|e| format!("memfd: {e}"))?;
        ftruncate(&fd, len as u64).map_err(|e| format!("memfd size: {e}"))?;
        let map = unsafe {
            mmap(
                std::ptr::null_mut(),
                len,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &fd,
                0,
            )
        }
        .map_err(|e| format!("mmap: {e}"))?;
        let qh = self.queue.handle();
        let pool = self.shm.create_pool(fd.as_fd(), len as i32, &qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            (width * 4) as i32,
            format,
            &qh,
            (),
        );
        Ok(Buffer {
            _fd: fd,
            map,
            len,
            pool,
            buffer,
            width,
            height,
            format,
        })
    }

    /// Reads and dispatches events, waiting up to `timeout` for some.
    fn dispatch(&mut self, timeout: Duration) -> Result<()> {
        let dispatched = self
            .queue
            .dispatch_pending(&mut self.state)
            .map_err(wayland)?;
        self.conn.flush().map_err(wayland)?;
        if dispatched > 0 {
            return Ok(());
        }
        if let Some(guard) = self.queue.prepare_read() {
            let fd = guard.connection_fd();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            let timespec = Timespec {
                tv_sec: timeout.as_secs() as _,
                tv_nsec: timeout.subsec_nanos() as _,
            };
            let ready = match poll(&mut fds, Some(&timespec)) {
                Ok(ready) => ready,
                Err(rustix::io::Errno::INTR) => 0,
                Err(error) => return Err(format!("poll: {error}")),
            };
            if ready > 0 {
                guard.read().map_err(wayland)?;
            }
        }
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(wayland)?;
        Ok(())
    }

    /// Waits up to `timeout` for a new picture: true when one arrived. The
    /// compositor may wait for damage after the first frame. The completed
    /// picture remains available even while the next capture is pending.
    /// Fails when the window went away.
    pub fn poll(&mut self, timeout: Duration) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            self.require_target()?;
            if self.frame.is_none() {
                if let Some(constraints) = self.state.constraints.take() {
                    self.allocate(constraints)?;
                    self.constraints_deadline = None;
                }
                if self.back.is_none() {
                    if let Some(front) = self.front.as_ref() {
                        self.back =
                            Some(self.new_buffer(front.width, front.height, front.format)?);
                    }
                }
                if let Some(buffer) = self.back.as_ref() {
                    self.pending_crop = self.cut.rectangle(buffer.width, buffer.height);
                    if self.pending_crop.is_some() {
                        let qh = self.queue.handle();
                        let frame = self.session.create_frame(&qh, ());
                        frame.attach_buffer(&buffer.buffer);
                        frame.damage_buffer(0, 0, buffer.width as i32, buffer.height as i32);
                        frame.capture();
                        self.state.ready = false;
                        self.state.transform = None;
                        self.state.failed = None;
                        self.frame = Some(frame);
                    } else {
                        self.front_crop = None;
                    }
                }
            }
            let now = Instant::now();
            let wake_at = if let Some(constraints_deadline) = self.constraints_deadline {
                if now >= constraints_deadline {
                    return Err("the compositor sent no replacement buffer constraints".into());
                }
                deadline.min(constraints_deadline)
            } else {
                deadline
            };
            let left = wake_at.saturating_duration_since(now);
            self.dispatch(left)?;
            // A close and a ready frame can both arrive in one dispatch.
            self.require_target()?;
            if std::mem::take(&mut self.state.ready) {
                if let Some(frame) = self.frame.take() {
                    frame.destroy();
                }
                // Constraints may change in the same batch as this frame's Ready.
                // Retry with the new buffers before exposing another picture.
                let crop = self.pending_crop.take();
                if self.state.constraints.is_none()
                    && !transform_allowed(
                        self.state.transform,
                        matches!(&self.cut, Cut::Window { .. }),
                    )
                {
                    self.front_crop = None;
                    return Err(if self.whole_output {
                        "the output is rotated or flipped; its capture buffer is transformed".into()
                    } else {
                        "Sway desktop crop requires an untransformed capture buffer".into()
                    });
                }
                if self.state.constraints.is_none()
                    && crop.is_some()
                    && self.back.as_ref().is_some_and(|buffer| {
                        self.cut.rectangle(buffer.width, buffer.height) == crop
                    })
                {
                    std::mem::swap(&mut self.front, &mut self.back);
                    self.front_crop = crop;
                    return Ok(true);
                }
                self.front_crop = None;
            }
            if let Some(reason) = self.state.failed.take() {
                if let Some(frame) = self.frame.take() {
                    frame.destroy();
                }
                match reason {
                    WEnum::Value(ext_image_copy_capture_frame_v1::FailureReason::Stopped) => {
                        return Err("the window went away".into())
                    }
                    // A resize may already have supplied new constraints
                    // in the same dispatch as the failed frame.
                    WEnum::Value(
                        ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints,
                    ) => {
                        self.front = None;
                        self.back = None;
                        self.constraints_deadline = Some(Instant::now() + Duration::from_secs(5));
                    }
                    _ => {}
                }
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
        }
    }

    /// The latest picture, if one arrived (and for the desktop backend,
    /// the window's part of it).
    pub fn picture(&mut self) -> Option<Bgra<'_>> {
        if self.require_target().is_err() || self.state.constraints.is_some() {
            return None;
        }
        let buffer = self.front.as_ref()?;
        let data = unsafe { std::slice::from_raw_parts(buffer.map as *const u8, buffer.len) };
        let stride = buffer.width * 4;
        let (left, top, width, height) = self.front_crop?;
        if self.cut.rectangle(buffer.width, buffer.height) != self.front_crop {
            self.front_crop = None;
            return None;
        }
        Some(Bgra {
            data: &data[top * stride + left * 4..],
            width,
            height,
            stride,
        })
    }
}

/// Binds every `wl_output` new enough to report its name (version 4).
fn bind_outputs(
    globals: &wayland_client::globals::GlobalList,
    qh: &QueueHandle<State>,
    state: &mut State,
) {
    for global in globals.contents().clone_list() {
        if global.interface == "wl_output" && global.version >= 4 {
            let output: wl_output::WlOutput = globals.registry().bind(global.name, 4, qh, ());
            state.outputs.push((output, None));
        }
    }
}

/// Which output a whole-output capture takes: the one named `wanted`, or
/// the only one when `wanted` is `None`. Never a guess among several.
fn select_output(names: &[Option<&str>], wanted: Option<&str>) -> Result<usize> {
    let listed = || {
        let named: Vec<&str> = names.iter().flatten().copied().collect();
        if named.is_empty() {
            "none have names".to_owned()
        } else {
            named.join(", ")
        }
    };
    match wanted {
        Some(wanted) => names
            .iter()
            .position(|name| *name == Some(wanted))
            .ok_or_else(|| format!("no output named {wanted:?} (outputs: {})", listed())),
        None => match names {
            [] => Err("the compositor has no output".into()),
            [_] => Ok(0),
            _ => Err(format!(
                "several outputs and none chosen (outputs: {})",
                listed()
            )),
        },
    }
}

/// Whether a picture with this transform event may be used. A window cut
/// out of sway's output needs the buffer untransformed (`strict`: the event
/// must say so). A whole output accepts a missing event but never one that
/// reports a rotation or flip, which would stream a sideways monitor.
fn transform_allowed(transform: Option<WEnum<wl_output::Transform>>, strict: bool) -> bool {
    match transform {
        Some(WEnum::Value(wl_output::Transform::Normal)) => true,
        None => !strict,
        Some(_) => false,
    }
}

/// The 32-bit RGB shared-memory format to capture in: XRGB, else ARGB
/// (both BGRA bytes in memory).
fn pick_format(offered: &[wl_shm::Format]) -> Option<wl_shm::Format> {
    [wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888]
        .into_iter()
        .find(|format| offered.contains(format))
}

/// The byte size of a 4-byte-per-pixel buffer, if wl_shm can take it.
fn buffer_bytes(width: usize, height: usize) -> Option<usize> {
    width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .filter(|&bytes| bytes > 0 && bytes <= i32::MAX as usize)
}

/// The window's rectangle inside its output's picture (`width` by
/// `height`, which may be scaled from the output's layout size).
fn cut_rect(
    sway: &mut Sway,
    identifier: &str,
    output: &str,
    width: usize,
    height: usize,
) -> Option<Crop> {
    let window = sway
        .windows()
        .ok()?
        .into_iter()
        .find(|w| w.identifier == identifier && w.output == output)?;
    let screen: sway::Rect = sway
        .outputs()
        .ok()?
        .into_iter()
        .find(|(name, _)| name == output)?
        .1;
    crop_rect(
        (
            window.rect.x,
            window.rect.y,
            window.rect.width,
            window.rect.height,
        ),
        (screen.x, screen.y, screen.width, screen.height),
        width,
        height,
    )
}

/// `window`'s (x, y, width, height) inside the picture of `screen`'s layout
/// rectangle, scaled to a picture of `width` by `height`, clamped to it.
/// `None` for an empty screen or a part under two pixels either way.
fn crop_rect(
    window: (i32, i32, i32, i32),
    screen: (i32, i32, i32, i32),
    width: usize,
    height: usize,
) -> Option<Crop> {
    if screen.2 <= 0 || screen.3 <= 0 {
        return None;
    }
    let scale_x = width as f64 / f64::from(screen.2);
    let scale_y = height as f64 / f64::from(screen.3);
    let clamp = |v: f64, limit: usize| (v.max(0.0) as usize).min(limit);
    let x = f64::from(window.0) - f64::from(screen.0);
    let y = f64::from(window.1) - f64::from(screen.1);
    let left = clamp(x * scale_x, width);
    let top = clamp(y * scale_y, height);
    let right = clamp((x + f64::from(window.2)) * scale_x, width);
    let bottom = clamp((y + f64::from(window.3)) * scale_y, height);
    (right >= left + 2 && bottom >= top + 2).then(|| (left, top, right - left, bottom - top))
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(frame) = self.frame.take() {
            frame.destroy();
        }
        self.session.destroy();
        let _ = self.conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names<'a>(list: &[&'a str]) -> Vec<Option<&'a str>> {
        list.iter().map(|n| Some(*n)).collect()
    }

    #[test]
    fn one_output_is_chosen_without_a_name() {
        assert_eq!(select_output(&names(&["DP-1"]), None), Ok(0));
    }

    #[test]
    fn several_outputs_are_never_guessed() {
        let error = select_output(&names(&["DP-1", "HDMI-A-1"]), None).unwrap_err();
        assert!(
            error.contains("DP-1") && error.contains("HDMI-A-1"),
            "{error}"
        );
    }

    #[test]
    fn an_output_is_chosen_by_exact_name() {
        let outputs = names(&["DP-1", "HDMI-A-1", "DP-10"]);
        assert_eq!(select_output(&outputs, Some("HDMI-A-1")), Ok(1));
        assert_eq!(select_output(&outputs, Some("DP-10")), Ok(2));
        // A prefix or another case is a different output.
        assert!(select_output(&outputs, Some("DP-")).is_err());
        assert!(select_output(&outputs, Some("dp-1")).is_err());
    }

    #[test]
    fn a_missing_output_names_the_ones_there_are() {
        let error = select_output(&names(&["DP-1"]), Some("DP-2")).unwrap_err();
        assert!(error.contains("DP-2") && error.contains("DP-1"), "{error}");
    }

    #[test]
    fn no_outputs_is_an_error() {
        assert!(select_output(&[], None).is_err());
        assert!(select_output(&[], Some("DP-1")).is_err());
    }

    #[test]
    fn an_unnamed_output_cannot_be_chosen_by_name() {
        let outputs = [None, Some("DP-1")];
        assert_eq!(select_output(&outputs, Some("DP-1")), Ok(1));
        // Two outputs, one unnamed: still no guessing.
        assert!(select_output(&outputs, None).is_err());
        // A lone unnamed output is the one output there is.
        assert_eq!(select_output(&[None], None), Ok(0));
    }

    #[test]
    fn a_whole_output_refuses_a_rotated_or_flipped_buffer() {
        use wl_output::Transform;
        assert!(transform_allowed(
            Some(WEnum::Value(Transform::Normal)),
            false
        ));
        assert!(transform_allowed(None, false));
        assert!(!transform_allowed(
            Some(WEnum::Value(Transform::_90)),
            false
        ));
        assert!(!transform_allowed(
            Some(WEnum::Value(Transform::Flipped)),
            false
        ));
        assert!(!transform_allowed(Some(WEnum::Unknown(99)), false));
    }

    #[test]
    fn a_sway_crop_needs_the_transform_event_to_say_normal() {
        use wl_output::Transform;
        assert!(transform_allowed(
            Some(WEnum::Value(Transform::Normal)),
            true
        ));
        assert!(!transform_allowed(None, true));
        assert!(!transform_allowed(
            Some(WEnum::Value(Transform::_270)),
            true
        ));
    }

    #[test]
    fn xrgb_is_preferred_over_argb() {
        use wl_shm::Format;
        assert_eq!(
            pick_format(&[Format::Argb8888, Format::Xrgb8888]),
            Some(Format::Xrgb8888)
        );
        assert_eq!(pick_format(&[Format::Argb8888]), Some(Format::Argb8888));
        assert_eq!(pick_format(&[Format::Rgb565, Format::Xbgr8888]), None);
        assert_eq!(pick_format(&[]), None);
    }

    #[test]
    fn buffer_sizes_stay_inside_wl_shm_limits() {
        assert_eq!(buffer_bytes(1920, 1080), Some(1920 * 1080 * 4));
        assert_eq!(buffer_bytes(0, 1080), None);
        assert_eq!(buffer_bytes(1920, 0), None);
        // 3 * 2^28 pixels * 4 bytes overflows a signed 32-bit size.
        assert_eq!(buffer_bytes(1 << 15, 3 << 13), None);
        assert_eq!(buffer_bytes(usize::MAX, 2), None);
        // 2^15 x 2^14 x 4 bytes is exactly 2^31, one past i32::MAX.
        assert_eq!(buffer_bytes(1 << 15, 1 << 14), None);
        assert_eq!(
            buffer_bytes(1 << 15, (1 << 14) - 1),
            Some((1 << 15) * ((1 << 14) - 1) * 4)
        );
    }

    #[test]
    fn a_window_is_cut_out_of_an_unscaled_output() {
        // A 1920x1080 output at layout (0, 0); the window at (100, 50).
        assert_eq!(
            crop_rect((100, 50, 640, 480), (0, 0, 1920, 1080), 1920, 1080),
            Some((100, 50, 640, 480))
        );
    }

    #[test]
    fn a_window_on_a_second_output_is_relative_to_that_output() {
        assert_eq!(
            crop_rect((2020, 50, 640, 480), (1920, 0, 1920, 1080), 1920, 1080),
            Some((100, 50, 640, 480))
        );
    }

    #[test]
    fn a_scaled_output_scales_the_cut() {
        // Layout 1920x1080 at scale 2: a 3840x2160 picture.
        assert_eq!(
            crop_rect((100, 50, 640, 480), (0, 0, 1920, 1080), 3840, 2160),
            Some((200, 100, 1280, 960))
        );
    }

    #[test]
    fn a_cut_is_clamped_to_the_picture() {
        // Hanging off the right and bottom edges.
        assert_eq!(
            crop_rect((1800, 1000, 640, 480), (0, 0, 1920, 1080), 1920, 1080),
            Some((1800, 1000, 120, 80))
        );
        // Hanging off the left and top edges.
        assert_eq!(
            crop_rect((-100, -50, 300, 200), (0, 0, 1920, 1080), 1920, 1080),
            Some((0, 0, 200, 150))
        );
    }

    #[test]
    fn a_window_off_the_output_or_a_sliver_has_no_cut() {
        assert_eq!(
            crop_rect((3000, 0, 640, 480), (0, 0, 1920, 1080), 1920, 1080),
            None
        );
        assert_eq!(
            crop_rect((0, 0, 1, 480), (0, 0, 1920, 1080), 1920, 1080),
            None
        );
        assert_eq!(
            crop_rect((0, 0, 640, 1), (0, 0, 1920, 1080), 1920, 1080),
            None
        );
    }

    #[test]
    fn an_empty_screen_has_no_cut() {
        assert_eq!(
            crop_rect((0, 0, 640, 480), (0, 0, 0, 1080), 1920, 1080),
            None
        );
        assert_eq!(
            crop_rect((0, 0, 640, 480), (0, 0, 1920, -1), 1920, 1080),
            None
        );
    }
}
