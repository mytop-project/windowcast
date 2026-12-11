//! Loading FFmpeg and driving one encoder with it.

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_uint, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

use libloading::Library as Dl;

use super::{Backend, Settings, Source};

/// What differs between FFmpeg releases: where the fields of its
/// structures are and what its constants are. One is generated for each
/// release the build has headers for (build.rs).
trait Layout: Sync {
    /// libavcodec's and libavutil's major versions.
    fn majors(&self) -> (u32, u32);
    fn vaapi_device(&self) -> c_int;
    /// The context's size and rate, and its pixel format: NV12, or VA-API
    /// surfaces.
    unsafe fn context(&self, ctx: *mut Opaque, settings: &Settings, on_gpu: bool);
    unsafe fn context_frames(&self, ctx: *mut Opaque, frames: *mut Opaque);
    /// The GPU's NV12 frames, in the buffer `av_hwframe_ctx_alloc` gave.
    unsafe fn frames(&self, frames: *mut Opaque, settings: &Settings);
    /// An NV12 picture of the settings' size, before its buffer is made.
    unsafe fn picture(&self, frame: *mut Opaque, settings: &Settings);
    /// The luma and chroma planes' pointers and strides.
    unsafe fn planes(&self, frame: *mut Opaque) -> ([*mut u8; 2], [usize; 2]);
    unsafe fn stamp(&self, frame: *mut Opaque, pts: i64, keyframe: bool);
    unsafe fn packet(&self, packet: *mut Opaque) -> (*const u8, usize);
}

/// FFmpeg's objects as the shared code sees them: only through a layout.
enum Opaque {}

macro_rules! layout {
    ($name:ident, $file:literal) => {
        mod $name {
            use std::ffi::c_int;

            use super::{Opaque, Settings};

            #[allow(
                non_camel_case_types,
                non_snake_case,
                non_upper_case_globals,
                dead_code,
                clippy::all
            )]
            mod sys {
                include!(concat!(env!("OUT_DIR"), "/", $file));
            }

            pub(super) struct Fields;
            pub(super) static LAYOUT: Fields = Fields;

            impl super::Layout for Fields {
                fn majors(&self) -> (u32, u32) {
                    (sys::LIBAVCODEC_VERSION_MAJOR, sys::LIBAVUTIL_VERSION_MAJOR)
                }

                fn vaapi_device(&self) -> c_int {
                    sys::AV_HWDEVICE_TYPE_VAAPI as c_int
                }

                unsafe fn context(&self, ctx: *mut Opaque, settings: &Settings, on_gpu: bool) {
                    let ctx = &mut *(ctx as *mut sys::AVCodecContext);
                    let fps = settings.fps.max(1) as c_int;
                    ctx.width = settings.width as c_int;
                    ctx.height = settings.height as c_int;
                    ctx.time_base = sys::AVRational { num: 1, den: fps };
                    ctx.framerate = sys::AVRational { num: fps, den: 1 };
                    ctx.pix_fmt = if on_gpu {
                        sys::AV_PIX_FMT_VAAPI
                    } else {
                        sys::AV_PIX_FMT_NV12
                    } as _;
                }

                unsafe fn context_frames(&self, ctx: *mut Opaque, frames: *mut Opaque) {
                    (*(ctx as *mut sys::AVCodecContext)).hw_frames_ctx =
                        frames as *mut sys::AVBufferRef;
                }

                unsafe fn frames(&self, frames: *mut Opaque, settings: &Settings) {
                    let buffer = &*(frames as *mut sys::AVBufferRef);
                    let frames = &mut *(buffer.data as *mut sys::AVHWFramesContext);
                    frames.format = sys::AV_PIX_FMT_VAAPI as _;
                    frames.sw_format = sys::AV_PIX_FMT_NV12 as _;
                    frames.width = settings.width as c_int;
                    frames.height = settings.height as c_int;
                    frames.initial_pool_size = 4;
                }

                unsafe fn picture(&self, frame: *mut Opaque, settings: &Settings) {
                    let frame = &mut *(frame as *mut sys::AVFrame);
                    frame.width = settings.width as c_int;
                    frame.height = settings.height as c_int;
                    frame.format = sys::AV_PIX_FMT_NV12 as c_int;
                }

                unsafe fn planes(&self, frame: *mut Opaque) -> ([*mut u8; 2], [usize; 2]) {
                    let frame = &*(frame as *mut sys::AVFrame);
                    (
                        [frame.data[0], frame.data[1]],
                        [frame.linesize[0] as usize, frame.linesize[1] as usize],
                    )
                }

                unsafe fn stamp(&self, frame: *mut Opaque, pts: i64, keyframe: bool) {
                    let frame = &mut *(frame as *mut sys::AVFrame);
                    frame.pts = pts;
                    frame.pict_type = if keyframe {
                        sys::AV_PICTURE_TYPE_I
                    } else {
                        sys::AV_PICTURE_TYPE_NONE
                    } as _;
                }

                unsafe fn packet(&self, packet: *mut Opaque) -> (*const u8, usize) {
                    let packet = &*(packet as *mut sys::AVPacket);
                    (packet.data, packet.size as usize)
                }
            }
        }
    };
}

include!(concat!(env!("OUT_DIR"), "/layouts.rs"));

type AVBufferRef = Opaque;
type AVCodec = Opaque;
type AVCodecContext = Opaque;
type AVDictionary = Opaque;
type AVFrame = Opaque;
type AVPacket = Opaque;

/// `AVERROR(EAGAIN)` on Linux.
const EAGAIN: c_int = -11;

/// The functions used, as FFmpeg has declared them since 4.0.
struct Functions {
    avcodec_version: unsafe extern "C" fn() -> c_uint,
    avcodec_find_encoder_by_name: unsafe extern "C" fn(*const c_char) -> *const AVCodec,
    avcodec_alloc_context3: unsafe extern "C" fn(*const AVCodec) -> *mut AVCodecContext,
    avcodec_free_context: unsafe extern "C" fn(*mut *mut AVCodecContext),
    avcodec_open2:
        unsafe extern "C" fn(*mut AVCodecContext, *const AVCodec, *mut *mut AVDictionary) -> c_int,
    avcodec_send_frame: unsafe extern "C" fn(*mut AVCodecContext, *const AVFrame) -> c_int,
    avcodec_receive_packet: unsafe extern "C" fn(*mut AVCodecContext, *mut AVPacket) -> c_int,
    av_packet_alloc: unsafe extern "C" fn() -> *mut AVPacket,
    av_packet_free: unsafe extern "C" fn(*mut *mut AVPacket),
    av_packet_unref: unsafe extern "C" fn(*mut AVPacket),

    avutil_version: unsafe extern "C" fn() -> c_uint,
    av_frame_alloc: unsafe extern "C" fn() -> *mut AVFrame,
    av_frame_free: unsafe extern "C" fn(*mut *mut AVFrame),
    av_frame_get_buffer: unsafe extern "C" fn(*mut AVFrame, c_int) -> c_int,
    av_frame_make_writable: unsafe extern "C" fn(*mut AVFrame) -> c_int,
    av_frame_unref: unsafe extern "C" fn(*mut AVFrame),
    av_hwdevice_ctx_create: unsafe extern "C" fn(
        *mut *mut AVBufferRef,
        c_int,
        *const c_char,
        *mut AVDictionary,
        c_int,
    ) -> c_int,
    av_hwframe_ctx_alloc: unsafe extern "C" fn(*mut AVBufferRef) -> *mut AVBufferRef,
    av_hwframe_ctx_init: unsafe extern "C" fn(*mut AVBufferRef) -> c_int,
    av_hwframe_get_buffer: unsafe extern "C" fn(*mut AVBufferRef, *mut AVFrame, c_int) -> c_int,
    av_hwframe_transfer_data: unsafe extern "C" fn(*mut AVFrame, *const AVFrame, c_int) -> c_int,
    av_buffer_ref: unsafe extern "C" fn(*const AVBufferRef) -> *mut AVBufferRef,
    av_buffer_unref: unsafe extern "C" fn(*mut *mut AVBufferRef),
    av_dict_set:
        unsafe extern "C" fn(*mut *mut AVDictionary, *const c_char, *const c_char, c_int) -> c_int,
    av_dict_free: unsafe extern "C" fn(*mut *mut AVDictionary),
    av_strerror: unsafe extern "C" fn(c_int, *mut c_char, usize) -> c_int,
    av_log_set_level: unsafe extern "C" fn(c_int),
}

/// A loaded FFmpeg.
pub struct Library {
    f: Functions,
    layout: &'static dyn Layout,
    /// Where it came from, for the host's status.
    origin: String,
    // Kept loaded for as long as the functions are used.
    _avcodec: Dl,
    _avutil: Dl,
}

impl Library {
    /// Which FFmpeg this is and where it came from.
    pub fn describe(&self) -> String {
        let v = unsafe { (self.f.avcodec_version)() };
        format!(
            "FFmpeg (libavcodec {}.{}.{}, {})",
            v >> 16,
            (v >> 8) & 0xff,
            v & 0xff,
            self.origin
        )
    }

    fn error(&self, code: c_int) -> String {
        let mut text = [0 as c_char; 128];
        unsafe { (self.f.av_strerror)(code, text.as_mut_ptr(), text.len()) };
        unsafe { CStr::from_ptr(text.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }
}

/// The FFmpeg `source` names, loaded once: the first one loaded serves
/// the process, as its libraries' names are taken from then on.
pub fn load(source: &Source) -> Result<Arc<Library>, String> {
    type Loaded = HashMap<String, Result<Arc<Library>, String>>;
    static LOADED: OnceLock<Mutex<Loaded>> = OnceLock::new();
    let mut loaded = LOADED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(found) = loaded.get(&source.name()) {
        return found.clone();
    }
    if let Some(Ok(other)) = loaded.values().find(|found| found.is_ok()) {
        let other = other.clone();
        return Err(format!(
            "{} is already in use; restart the host to change FFmpeg",
            other.describe()
        ));
    }
    let result = match source {
        Source::Auto => open_system()
            .or_else(|system| open_bundled().map_err(|bundled| format!("{system}; {bundled}"))),
        Source::System => open_system(),
        Source::Bundled => open_bundled(),
        Source::Folder(folder) => open_in(folder, &format!("from {}", folder.display())),
    }
    .map(Arc::new);
    loaded.insert(source.name(), result.clone());
    result
}

fn avcodec_name(layout: &dyn Layout) -> String {
    format!("libavcodec.so.{}", layout.majors().0)
}

fn avutil_name(layout: &dyn Layout) -> String {
    format!("libavutil.so.{}", layout.majors().1)
}

/// The FFmpeg releases this build takes, for messages.
fn accepted() -> String {
    let names: Vec<String> = LAYOUTS
        .iter()
        .map(|layout| format!("libavcodec {}", layout.majors().0))
        .collect();
    names.join(" or ")
}

/// Tries each release this build has a layout for, newest first, and says
/// why none loaded.
fn first(
    mut open: impl FnMut(&'static dyn Layout) -> Result<Library, String>,
) -> Result<Library, String> {
    let mut reasons = Vec::new();
    for layout in LAYOUTS.iter().rev() {
        match open(*layout) {
            Ok(lib) => return Ok(lib),
            Err(e) => reasons.push(e),
        }
    }
    Err(reasons.join("; "))
}

fn open_system() -> Result<Library, String> {
    first(|layout| {
        open(
            layout,
            Path::new(&avutil_name(layout)),
            Path::new(&avcodec_name(layout)),
            "the system's",
        )
    })
    .map_err(|e| format!("the system's FFmpeg: {e}"))
}

fn open_bundled() -> Result<Library, String> {
    let dirs = super::bundled_dirs();
    let found = dirs.iter().find(|dir| {
        LAYOUTS
            .iter()
            .any(|layout| dir.join(avcodec_name(*layout)).exists())
    });
    let Some(dir) = found else {
        return Err(format!(
            "no bundled FFmpeg ({} in none of {})",
            accepted(),
            dirs.iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    };
    open_in(dir, "bundled")
}

fn open_in(dir: &Path, origin: &str) -> Result<Library, String> {
    let dir: PathBuf = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    first(|layout| {
        open(
            layout,
            &dir.join(avutil_name(layout)),
            &dir.join(avcodec_name(layout)),
            origin,
        )
    })
    .map_err(|e| format!("FFmpeg in {}: {e}", dir.display()))
}

/// Loads libavutil first, so that libavcodec, which needs it, gets this
/// one and not another the loader would find.
fn open(
    layout: &'static dyn Layout,
    avutil: &Path,
    avcodec: &Path,
    origin: &str,
) -> Result<Library, String> {
    let avutil_lib = unsafe { Dl::new(avutil) }.map_err(|e| e.to_string())?;
    let avcodec_lib = unsafe { Dl::new(avcodec) }.map_err(|e| e.to_string())?;
    let (want_codec, want_util) = layout.majors();
    macro_rules! get {
        ($lib:expr, $name:ident) => {
            *unsafe { $lib.get(concat!(stringify!($name), "\0").as_bytes()) }
                .map_err(|e| format!("{}: {e}", stringify!($name)))?
        };
    }
    let f = Functions {
        avcodec_version: get!(avcodec_lib, avcodec_version),
        avcodec_find_encoder_by_name: get!(avcodec_lib, avcodec_find_encoder_by_name),
        avcodec_alloc_context3: get!(avcodec_lib, avcodec_alloc_context3),
        avcodec_free_context: get!(avcodec_lib, avcodec_free_context),
        avcodec_open2: get!(avcodec_lib, avcodec_open2),
        avcodec_send_frame: get!(avcodec_lib, avcodec_send_frame),
        avcodec_receive_packet: get!(avcodec_lib, avcodec_receive_packet),
        av_packet_alloc: get!(avcodec_lib, av_packet_alloc),
        av_packet_free: get!(avcodec_lib, av_packet_free),
        av_packet_unref: get!(avcodec_lib, av_packet_unref),
        avutil_version: get!(avutil_lib, avutil_version),
        av_frame_alloc: get!(avutil_lib, av_frame_alloc),
        av_frame_free: get!(avutil_lib, av_frame_free),
        av_frame_get_buffer: get!(avutil_lib, av_frame_get_buffer),
        av_frame_make_writable: get!(avutil_lib, av_frame_make_writable),
        av_frame_unref: get!(avutil_lib, av_frame_unref),
        av_hwdevice_ctx_create: get!(avutil_lib, av_hwdevice_ctx_create),
        av_hwframe_ctx_alloc: get!(avutil_lib, av_hwframe_ctx_alloc),
        av_hwframe_ctx_init: get!(avutil_lib, av_hwframe_ctx_init),
        av_hwframe_get_buffer: get!(avutil_lib, av_hwframe_get_buffer),
        av_hwframe_transfer_data: get!(avutil_lib, av_hwframe_transfer_data),
        av_buffer_ref: get!(avutil_lib, av_buffer_ref),
        av_buffer_unref: get!(avutil_lib, av_buffer_unref),
        av_dict_set: get!(avutil_lib, av_dict_set),
        av_dict_free: get!(avutil_lib, av_dict_free),
        av_strerror: get!(avutil_lib, av_strerror),
        av_log_set_level: get!(avutil_lib, av_log_set_level),
    };
    // A library whose name carries the right major version could still be
    // another build; the versions it reports decide.
    let codec = unsafe { (f.avcodec_version)() } >> 16;
    let util = unsafe { (f.avutil_version)() } >> 16;
    if codec != want_codec || util != want_util {
        return Err(format!(
            "{} is libavcodec {codec} with libavutil {util}, where this build needs libavutil {want_util} with it",
            avcodec.display()
        ));
    }
    // Errors are returned and said by the host; FFmpeg's own log stays quiet
    // but for what it calls errors.
    unsafe { (f.av_log_set_level)(16) }; // AV_LOG_ERROR
    Ok(Library {
        f,
        layout,
        origin: origin.to_owned(),
        _avcodec: avcodec_lib,
        _avutil: avutil_lib,
    })
}

/// One open hardware encoder.
pub struct Encoder {
    lib: Arc<Library>,
    /// FFmpeg's name for the encoder, and its options.
    codec: &'static str,
    options: Vec<(&'static str, String)>,
    /// Whether the pictures go up to the GPU first (VA-API).
    upload: bool,
    settings: Settings,
    context: *mut AVCodecContext,
    /// The picture in memory, NV12.
    picture: *mut AVFrame,
    /// VA-API only: the GPU's frames and the frame the picture is uploaded
    /// to.
    device: *mut AVBufferRef,
    frames: *mut AVBufferRef,
    uploaded: *mut AVFrame,
    packet: *mut AVPacket,
    pts: i64,
}

// The pointers are FFmpeg's objects, owned by this encoder alone and used
// from one thread at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn open(
        lib: Arc<Library>,
        backend: Backend,
        settings: Settings,
    ) -> Result<Encoder, String> {
        Encoder::open_codec(
            lib,
            backend.codec(),
            backend.options(&settings),
            backend == Backend::Vaapi,
            settings,
        )
    }

    fn open_codec(
        lib: Arc<Library>,
        codec: &'static str,
        options: Vec<(&'static str, String)>,
        upload: bool,
        settings: Settings,
    ) -> Result<Encoder, String> {
        let mut encoder = Encoder {
            lib,
            codec,
            options,
            upload,
            settings,
            context: ptr::null_mut(),
            picture: ptr::null_mut(),
            device: ptr::null_mut(),
            frames: ptr::null_mut(),
            uploaded: ptr::null_mut(),
            packet: ptr::null_mut(),
            pts: 0,
        };
        // Drop frees whatever was made before a step failed.
        unsafe { encoder.init() }.map_err(|e| format!("{codec}: {e}"))?;
        Ok(encoder)
    }

    unsafe fn init(&mut self) -> Result<(), String> {
        let f = &self.lib.f;
        let name = CString::new(self.codec).unwrap();
        let codec = (f.avcodec_find_encoder_by_name)(name.as_ptr());
        if codec.is_null() {
            return Err("this FFmpeg was built without it".into());
        }
        self.context = (f.avcodec_alloc_context3)(codec);
        if self.context.is_null() {
            return Err("out of memory".into());
        }
        let layout = self.lib.layout;
        layout.context(self.context, &self.settings, false);
        if self.upload {
            let code = (f.av_hwdevice_ctx_create)(
                &mut self.device,
                layout.vaapi_device(),
                ptr::null(),
                ptr::null_mut(),
                0,
            );
            if code < 0 {
                return Err(format!("no VA-API device: {}", self.lib.error(code)));
            }
            self.frames = (f.av_hwframe_ctx_alloc)(self.device);
            if self.frames.is_null() {
                return Err("out of memory".into());
            }
            layout.frames(self.frames, &self.settings);
            let code = (f.av_hwframe_ctx_init)(self.frames);
            if code < 0 {
                return Err(format!(
                    "the GPU refused {}x{} NV12 frames: {}",
                    self.settings.width,
                    self.settings.height,
                    self.lib.error(code)
                ));
            }
            layout.context(self.context, &self.settings, true);
            layout.context_frames(self.context, (f.av_buffer_ref)(self.frames));
            self.uploaded = (f.av_frame_alloc)();
            if self.uploaded.is_null() {
                return Err("out of memory".into());
            }
        }
        let mut options: *mut AVDictionary = ptr::null_mut();
        for (key, value) in &self.options {
            let key = CString::new(*key).unwrap();
            let value = CString::new(value.as_str()).unwrap();
            (f.av_dict_set)(&mut options, key.as_ptr(), value.as_ptr(), 0);
        }
        let code = (f.avcodec_open2)(self.context, codec, &mut options);
        (f.av_dict_free)(&mut options);
        if code < 0 {
            return Err(self.lib.error(code));
        }
        self.picture = (f.av_frame_alloc)();
        self.packet = (f.av_packet_alloc)();
        if self.picture.is_null() || self.packet.is_null() {
            return Err("out of memory".into());
        }
        layout.picture(self.picture, &self.settings);
        let code = (f.av_frame_get_buffer)(self.picture, 0);
        if code < 0 {
            return Err(self.lib.error(code));
        }
        Ok(())
    }

    pub fn settings(&self) -> Settings {
        self.settings
    }

    pub fn describe(&self) -> String {
        format!("{} through {}", self.codec, self.lib.describe())
    }

    /// Encodes one picture: `fill` writes it as NV12 into the luma plane
    /// and the interleaved chroma plane, each with its own stride. Returns
    /// the Annex B access unit, or `None` while the encoder holds the
    /// picture back.
    pub fn encode(
        &mut self,
        keyframe: bool,
        fill: impl FnOnce(&mut [u8], usize, &mut [u8], usize),
    ) -> Result<Option<Vec<u8>>, String> {
        let f = &self.lib.f;
        unsafe {
            let code = (f.av_frame_make_writable)(self.picture);
            if code < 0 {
                return Err(self.lib.error(code));
            }
            let layout = self.lib.layout;
            let (w, h) = (self.settings.width, self.settings.height);
            let ([y, uv], [y_stride, uv_stride]) = layout.planes(self.picture);
            let y = std::slice::from_raw_parts_mut(y, y_stride * h);
            let uv = std::slice::from_raw_parts_mut(uv, uv_stride * (h / 2));
            debug_assert!(y_stride >= w && uv_stride >= w);
            fill(y, y_stride, uv, uv_stride);
            layout.stamp(self.picture, self.pts, keyframe);
            let sent = if self.uploaded.is_null() {
                self.picture
            } else {
                (f.av_frame_unref)(self.uploaded);
                let code = (f.av_hwframe_get_buffer)(self.frames, self.uploaded, 0);
                if code < 0 {
                    return Err(format!("no GPU frame: {}", self.lib.error(code)));
                }
                let code = (f.av_hwframe_transfer_data)(self.uploaded, self.picture, 0);
                if code < 0 {
                    return Err(format!("upload to the GPU: {}", self.lib.error(code)));
                }
                layout.stamp(self.uploaded, self.pts, keyframe);
                self.uploaded
            };
            self.pts += 1;
            let code = (f.avcodec_send_frame)(self.context, sent);
            if code < 0 {
                return Err(self.lib.error(code));
            }
            let mut out = Vec::new();
            loop {
                let code = (f.avcodec_receive_packet)(self.context, self.packet);
                if code == EAGAIN {
                    break;
                }
                if code < 0 {
                    return Err(self.lib.error(code));
                }
                let (data, size) = self.lib.layout.packet(self.packet);
                out.extend_from_slice(std::slice::from_raw_parts(data, size));
                (f.av_packet_unref)(self.packet);
            }
            Ok((!out.is_empty()).then_some(out))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let f = &self.lib.f;
        unsafe {
            if !self.packet.is_null() {
                (f.av_packet_free)(&mut self.packet);
            }
            if !self.picture.is_null() {
                (f.av_frame_free)(&mut self.picture);
            }
            if !self.uploaded.is_null() {
                (f.av_frame_free)(&mut self.uploaded);
            }
            if !self.context.is_null() {
                (f.avcodec_free_context)(&mut self.context);
            }
            if !self.frames.is_null() {
                (f.av_buffer_unref)(&mut self.frames);
            }
            if !self.device.is_null() {
                (f.av_buffer_unref)(&mut self.device);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Set where the tests must find FFmpeg and libx264 (CI), so that a
    /// missing one fails them instead of skipping.
    fn required() -> bool {
        std::env::var_os("WINDOWCAST_TEST_FFMPEG").is_some()
    }

    /// The system's FFmpeg, where the machine running the tests has one
    /// this build takes; otherwise the tests say so and pass.
    fn system() -> Option<Arc<Library>> {
        match load(&Source::System) {
            Ok(lib) => {
                eprintln!("using {}", lib.describe());
                Some(lib)
            }
            Err(e) if required() => panic!("{e}"),
            Err(e) => {
                eprintln!("skipped: {e}");
                None
            }
        }
    }

    /// A grey picture with a moving bar, as NV12.
    fn fill(frame: usize, w: usize, h: usize) -> impl FnOnce(&mut [u8], usize, &mut [u8], usize) {
        move |y, ys, uv, uvs| {
            for row in 0..h {
                for col in 0..w {
                    y[row * ys + col] = if (col + frame * 8) % w < 32 { 235 } else { 128 };
                }
            }
            for row in 0..h / 2 {
                uv[row * uvs..row * uvs + w].fill(128);
            }
        }
    }

    /// Every frame goes through the same path the hardware encoders take
    /// (the picture written into FFmpeg's frame, the packets collected) with
    /// a software encoder standing in for the GPU's, as CI has no GPU.
    #[test]
    fn a_software_encoder_through_the_same_path_gives_annex_b_access_units() {
        let Some(lib) = system() else { return };
        let settings = Settings {
            width: 320,
            height: 240,
            fps: 30,
            bitrate: 1_000_000,
        };
        let options = vec![
            ("b", "1000000".to_owned()),
            ("g", "60".to_owned()),
            ("bf", "0".to_owned()),
            ("tune", "zerolatency".to_owned()),
            ("profile", "baseline".to_owned()),
        ];
        let mut encoder = match Encoder::open_codec(lib, "libx264", options, false, settings) {
            Ok(encoder) => encoder,
            Err(e) if required() => panic!("{e}"),
            Err(e) => {
                eprintln!("skipped: {e}");
                return;
            }
        };
        assert!(encoder
            .describe()
            .starts_with("libx264 through FFmpeg (libavcodec "));
        let mut units = Vec::new();
        for frame in 0..10 {
            if let Some(unit) = encoder
                .encode(frame == 0 || frame == 5, fill(frame, 320, 240))
                .unwrap()
            {
                units.push(unit);
            }
        }
        // One access unit per picture, none held back.
        assert_eq!(units.len(), 10);
        for unit in &units {
            assert!(unit.starts_with(&[0, 0, 0, 1]) || unit.starts_with(&[0, 0, 1]));
        }
        // The first unit carries the parameter sets and an IDR picture.
        let types = nal_types(&units[0]);
        assert!(
            types.contains(&7) && types.contains(&8) && types.contains(&5),
            "{types:?}"
        );
        // A keyframe asked for mid-stream is an IDR picture, and the others
        // are not.
        assert!(nal_types(&units[5]).contains(&5));
        assert!(!nal_types(&units[3]).contains(&5));
    }

    #[test]
    fn a_missing_hardware_encoder_says_why() {
        let Some(lib) = system() else { return };
        let settings = Settings {
            width: 320,
            height: 240,
            fps: 30,
            bitrate: 1_000_000,
        };
        // CI has no NVIDIA card or VA-API device: opening fails with a
        // reason, and never crashes.
        for backend in Backend::ALL {
            if let Err(e) = Encoder::open(lib.clone(), backend, settings) {
                eprintln!("{e}");
                assert!(e.starts_with(backend.codec()), "{e}");
            }
        }
    }

    /// The FFmpeg packaging/linux/ffmpeg-bundle.sh built, where
    /// `WINDOWCAST_TEST_FFMPEG_FOLDER` names it (CI): it loads and has every
    /// GPU encoder, which fail here only for want of a GPU.
    #[test]
    fn the_bundled_ffmpeg_loads_and_has_every_gpu_encoder() {
        let Some(folder) = std::env::var_os("WINDOWCAST_TEST_FFMPEG_FOLDER") else {
            return;
        };
        let folder = PathBuf::from(folder);
        let lib = open_in(&folder, "bundled").unwrap();
        eprintln!("using {}", lib.describe());
        let lib = Arc::new(lib);
        let settings = Settings {
            width: 320,
            height: 240,
            fps: 30,
            bitrate: 1_000_000,
        };
        for backend in Backend::ALL {
            if let Err(e) = Encoder::open(lib.clone(), backend, settings) {
                eprintln!("{e}");
                assert!(!e.contains("built without it"), "{e}");
            }
        }
    }

    #[test]
    fn a_folder_without_ffmpeg_is_refused_with_its_name() {
        let e = open_in(Path::new("/nonexistent/ffmpeg"), "test")
            .err()
            .unwrap();
        assert!(e.contains("/nonexistent/ffmpeg"), "{e}");
    }

    fn nal_types(unit: &[u8]) -> Vec<u8> {
        let mut types = Vec::new();
        let mut i = 0;
        while i + 3 < unit.len() {
            if unit[i] == 0 && unit[i + 1] == 0 && unit[i + 2] == 1 {
                types.push(unit[i + 3] & 0x1f);
                i += 3;
            }
            i += 1;
        }
        types
    }
}
