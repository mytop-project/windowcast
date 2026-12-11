//! The host's H.264 encoders: the GPU's through FFmpeg (NVENC, VA-API,
//! AMF; `windowcast-ffmpeg`), and OpenH264 in software, which is always
//! there. The encoder option (`Options::encoder`) names one, or `auto` for
//! the first GPU encoder that opens; the FFmpeg option names which FFmpeg
//! they come from. A GPU encoder that cannot open leaves the stream on
//! OpenH264, with the reason in its description, so a stream always runs.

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

/// Which encoders open on this machine with the FFmpeg `ffmpeg_source`
/// names, for the host's settings: each option and whether it does. Tries
/// each GPU encoder once (a small picture), so it takes a moment.
pub fn available(ffmpeg_source: &str) -> Vec<(&'static str, bool)> {
    let rate = Rate {
        bitrate: 1_000_000,
        fps: 30,
    };
    let gpu: Vec<bool> = Backend::ALL
        .iter()
        .map(|backend| {
            ffmpeg::built_in() && open_gpu(*backend, ffmpeg_source, (640, 360), rate).is_ok()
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
