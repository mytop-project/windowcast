//! Links the shared library libonii-windowcast (mytop-project/tracker#1035, 7.2), never a static copy.
//!
//! The library comes from the system (the libonii-windowcast package installs it with its development link
//! libonii-windowcast.so), or from the folder named by ONII_WINDOWCAST_LIB_DIR, laid out the same way. On
//! Windows it is onii_windowcast.dll with its import library, and on Android libonii_windowcast.so.
fn main() {
    println!("cargo:rerun-if-env-changed=ONII_WINDOWCAST_LIB_DIR");
    if let Ok(dir) = std::env::var("ONII_WINDOWCAST_LIB_DIR") {
        println!("cargo:rustc-link-search=native={dir}");
    }
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    match target_os.as_str() {
        // The import library rustc's cdylib writes beside onii_windowcast.dll.
        "windows" => println!("cargo:rustc-link-lib=dylib=onii_windowcast.dll"),
        // An APK carries the library under its built name, libonii_windowcast.so.
        "android" => println!("cargo:rustc-link-lib=dylib=onii_windowcast"),
        _ => println!("cargo:rustc-link-lib=dylib=onii-windowcast"),
    }
}
