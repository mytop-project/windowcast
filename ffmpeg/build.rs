//! Lays out FFmpeg's structures for each FFmpeg this build will accept.
//! The libraries themselves are loaded at run time, so a program built
//! here runs without FFmpeg and uses one whose major versions it has a
//! layout for. Without headers the crate builds with no encoders.
//!
//! The headers come from `WINDOWCAST_FFMPEG_INCLUDES` (directories joined
//! by `:`, one per FFmpeg release, as packaging/linux/ffmpeg-headers.sh
//! fetches them), `WINDOWCAST_FFMPEG_INCLUDE` (one directory), and
//! pkg-config's libavcodec. Releases with the same major versions are laid
//! out once.

use std::fmt::Write as _;
use std::path::PathBuf;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(ffmpeg)");
    println!("cargo::rerun-if-env-changed=WINDOWCAST_FFMPEG_INCLUDES");
    println!("cargo::rerun-if-env-changed=WINDOWCAST_FFMPEG_INCLUDE");
    println!("cargo::rerun-if-changed=wrapper.h");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let mut sets: Vec<Vec<PathBuf>> = Vec::new();
    if let Some(dirs) = std::env::var_os("WINDOWCAST_FFMPEG_INCLUDES") {
        sets.extend(
            std::env::split_paths(&dirs)
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(|dir| vec![dir]),
        );
    }
    if let Some(dir) = std::env::var_os("WINDOWCAST_FFMPEG_INCLUDE") {
        sets.push(vec![dir.into()]);
    }
    match pkg_config::Config::new()
        .cargo_metadata(false)
        .probe("libavcodec")
    {
        Ok(lib) => sets.push(lib.include_paths),
        Err(e) if sets.is_empty() => {
            println!("cargo::warning=no FFmpeg headers ({e}); building without GPU encoders");
            return;
        }
        Err(_) => {}
    }

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let mut majors: Vec<(u32, u32)> = Vec::new();
    let mut layouts = String::new();
    for include in &sets {
        let shown = include
            .iter()
            .map(|d| d.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let text = match generate(include) {
            Ok(bindings) => bindings.to_string(),
            Err(e) => {
                println!(
                    "cargo::warning=FFmpeg's headers in {shown} did not parse ({e}); left out"
                );
                continue;
            }
        };
        let (Some(codec), Some(util)) = (
            constant(&text, "LIBAVCODEC_VERSION_MAJOR"),
            constant(&text, "LIBAVUTIL_VERSION_MAJOR"),
        ) else {
            println!("cargo::warning=FFmpeg's headers in {shown} gave no version; left out");
            continue;
        };
        if majors.contains(&(codec, util)) {
            continue;
        }
        let file = format!("ffmpeg_{codec}_{util}.rs");
        std::fs::write(out.join(&file), text).expect("writing FFmpeg's layouts");
        writeln!(layouts, "layout!(v{codec}_{util}, \"{file}\");").unwrap();
        majors.push((codec, util));
    }
    if majors.is_empty() {
        println!("cargo::warning=no FFmpeg headers parsed; building without GPU encoders");
        return;
    }
    // Oldest first: the loader tries them newest first.
    majors.sort();
    let list = majors
        .iter()
        .map(|(c, u)| format!("&v{c}_{u}::LAYOUT"))
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(layouts, "static LAYOUTS: &[&dyn Layout] = &[{list}];").unwrap();
    std::fs::write(out.join("layouts.rs"), layouts).expect("writing FFmpeg's layouts");
    println!("cargo::rustc-cfg=ffmpeg");
}

fn generate(include: &[PathBuf]) -> Result<bindgen::Bindings, bindgen::BindgenError> {
    let mut builder = bindgen::Builder::default()
        .header("wrapper.h")
        .allowlist_type("AVCodecContext")
        .allowlist_type("AVFrame")
        .allowlist_type("AVPacket")
        .allowlist_type("AVBufferRef")
        .allowlist_type("AVHWFramesContext")
        .allowlist_type("AVPixelFormat")
        .allowlist_type("AVHWDeviceType")
        .allowlist_type("AVPictureType")
        .allowlist_var("LIBAVCODEC_VERSION_MAJOR")
        .allowlist_var("LIBAVUTIL_VERSION_MAJOR")
        .default_enum_style(bindgen::EnumVariation::Consts)
        .prepend_enum_name(false)
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false);
    for dir in include {
        builder = builder.clang_arg(format!("-I{}", dir.display()));
    }
    builder.generate()
}

/// The value of `pub const NAME: u32 = N;` in bindgen's output.
fn constant(text: &str, name: &str) -> Option<u32> {
    let start = text.find(&format!("pub const {name}: "))?;
    let line = text[start..].lines().next()?;
    line.rsplit('=')
        .next()?
        .trim()
        .trim_end_matches(';')
        .trim()
        .parse()
        .ok()
}
