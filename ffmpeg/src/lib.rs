//! GPU video encoders through FFmpeg: NVIDIA's NVENC (`h264_nvenc`), VA-API
//! for Intel and AMD on Mesa (`h264_vaapi`), and AMD's AMF (`h264_amf`,
//! where AMD's own driver is installed).
//!
//! FFmpeg is loaded when an encoder is first asked for, not linked, so a
//! program built with this crate starts on a machine without it. Which
//! FFmpeg is the owner's choice ([`Source`]): the system's, the copy that
//! ships with windowcast, or one in a folder they name. The structures'
//! layout changes between FFmpeg's major versions, so the build lays them
//! out once for each release it has headers for (build.rs) and takes an
//! FFmpeg of any of those, newest first; any other is refused with a
//! reason. The first one loaded serves the rest of the process.
//!
//! The pictures come in as NV12 in memory. NVENC and AMF take those as they
//! are; VA-API gets them uploaded to the GPU first.

use std::path::{Path, PathBuf};

/// Which FFmpeg to load: a host setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The system's, then the bundled one.
    Auto,
    /// The system's (the libraries the dynamic loader finds).
    System,
    /// The copy that ships with windowcast.
    Bundled,
    /// The libraries in this folder.
    Folder(PathBuf),
}

impl Source {
    /// `auto` (or nothing), `system`, `bundled`, or a folder.
    pub fn parse(text: &str) -> Source {
        match text.trim() {
            "" | "auto" => Source::Auto,
            "system" => Source::System,
            "bundled" => Source::Bundled,
            folder => Source::Folder(PathBuf::from(folder)),
        }
    }

    pub fn name(&self) -> String {
        match self {
            Source::Auto => "auto".into(),
            Source::System => "system".into(),
            Source::Bundled => "bundled".into(),
            Source::Folder(folder) => folder.display().to_string(),
        }
    }
}

/// One of FFmpeg's hardware H.264 encoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Nvenc,
    Vaapi,
    Amf,
}

impl Backend {
    /// In the order `auto` tries them.
    pub const ALL: [Backend; 3] = [Backend::Nvenc, Backend::Vaapi, Backend::Amf];

    /// The host's encoder option for it.
    pub fn name(self) -> &'static str {
        match self {
            Backend::Nvenc => "nvenc",
            Backend::Vaapi => "vaapi",
            Backend::Amf => "amf",
        }
    }

    pub fn parse(name: &str) -> Option<Backend> {
        Backend::ALL.into_iter().find(|b| b.name() == name)
    }

    /// FFmpeg's name for the encoder.
    pub fn codec(self) -> &'static str {
        match self {
            Backend::Nvenc => "h264_nvenc",
            Backend::Vaapi => "h264_vaapi",
            Backend::Amf => "h264_amf",
        }
    }

    /// The options for interactive streaming: constrained baseline (what
    /// every client decodes, as the Windows host sends), no B-frames, one
    /// frame in flight, a keyframe on request. Read only by the FFmpeg
    /// loader, which a build without headers lacks.
    #[cfg_attr(not(ffmpeg), allow(dead_code))]
    fn options(self, settings: &Settings) -> Vec<(&'static str, String)> {
        let gop = (settings.fps * 2).max(1).to_string();
        let bitrate = settings.bitrate.to_string();
        let mut options = vec![
            ("b", bitrate.clone()),
            ("maxrate", bitrate),
            ("g", gop),
            ("bf", "0".into()),
        ];
        match self {
            Backend::Nvenc => options.extend([
                ("preset", "p1".into()),
                ("tune", "ull".into()),
                ("zerolatency", "1".into()),
                ("delay", "0".into()),
                ("rc", "cbr".into()),
                ("forced-idr", "1".into()),
                ("profile", "baseline".into()),
            ]),
            Backend::Vaapi => options.extend([
                ("profile", "constrained_baseline".into()),
                ("async_depth", "1".into()),
            ]),
            Backend::Amf => options.extend([
                ("usage", "ultralowlatency".into()),
                ("quality", "speed".into()),
                ("rc", "cbr".into()),
                ("profile", "constrained_baseline".into()),
            ]),
        }
        options
    }
}

/// What an encoder is opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Even, as H.264 in 4:2:0 needs.
    pub width: usize,
    pub height: usize,
    pub fps: u32,
    /// Bits per second.
    pub bitrate: u32,
}

/// Whether this build can use FFmpeg at all: false when it was built
/// without FFmpeg's headers, or for another system than Linux.
pub fn built_in() -> bool {
    cfg!(ffmpeg)
}

/// The folders the bundled FFmpeg is looked for in: `ffmpeg` beside the
/// program (the portable programs), then `../lib/windowcast/ffmpeg` (the
/// packages, which install the program in `/usr/bin`).
pub fn bundled_dirs() -> Vec<PathBuf> {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return Vec::new();
    };
    vec![dir.join("ffmpeg"), dir.join("../lib/windowcast/ffmpeg")]
}

#[cfg(ffmpeg)]
mod imp;
#[cfg(ffmpeg)]
pub use imp::{load, Encoder, Library};

#[cfg(not(ffmpeg))]
mod imp {
    use super::{Backend, Settings, Source};
    use std::sync::Arc;

    /// Never made in this build.
    pub enum Library {}

    impl Library {
        pub fn describe(&self) -> String {
            match *self {}
        }
    }

    pub fn load(_: &Source) -> Result<Arc<Library>, String> {
        Err("this build of windowcast has no FFmpeg support".into())
    }

    /// Never made in this build.
    pub enum Encoder {}

    impl Encoder {
        pub fn open(_: Arc<Library>, _: Backend, _: Settings) -> Result<Encoder, String> {
            Err("this build of windowcast has no FFmpeg support".into())
        }

        pub fn settings(&self) -> Settings {
            match *self {}
        }

        pub fn describe(&self) -> String {
            match *self {}
        }

        pub fn encode(
            &mut self,
            _: bool,
            _: impl FnOnce(&mut [u8], usize, &mut [u8], usize),
        ) -> Result<Option<Vec<u8>>, String> {
            match *self {}
        }
    }
}
#[cfg(not(ffmpeg))]
pub use imp::{load, Encoder, Library};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_read_back() {
        for text in ["auto", "system", "bundled", "/opt/ffmpeg/lib"] {
            assert_eq!(Source::parse(text).name(), text);
        }
        assert_eq!(Source::parse(""), Source::Auto);
    }

    #[test]
    fn backends_read_back() {
        for backend in Backend::ALL {
            assert_eq!(Backend::parse(backend.name()), Some(backend));
        }
        assert_eq!(Backend::parse("openh264"), None);
    }

    #[test]
    fn streaming_options_have_no_b_frames_and_two_second_gops() {
        let settings = Settings {
            width: 1280,
            height: 720,
            fps: 60,
            bitrate: 6_000_000,
        };
        for backend in Backend::ALL {
            let options = backend.options(&settings);
            let get = |key: &str| {
                options
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.as_str())
            };
            assert_eq!(get("bf"), Some("0"));
            assert_eq!(get("g"), Some("120"));
            assert_eq!(get("b"), Some("6000000"));
        }
    }
}
