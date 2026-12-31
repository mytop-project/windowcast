//! Links the shared library libonii-windowcast (mytop-project/tracker#1035, 7.2), never a static copy.
//!
//! The library comes from the system (the libonii-windowcast package installs it with its development link
//! libonii-windowcast.so), or from the folder named by ONII_WINDOWCAST_LIB_DIR, laid out the same way.
fn main() {
    println!("cargo:rerun-if-env-changed=ONII_WINDOWCAST_LIB_DIR");
    if let Ok(dir) = std::env::var("ONII_WINDOWCAST_LIB_DIR") {
        println!("cargo:rustc-link-search=native={dir}");
    }
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        // The import library rustc's cdylib writes beside onii_windowcast.dll.
        println!("cargo:rustc-link-lib=dylib=onii_windowcast.dll");
    } else {
        println!("cargo:rustc-link-lib=dylib=onii-windowcast");
    }
}
