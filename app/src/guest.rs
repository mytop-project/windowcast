//! Guest app windows (packaging/alpine/README.md): a paired Windowcast host
//! inside a VM, one application window of it shown here. Listing is view
//! only. Sound and input are separate requests the user makes on the
//! command line, and they are kept apart from what the host actually does:
//!
//! - *requested*: the flags the user passed. Nothing is ever on by default.
//! - *audio*: `Playing` only once a packet from the host has been decoded
//!   and handed to the sound output. A host that grants no sound, a
//!   revoked grant, or a missing player leaves it `Waiting` or `Failed`.
//! - *input*: `Enabled` means this client sends it and the host has not
//!   said it refuses it. The host sends no positive acknowledgement; it
//!   alone decides, and drops input for windows this session does not
//!   stream and after a grant is revoked.

use serde_json::{json, Value};
use windowcast_protocol::{WindowInfo, WindowKind, FIRST_DISPLAY_WINDOW_ID};

/// What the user asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Requested {
    pub audio: bool,
    pub input: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command<'a> {
    List {
        address: &'a str,
    },
    Show {
        address: &'a str,
        host_id: &'a str,
        window: u64,
        requested: Requested,
    },
}

pub fn parse(command: &[String]) -> Result<Command<'_>, String> {
    match command {
        [flag, address] if flag == "--guest-windows" => Ok(Command::List { address }),
        [flag, address, host_id, id, flags @ ..] if flag == "--guest-window" => {
            let window = id.parse::<u64>().map_err(|_| "invalid window ID")?;
            let mut requested = Requested::default();
            for flag in flags {
                match flag.as_str() {
                    "--audio" => requested.audio = true,
                    "--input" => requested.input = true,
                    other => return Err(format!("unknown guest window option {other}")),
                }
            }
            Ok(Command::Show {
                address,
                host_id,
                window,
                requested,
            })
        }
        _ => Err("invalid guest window arguments".into()),
    }
}

/// The host the user selected is the host that answered. Both must be
/// non-empty and identical (the answer is the authenticated peer ID).
pub fn same_host(expected: &str, authenticated: &str) -> bool {
    !expected.is_empty() && expected == authenticated
}

/// Only top-level normal application windows: no displays, popups,
/// dialogs, menus or the secure desktop.
pub fn selectable(window: &WindowInfo) -> bool {
    window.kind == WindowKind::Normal
        && window.owner.is_none()
        && window.id.0 < FIRST_DISPLAY_WINDOW_ID
}

pub fn listing(host_id: &str, windows: &[WindowInfo]) -> Value {
    let entries: Vec<_> = windows
        .iter()
        .filter(|w| selectable(w))
        .map(|w| json!({"id": w.id.0.to_string(), "app_id": w.app_id, "title": w.title}))
        .collect();
    // `audio` and `input` stay false: a list establishes neither. `request`
    // names what `--guest-window` can be asked for.
    json!({
        "version": 1, "host_id": host_id, "windows": entries,
        "audio": false, "input": false, "request": ["audio", "input"]
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputState {
    NotRequested,
    /// Sent by this client; the host has not refused it.
    Enabled,
    /// The host said this session may not send window input.
    BlockedByHost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioState {
    NotRequested,
    /// Asked for; no packet has played (the host may grant none).
    Waiting,
    Playing {
        packets: u64,
    },
    /// Sound began or was asked for and the output failed.
    Failed(String),
}

pub fn input_state(requested: Requested, blocked_by_host: bool) -> InputState {
    match (requested.input, blocked_by_host) {
        (false, _) => InputState::NotRequested,
        (true, true) => InputState::BlockedByHost,
        (true, false) => InputState::Enabled,
    }
}

/// Whether this client should send input now.
pub fn sends_input(requested: Requested, blocked_by_host: bool) -> bool {
    input_state(requested, blocked_by_host) == InputState::Enabled
}

pub fn audio_state(requested: Requested, packets: u64, error: Option<&str>) -> AudioState {
    if !requested.audio {
        return AudioState::NotRequested;
    }
    match (error, packets) {
        (Some(e), _) => AudioState::Failed(e.to_owned()),
        (None, 0) => AudioState::Waiting,
        (None, packets) => AudioState::Playing { packets },
    }
}

/// One line of JSON for scripts: what was requested and what is so.
pub fn report(input: &InputState, audio: &AudioState) -> Value {
    let input = match input {
        InputState::NotRequested => json!({"requested": false, "state": "off"}),
        InputState::Enabled => json!({"requested": true, "state": "enabled"}),
        InputState::BlockedByHost => json!({"requested": true, "state": "blocked_by_host"}),
    };
    let audio = match audio {
        AudioState::NotRequested => json!({"requested": false, "state": "off"}),
        AudioState::Waiting => json!({"requested": true, "state": "waiting", "granted": false}),
        AudioState::Playing { packets } => {
            json!({"requested": true, "state": "playing", "granted": true, "packets": packets})
        }
        AudioState::Failed(reason) => {
            json!({"requested": true, "state": "failed", "granted": false, "reason": reason})
        }
    };
    json!({"version": 1, "capabilities": {"input": input, "audio": audio}})
}

/// Where `show_window` writes. A guest's stdout is a JSON-lines contract for
/// scripts, so in guest mode only JSON values reach it and every human line
/// (the streaming banner, statistics, the connection log) goes to stderr.
/// Outside guest mode both go to stdout, as before.
pub struct Output<O: std::io::Write, E: std::io::Write> {
    guest: bool,
    out: O,
    err: E,
}

impl<O: std::io::Write, E: std::io::Write> Output<O, E> {
    pub fn new(guest: bool, out: O, err: E) -> Self {
        Output { guest, out, err }
    }

    /// A machine-readable line: always stdout.
    pub fn json(&mut self, value: &Value) {
        let _ = writeln!(self.out, "{value}");
    }

    /// A human diagnostic line: stderr for a guest, stdout otherwise.
    pub fn note(&mut self, line: &str) {
        let _ = if self.guest {
            writeln!(self.err, "{line}")
        } else {
            writeln!(self.out, "{line}")
        };
    }
}

/// Whether `pacat` (which plays a guest window's sound) can be started: a
/// non-empty `PATH` entry holds an executable file of that name. A probe
/// only; starting it can still fail, and that is reported as `failed` too.
#[cfg(target_os = "linux")]
pub fn player_available(path: Option<&std::ffi::OsStr>) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Some(path) = path else { return false };
    std::env::split_paths(path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| {
            std::fs::metadata(dir.join("pacat"))
                .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windowcast_protocol::{ContentHint, WindowId};

    #[test]
    fn guest_stdout_is_only_json_and_diagnostics_go_to_stderr() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        {
            let mut output = Output::new(true, &mut out, &mut err);
            output.note("streaming Title (app)");
            output.json(&report(
                &InputState::NotRequested,
                &AudioState::NotRequested,
            ));
            output.note("Software H264 via OpenH264: (1, 1) 30.0 fps");
            output.note("connected to the host");
        }
        let out = String::from_utf8(out).unwrap();
        assert!(!out.is_empty());
        for line in out.lines() {
            serde_json::from_str::<Value>(line).expect("stdout line is not JSON");
        }
        let err = String::from_utf8(err).unwrap();
        assert_eq!(err.lines().count(), 3);
        assert!(err.contains("streaming Title (app)"));
    }

    #[test]
    fn outside_guest_mode_lines_stay_on_stdout() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        Output::new(false, &mut out, &mut err).note("streaming Title (app)");
        assert_eq!(out, b"streaming Title (app)\n");
        assert!(err.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_sound_player_probe_reads_the_given_path_only() {
        use std::os::unix::fs::PermissionsExt;
        assert!(!player_available(None));
        assert!(!player_available(Some("".as_ref())));
        let dir = std::env::temp_dir().join(format!(
            "windowcast-probe-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        // `create_dir` fails if the name exists: nothing is reused or removed.
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("pacat");
        std::fs::write(&file, b"#!/bin/sh\n").unwrap();
        assert!(!player_available(Some(dir.as_os_str())), "not executable");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(player_available(Some(dir.as_os_str())));
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn window(id: u64, kind: WindowKind, owner: Option<u64>) -> WindowInfo {
        WindowInfo {
            id: WindowId(id),
            title: "t".into(),
            app_id: "a".into(),
            width: 1,
            height: 1,
            focused: false,
            content: ContentHint::Game,
            owner: owner.map(WindowId),
            kind,
            position: None,
        }
    }

    #[test]
    fn nothing_is_requested_unless_the_user_says_so() {
        let command = args(&["--guest-window", "h:1", "id", "7"]);
        assert_eq!(
            parse(&command).unwrap(),
            Command::Show {
                address: "h:1",
                host_id: "id",
                window: 7,
                requested: Requested::default()
            }
        );
        let command = args(&["--guest-window", "h:1", "id", "7", "--audio", "--input"]);
        assert!(matches!(
            parse(&command).unwrap(),
            Command::Show {
                requested: Requested {
                    audio: true,
                    input: true
                },
                ..
            }
        ));
        let command = args(&["--guest-window", "h:1", "id", "7", "--input"]);
        assert!(matches!(
            parse(&command).unwrap(),
            Command::Show {
                requested: Requested {
                    audio: false,
                    input: true
                },
                ..
            }
        ));
    }

    #[test]
    fn unknown_options_and_bad_ids_are_refused() {
        assert!(parse(&args(&["--guest-window", "h:1", "id", "7", "--root"])).is_err());
        assert!(parse(&args(&["--guest-window", "h:1", "id", "-1"])).is_err());
        assert!(parse(&args(&["--guest-window", "h:1", "id"])).is_err());
        assert!(parse(&args(&["--guest-windows", "h:1", "--input"])).is_err());
        assert_eq!(
            parse(&args(&["--guest-windows", "h:1"])).unwrap(),
            Command::List { address: "h:1" }
        );
    }

    #[test]
    fn a_different_or_empty_identity_is_not_the_selected_host() {
        assert!(same_host("abc", "abc"));
        assert!(!same_host("abc", "abd"));
        assert!(!same_host("", ""));
        assert!(!same_host("abc", ""));
    }

    #[test]
    fn only_top_level_application_windows_are_listed() {
        let windows = [
            window(1, WindowKind::Normal, None),
            window(2, WindowKind::Normal, Some(1)),
            window(3, WindowKind::Display, None),
            window(FIRST_DISPLAY_WINDOW_ID, WindowKind::Normal, None),
        ];
        let listed = listing("host", &windows);
        let ids: Vec<_> = listed["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["1"]);
        // A list never claims sound or input.
        assert_eq!(listed["audio"], false);
        assert_eq!(listed["input"], false);
    }

    #[test]
    fn input_follows_the_request_and_the_hosts_refusal() {
        let none = Requested::default();
        let input = Requested {
            input: true,
            audio: false,
        };
        assert!(!sends_input(none, false));
        assert!(!sends_input(none, true));
        assert!(sends_input(input, false));
        // The host's refusal beats the request, and its lifting restores it.
        assert!(!sends_input(input, true));
        assert_eq!(input_state(input, true), InputState::BlockedByHost);
        assert_eq!(input_state(input, false), InputState::Enabled);
    }

    #[test]
    fn sound_is_granted_only_by_a_played_packet() {
        let none = Requested::default();
        let audio = Requested {
            audio: true,
            input: false,
        };
        assert_eq!(audio_state(none, 9, None), AudioState::NotRequested);
        assert_eq!(audio_state(audio, 0, None), AudioState::Waiting);
        assert_eq!(
            audio_state(audio, 3, None),
            AudioState::Playing { packets: 3 }
        );
        assert!(matches!(
            audio_state(audio, 3, Some("no pacat")),
            AudioState::Failed(_)
        ));
    }

    #[test]
    fn the_report_never_calls_a_request_a_grant() {
        let audio = Requested {
            audio: true,
            input: true,
        };
        let waiting = report(&input_state(audio, true), &audio_state(audio, 0, None));
        assert_eq!(waiting["capabilities"]["audio"]["granted"], false);
        assert_eq!(waiting["capabilities"]["input"]["state"], "blocked_by_host");
        let playing = report(&input_state(audio, false), &audio_state(audio, 5, None));
        assert_eq!(playing["capabilities"]["audio"]["granted"], true);
        assert_eq!(playing["capabilities"]["input"]["state"], "enabled");
        let off = report(&InputState::NotRequested, &AudioState::NotRequested);
        assert_eq!(off["capabilities"]["audio"]["requested"], false);
    }
}
