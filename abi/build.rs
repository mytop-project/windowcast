//! The shared library's name (mytop-project/tracker#1035, 7.2): on Linux the soname is
//! libonii-windowcast.so.<ABI>, the major version or in 0.x the minor (0.41 here), so a breaking release
//! installs beside the old one. rustc already exports only the onii_wc_ functions. Symbol versions wait for a
//! way to give rustc's cdylib a version script of our own; until then an app checks onii_wc_version() at start.
fn main() {
    let version = std::env::var("CARGO_PKG_VERSION").expect("cargo sets the package version");
    let mut parts = version.split('.');
    let major = parts.next().unwrap_or("0");
    let minor = parts.next().unwrap_or("0");
    let abi = if major == "0" {
        format!("0.{minor}")
    } else {
        major.to_owned()
    };
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=ONII_WC_ABI={abi}");
    if target_os == "linux" {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libonii-windowcast.so.{abi}");
    } else if target_os == "android" {
        // Android installs and loads an APK's libraries by their plain file name (lib*.so), so the soname is
        // that name; each APK carries its own copy (tracker #1035, 7.3).
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libonii_windowcast.so");
    }
}
