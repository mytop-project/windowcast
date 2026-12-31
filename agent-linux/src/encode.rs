//! The host's H.264 encoders: the GPU's through FFmpeg (NVENC, VA-API,
//! AMF; `windowcast-ffmpeg`), and OpenH264 in software, which is always
//! there. The encoder option (`Options::encoder`) names one, or `auto` for
//! the first GPU encoder that opens; the FFmpeg option names which FFmpeg
//! they come from. A GPU encoder that cannot open, or that fails on a
//! picture later, leaves the stream on OpenH264 with the reason in its
//! description, so a stream always runs. An encoder counts as available
//! only once it has turned a picture into H.264 ([`available`]), not when it
//! merely opens.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use windowcast_ffmpeg::{self as ffmpeg, Backend};
use windowcast_host::video::{self, Bgra, OpenH264};

/// The encoder option's values, in the order the host shows them.
pub const ENCODERS: [&str; 5] = ["auto", "nvenc", "vaapi", "amf", "openh264"];

/// What an encoder runs at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rate {
    pub bitrate: u32,
    pub fps: u32,
}

pub(crate) enum Engine {
    Software(Box<OpenH264>),
    Gpu {
        encoder: ffmpeg::Encoder,
        backend: Backend,
        /// The picture as NV12, before it is copied into FFmpeg's frame.
        nv12: Vec<u8>,
    },
}

/// The encoder `choice` names for `size` pictures, from the FFmpeg
/// `ffmpeg` names, and what it is (for the host's status).
pub(crate) fn open(
    choice: &str,
    ffmpeg_source: &str,
    size: (usize, usize),
    rate: Rate,
) -> Result<(Engine, String), String> {
    let mut why = Vec::new();
    for backend in candidates(choice, ffmpeg_source) {
        match open_gpu(backend, ffmpeg_source, size, rate) {
            Ok(engine) => {
                remember(ffmpeg_source, Some(backend));
                let description = match &engine {
                    Engine::Gpu { encoder, .. } => encoder.describe(),
                    Engine::Software(_) => unreachable!(),
                };
                return Ok((engine, description));
            }
            Err(e) => why.push(e),
        }
    }
    if choice == "auto" && !why.is_empty() {
        // None works on this machine: later streams go straight to
        // OpenH264 rather than trying each again.
        remember(ffmpeg_source, None);
    }
    if !ENCODERS.contains(&choice) {
        why.push(format!("no encoder is called {choice:?}"));
    }
    let software = OpenH264::new(rate.bitrate, rate.fps)?;
    let description = if why.is_empty() {
        "OpenH264 (software)".to_owned()
    } else {
        for e in &why {
            eprintln!("GPU encoder: {e}");
        }
        format!("OpenH264 (software; {})", why.join("; "))
    };
    Ok((Engine::Software(Box::new(software)), description))
}

/// The GPU encoders to try, best first.
fn candidates(choice: &str, ffmpeg_source: &str) -> Vec<Backend> {
    if !ffmpeg::built_in() {
        return Vec::new();
    }
    if let Some(backend) = Backend::parse(choice) {
        return vec![backend];
    }
    if choice != "auto" {
        return Vec::new();
    }
    match remembered(ffmpeg_source) {
        Some(Some(backend)) => vec![backend],
        Some(None) => Vec::new(),
        None => Backend::ALL.to_vec(),
    }
}

fn open_gpu(
    backend: Backend,
    ffmpeg_source: &str,
    size: (usize, usize),
    rate: Rate,
) -> Result<Engine, String> {
    let lib = ffmpeg::load(&ffmpeg::Source::parse(ffmpeg_source))?;
    let encoder = ffmpeg::Encoder::open(
        lib,
        backend,
        ffmpeg::Settings {
            width: size.0,
            height: size.1,
            fps: rate.fps,
            bitrate: rate.bitrate,
        },
    )?;
    Ok(Engine::Gpu {
        encoder,
        backend,
        nv12: Vec::new(),
    })
}

/// The GPU encoder `auto` settled on for an FFmpeg setting (`None`: none
/// opened), once one was tried.
fn table() -> &'static Mutex<HashMap<String, Option<Backend>>> {
    static TABLE: OnceLock<Mutex<HashMap<String, Option<Backend>>>> = OnceLock::new();
    TABLE.get_or_init(Default::default)
}

fn remembered(ffmpeg_source: &str) -> Option<Option<Backend>> {
    table()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(ffmpeg_source)
        .copied()
}

fn remember(ffmpeg_source: &str, backend: Option<Backend>) {
    table()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(ffmpeg_source.to_owned(), backend);
}

/// Whether `backend` works here with the FFmpeg `ffmpeg_source` names: it
/// opens, and a few small pictures come out as H.264 (an Annex B access
/// unit). Opening alone proves little: a VA-API or AMF encoder can open on
/// a machine that then fails every picture. The reason when it does not.
pub fn probe(backend: Backend, ffmpeg_source: &str) -> Result<(), String> {
    const SIZE: (usize, usize) = (320, 240);
    const TRIES: usize = 8;
    if !ffmpeg::built_in() {
        return Err("this build of windowcast has no FFmpeg support".into());
    }
    let rate = Rate {
        bitrate: 1_000_000,
        fps: 30,
    };
    let mut engine = open_gpu(backend, ffmpeg_source, SIZE, rate)?;
    let mut data = vec![0u8; SIZE.0 * SIZE.1 * 4];
    for frame in 0..TRIES {
        for (i, pixel) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let lit = (i % SIZE.0 + frame * 16) % SIZE.0 < 32;
            pixel.copy_from_slice(if lit {
                &[235, 235, 235, 255]
            } else {
                &[64, 96, 128, 255]
            });
        }
        let picture = Bgra {
            data: &data,
            width: SIZE.0,
            height: SIZE.1,
            stride: SIZE.0 * 4,
        };
        match engine.encode(&picture, frame == 0) {
            Ok(Some(unit)) if annex_b(&unit) => return Ok(()),
            Ok(Some(_)) => {
                return Err(format!(
                    "{} gave something other than H.264",
                    backend.name()
                ))
            }
            Ok(None) => {}
            Err(e) => return Err(format!("{} failed a test picture: {e}", backend.name())),
        }
    }
    Err(format!(
        "{} gave nothing for {TRIES} test pictures",
        backend.name()
    ))
}

/// Starts with an H.264 start code.
fn annex_b(unit: &[u8]) -> bool {
    unit.starts_with(&[0, 0, 0, 1]) || unit.starts_with(&[0, 0, 1])
}

/// Which encoders work on this machine with the FFmpeg `ffmpeg_source`
/// names, for the host's settings: each option and whether it does. Tries
/// each GPU encoder on a few small pictures ([`probe`]), so it takes a
/// moment.
pub fn available(ffmpeg_source: &str) -> Vec<(&'static str, bool)> {
    let gpu: Vec<bool> = Backend::ALL
        .iter()
        .map(|backend| match probe(*backend, ffmpeg_source) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("GPU encoder {}: {e}", backend.name());
                false
            }
        })
        .collect();
    ENCODERS
        .iter()
        .map(|name| {
            let works = match Backend::parse(name) {
                Some(backend) => gpu[Backend::ALL.iter().position(|b| *b == backend).unwrap()],
                None => true,
            };
            (*name, works)
        })
        .collect()
}

impl Engine {
    /// Changes the rate. The software encoder changes in place; a GPU
    /// encoder is opened again, so the next picture must be a keyframe
    /// (returns true then).
    pub(crate) fn set_rate(
        &mut self,
        ffmpeg_source: &str,
        size: (usize, usize),
        rate: Rate,
    ) -> Result<bool, String> {
        match self {
            Engine::Software(encoder) => encoder.set_rate(rate.bitrate, rate.fps).map(|()| false),
            Engine::Gpu { backend, .. } => {
                *self = open_gpu(*backend, ffmpeg_source, size, rate)?;
                Ok(true)
            }
        }
    }

    /// Encodes `picture` (at the encoder's even size): the access unit, or
    /// nothing when the encoder held it back.
    pub(crate) fn encode(
        &mut self,
        picture: &Bgra<'_>,
        keyframe: bool,
    ) -> Result<Option<Vec<u8>>, String> {
        let (w, h) = video::even(picture.width, picture.height);
        match self {
            Engine::Software(encoder) => encoder.encode(w, h, keyframe, |i420| {
                video::to_i420(picture, i420);
                Ok(())
            }),
            Engine::Gpu { encoder, nv12, .. } => {
                video::to_nv12(picture, nv12);
                encoder.encode(keyframe, |y, y_stride, uv, uv_stride| {
                    copy_nv12(nv12, w, h, y, y_stride, uv, uv_stride)
                })
            }
        }
    }
}

/// Encodes `picture` with `engine`. A GPU encoder that fails is replaced by
/// OpenH264 for the rest of the stream ([`fall_back`]) and the picture is
/// encoded again, as a keyframe; `description` then says so.
pub(crate) fn encode_or_fall_back(
    engine: &mut Engine,
    description: &mut String,
    choice: &str,
    ffmpeg_source: &str,
    rate: Rate,
    picture: &Bgra<'_>,
    keyframe: bool,
) -> Result<Option<Vec<u8>>, String> {
    match engine.encode(picture, keyframe) {
        Err(e) if matches!(engine, Engine::Gpu { .. }) => {
            *description = fall_back(engine, &e, choice, ffmpeg_source, rate)?;
            eprintln!("GPU encoder: {e}; now {description}");
            engine.encode(picture, true)
        }
        result => result,
    }
}

/// Puts OpenH264 in place of a GPU encoder that failed with `error`; under
/// `auto`, later streams with this FFmpeg setting no longer try GPU
/// encoders. The new description.
fn fall_back(
    engine: &mut Engine,
    error: &str,
    choice: &str,
    ffmpeg_source: &str,
    rate: Rate,
) -> Result<String, String> {
    let failed = match engine {
        Engine::Gpu { backend, .. } => backend.name(),
        Engine::Software(_) => "the encoder",
    };
    *engine = Engine::Software(Box::new(OpenH264::new(rate.bitrate, rate.fps)?));
    if choice == "auto" {
        remember(ffmpeg_source, None);
    }
    Ok(format!("OpenH264 (software; {failed} failed: {error})"))
}

/// Packed NV12 (`w` by `h`) into planes with strides of their own.
fn copy_nv12(
    nv12: &[u8],
    w: usize,
    h: usize,
    y: &mut [u8],
    y_stride: usize,
    uv: &mut [u8],
    uv_stride: usize,
) {
    let (luma, chroma) = nv12.split_at(w * h);
    for (row, line) in luma.chunks_exact(w).enumerate() {
        y[row * y_stride..][..w].copy_from_slice(line);
    }
    for (row, line) in chroma.chunks_exact(w).take(h / 2).enumerate() {
        uv[row * uv_stride..][..w].copy_from_slice(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_is_copied_row_by_row_into_wider_planes() {
        let (w, h) = (4, 2);
        let nv12: Vec<u8> = (0..(w * h * 3 / 2) as u8).collect();
        let (mut y, mut uv) = (vec![0xee; 8 * h], vec![0xee; 8 * (h / 2)]);
        copy_nv12(&nv12, w, h, &mut y, 8, &mut uv, 8);
        assert_eq!(&y[..4], &[0, 1, 2, 3]);
        assert_eq!(&y[4..8], &[0xee; 4]);
        assert_eq!(&y[8..12], &[4, 5, 6, 7]);
        assert_eq!(&uv[..4], &[8, 9, 10, 11]);
    }

    #[test]
    fn openh264_stays_when_named_and_is_the_last_resort() {
        let rate = Rate {
            bitrate: 1_000_000,
            fps: 30,
        };
        let (engine, description) = open("openh264", "auto", (320, 240), rate).unwrap();
        assert!(matches!(engine, Engine::Software(_)));
        assert_eq!(description, "OpenH264 (software)");
        // A GPU encoder this machine cannot open (CI has no GPU): the
        // stream still runs, on OpenH264, and says why.
        let folder = "/nonexistent/ffmpeg";
        let (engine, description) = open("nvenc", folder, (320, 240), rate).unwrap();
        if let Engine::Software(_) = engine {
            assert!(
                description.starts_with("OpenH264 (software"),
                "{description}"
            );
        }
    }

    #[test]
    fn the_choice_decides_which_gpu_encoders_are_tried() {
        let ffmpeg = "/nonexistent/choices";
        assert!(candidates("openh264", ffmpeg).is_empty());
        assert!(candidates("h265_magic", ffmpeg).is_empty());
        if ffmpeg::built_in() {
            assert_eq!(candidates("vaapi", ffmpeg), [Backend::Vaapi]);
            assert_eq!(candidates("auto", ffmpeg), Backend::ALL);
        } else {
            assert!(candidates("auto", ffmpeg).is_empty());
        }
    }

    #[test]
    fn an_unknown_encoder_streams_on_openh264_and_says_so() {
        let rate = Rate {
            bitrate: 1_000_000,
            fps: 30,
        };
        let (engine, description) = open("h265_magic", "auto", (320, 240), rate).unwrap();
        assert!(matches!(engine, Engine::Software(_)));
        assert!(description.contains("h265_magic"), "{description}");
    }

    #[test]
    fn a_gpu_encoder_that_fails_later_leaves_openh264_and_auto_stops_trying() {
        let ffmpeg = "/nonexistent/failing";
        let rate = Rate {
            bitrate: 1_000_000,
            fps: 30,
        };
        // A stand-in engine: what is replaced does not matter here.
        let mut engine = Engine::Software(Box::new(OpenH264::new(rate.bitrate, rate.fps).unwrap()));
        let description = fall_back(&mut engine, "device lost", "auto", ffmpeg, rate).unwrap();
        assert!(matches!(engine, Engine::Software(_)));
        assert!(
            description.starts_with("OpenH264 (software;"),
            "{description}"
        );
        assert!(description.contains("device lost"), "{description}");
        assert_eq!(remembered(ffmpeg), Some(None));
        assert!(candidates("auto", ffmpeg).is_empty());
        // A named encoder is tried again next stream: the owner chose it.
        assert!(candidates("nvenc", ffmpeg).len() == usize::from(ffmpeg::built_in()));
        // And the replacement encodes.
        let data = vec![128u8; 320 * 240 * 4];
        let picture = Bgra {
            data: &data,
            width: 320,
            height: 240,
            stride: 320 * 4,
        };
        let unit = engine.encode(&picture, true).unwrap().unwrap();
        assert!(annex_b(&unit));
    }

    #[test]
    fn without_a_usable_ffmpeg_no_gpu_encoder_is_claimed() {
        for backend in Backend::ALL {
            let error = probe(backend, "/nonexistent/ffmpeg").unwrap_err();
            assert!(!error.is_empty());
        }
        let listed = available("/nonexistent/ffmpeg");
        for (name, works) in listed {
            if Backend::parse(name).is_some() {
                assert!(!works, "{name} claimed without FFmpeg");
            }
        }
    }

    #[test]
    fn every_option_is_listed_and_software_always_works() {
        let listed = available("/nonexistent/ffmpeg");
        let names: Vec<&str> = listed.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ENCODERS);
        assert!(listed
            .iter()
            .any(|(name, works)| *name == "openh264" && *works));
        assert!(listed.iter().any(|(name, works)| *name == "auto" && *works));
    }
}
