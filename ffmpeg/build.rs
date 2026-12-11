//! Lays out FFmpeg's structures from the headers this machine builds
//! against (pkg-config's libavcodec, or `WINDOWCAST_FFMPEG_INCLUDE`). The
//! libraries themselves are loaded at run time, so a program built here
//! runs without FFmpeg and uses it when one of the same major version is
//! there. Without headers the crate builds with no encoders.

use std::path::PathBuf;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(ffmpeg)");
    println!("cargo::rerun-if-env-changed=WINDOWCAST_FFMPEG_INCLUDE");
    println!("cargo::rerun-if-changed=wrapper.h");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let include: Vec<PathBuf> = match std::env::var_os("WINDOWCAST_FFMPEG_INCLUDE") {
        Some(dir) => vec![dir.into()],
        None => match pkg_config::Config::new()
            .cargo_metadata(false)
            .probe("libavcodec")
        {
            Ok(lib) => lib.include_paths,
            Err(e) => {
                println!("cargo::warning=no FFmpeg headers ({e}); building without GPU encoders");
                return;
            }
        },
    };
    let mut builder = bindgen::Builder::default()
        .header("wrapper.h")
        .allowlist_type("AVCodecContext")
        .allowlist_type("AVFrame")
        .allowlist_type("AVPacket")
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
    for dir in &include {
        builder = builder.clang_arg(format!("-I{}", dir.display()));
    }
    let bindings = match builder.generate() {
        Ok(bindings) => bindings,
        Err(e) => {
            println!("cargo::warning=FFmpeg's headers did not parse ({e}); building without GPU encoders");
            return;
        }
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("ffmpeg.rs");
    bindings
        .write_to_file(out)
        .expect("writing FFmpeg's layouts");
    println!("cargo::rustc-cfg=ffmpeg");
}
