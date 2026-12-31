//! The Wayland clipboard under a headless sway of the test's own, against
//! wl-clipboard's `wl-copy` and `wl-paste` as the other programs. Nothing
//! here touches a real clipboard: the compositor is started for the test
//! (`WINDOWCAST_TEST_SWAY`, see .github/workflows/ci.yml).

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use windowcast_agent_linux::clipboard::{Refusal, MAX_CLIPBOARD_BYTES};
use windowcast_agent_linux::{LinuxSource, Options};
use windowcast_host::WindowSource;

const WAIT: Duration = Duration::from_secs(10);

fn enabled() -> bool {
    if std::env::var_os("WINDOWCAST_TEST_SWAY").is_none() {
        println!("skipped: needs a headless sway; set WINDOWCAST_TEST_SWAY to run");
        return false;
    }
    true
}

/// Copies `bytes` as `mime_type` the way another program would.
fn copy(bytes: &[u8], mime_type: Option<&str>) {
    let mut command = Command::new("wl-copy");
    if let Some(mime_type) = mime_type {
        command.args(["--type", mime_type]);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .spawn()
        .expect("wl-copy (wl-clipboard) is installed");
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    assert!(child.wait().unwrap().success(), "wl-copy failed");
}

/// What another program would paste now.
fn paste() -> String {
    let output = Command::new("wl-paste")
        .arg("--no-newline")
        .output()
        .expect("wl-paste (wl-clipboard) is installed");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One test, in order: the compositor has one clipboard, which parallel
/// tests would fight over.
#[test]
fn the_wayland_clipboard() {
    if !enabled() {
        return;
    }
    the_clipboard_is_left_alone_unless_sharing_is_on();
    text_goes_both_ways_and_other_kinds_or_sizes_do_not();
    a_refused_selection_says_why();
}

fn the_clipboard_is_left_alone_unless_sharing_is_on() {
    copy(b"left alone", None);
    let off = LinuxSource::new(Options::default());
    assert_eq!(off.clipboard(), None);
    off.set_clipboard("must not land");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(paste(), "left alone");
}

fn text_goes_both_ways_and_other_kinds_or_sizes_do_not() {
    let source = LinuxSource::new(Options {
        clipboard: true,
        ..Options::default()
    });

    // Another program's text reaches the host's clipboard report.
    copy("from another program, ünïcode".as_bytes(), None);
    wait_for("another program's text", || {
        source.clipboard().map(|(_, text)| text).as_deref() == Some("from another program, ünïcode")
    });

    // The client's text is pasted by other programs.
    source.set_clipboard("from the client");
    wait_for("the client's text to paste", || {
        paste() == "from the client"
    });
    // And it is reported as the clipboard's text (host-core then knows it
    // as the client's own and does not send it back).
    wait_for("the client's text to be reported", || {
        source.clipboard().map(|(_, text)| text).as_deref() == Some("from the client")
    });
    let before = source.clipboard().unwrap();

    // A picture is not text: nothing changes for the client.
    copy(b"\x89PNG\r\n\x1a\nnot really a picture", Some("image/png"));
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(source.clipboard().unwrap(), before);

    // Text over the bound is not shared either.
    copy(&vec![b'a'; MAX_CLIPBOARD_BYTES + 1], None);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(source.clipboard().unwrap(), before);

    // Text at the bound is.
    let at_bound = "b".repeat(MAX_CLIPBOARD_BYTES);
    copy(at_bound.as_bytes(), None);
    wait_for("text at the bound", || {
        source.clipboard().map(|(_, text)| text) == Some(at_bound.clone())
    });
    let shared = source.clipboard().unwrap();
    assert!(shared.0 > before.0, "the counter moves with the text");

    // The client's text over the bound is refused, not pasted.
    source.set_clipboard(&"c".repeat(MAX_CLIPBOARD_BYTES + 1));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(paste(), at_bound);
}

fn a_refused_selection_says_why() {
    let clipboard = windowcast_agent_linux::clipboard::Clipboard::start().unwrap();
    copy(b"\x89PNG", Some("image/png"));
    wait_for("the refusal", || {
        clipboard.refused() == Some(Refusal::NotText)
    });
    copy(&vec![b'z'; MAX_CLIPBOARD_BYTES + 10], None);
    wait_for("the refusal", || {
        clipboard.refused() == Some(Refusal::TooLarge)
    });
    assert_eq!(
        clipboard.set_text(&"y".repeat(MAX_CLIPBOARD_BYTES + 1)),
        Err(Refusal::TooLarge)
    );
}
