//! Whole-output capture under sway (the whole-desktop path's capture
//! layer, mytop-project/tracker#112): the picture is the output's own size,
//! not a window's, and an output is never chosen on the caller's behalf.
//! Needs a running sway (`WAYLAND_DISPLAY`, `SWAYSOCK`; CI starts a headless
//! one), so it runs where `WINDOWCAST_TEST_SWAY` is set and is skipped
//! elsewhere. It proves the capture layer only: not a stream to a client,
//! and not a real KDE monitor.

use std::time::{Duration, Instant};

use windowcast_agent_linux::capture::Capture;
use windowcast_agent_linux::sway::Sway;

#[test]
fn a_whole_output_is_captured_at_its_own_size() {
    if std::env::var_os("WINDOWCAST_TEST_SWAY").is_none() {
        println!("skipped: needs a running sway; set WINDOWCAST_TEST_SWAY to run");
        return;
    }
    let outputs = Sway::connect()
        .expect("sway")
        .outputs()
        .expect("sway outputs");
    assert!(!outputs.is_empty(), "sway has no output");
    let (name, rect) = outputs[0].clone();

    let mut capture = Capture::output(Some(&name)).expect("capture the output");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !capture.poll(Duration::from_millis(200)).expect("poll") {
        assert!(Instant::now() < deadline, "no picture of {name}");
    }
    let (width, height) = {
        let picture = capture.picture().expect("a picture");
        (picture.width, picture.height)
    };
    // The output's picture is its layout size times its scale, never a
    // window's part of it.
    assert!(width as i32 >= rect.width && height as i32 >= rect.height);
    assert_eq!(
        width as i64 * i64::from(rect.height),
        height as i64 * i64::from(rect.width),
        "{}x{} is not {name}'s {}x{} scaled",
        width,
        height,
        rect.width,
        rect.height
    );
    assert_eq!(capture.picture_size(), Some((width, height)));
}

#[test]
fn an_output_is_never_guessed() {
    if std::env::var_os("WINDOWCAST_TEST_SWAY").is_none() {
        println!("skipped: needs a running sway; set WINDOWCAST_TEST_SWAY to run");
        return;
    }
    let names = Capture::output_names().expect("output names");
    assert!(!names.is_empty());
    assert!(Capture::output(Some("no-such-output")).is_err());
    if names.len() > 1 {
        assert!(Capture::output(None).is_err());
    }
}
