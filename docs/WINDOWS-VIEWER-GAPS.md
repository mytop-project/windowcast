> Historical design notes. Current protocol, implementation and explicit per-peer capability grants supersede any conflicting assumptions below.

# Windows desktop-viewer path: gaps against #112, #108, #109

Read from the code on this branch (`client-windows`, `client-core`,
`app/src/client.rs`, `host-core`, `transport`, `identity`, `pairing`). "Tested"
means a test exists in the tree; nothing here is live-verified on a Windows
machine.

| Area | What the code does | Gap | Offline-fixable |
| --- | --- | --- | --- |
| Reconnect (viewer) | `Event::Closed` in `app/src/client.rs` cleared the session and showed "the host closed the session". The user reconnected by hand. | No automatic resume. Fixed here: `reconnect.rs` schedule (1, 2, 4, 8, 15, 30, 30, 30 s, then give up), resume by pinned identity only, never a PIN, stops on any manual connect or disconnect. Schedule unit-tested; the wiring is built by CI only and not run against a host. | yes (done) |
| Reconnect (host) | Windows GameStream and audio teardown are bounded on disconnect (commits on `integration/windows-reconnect`). | No test that a second session starts after the first drops, with the real WASAPI capture. | no (needs Windows) |
| Reconnect (away from the LAN) | `connect` falls back to `connect_away` for a saved host when LAN fails and pin is none. | Auto-reconnect inherits that fallback; its 90 s wait makes one attempt long. | design |
| Input authorization (host) | `Session::handle` drops `Input` and `Clipboard` when the peer's decision is view-only or the source refuses input; `Session::input` only reaches windows the session streams. Authoritative. | A whole-desktop stream has no equivalent target to check; see WHOLE-DESKTOP.md (desktop-input grant). | design, then yes |
| Input authorization (client) | `send_input` and `set_clipboard` discard input once `HostState.remote_input_blocked` is true. | Before the first `HostState` the flag is false, so input is sent and the host drops it. Harmless (the host decides) but the viewer shows no blocked state in that window. | yes, low value |
| Audio (viewer) | `client-windows/src/audio.rs`: Opus decode, WASAPI playback on its own thread. | No offline test of the decode-to-sample path; the playback device is Windows-only. | partly: the Opus decode and resample steps if separated from WASAPI |
| Audio (host, Linux) | `agent-linux/src/audio.rs` per-window PulseAudio capture; tested under CI with a tone (`tests/sway.rs`, `WINDOWCAST_TEST_PULSE`). | Whole-desktop audio (`DesktopAudio`, the default playback sink's monitor, only under an explicit Desktop grant) has the isolated virtual-sink fixture `agent-linux/tests/desktop-audio-fixture.sh`, not a hardware run. | partly: hardware playback |
| Desktop picture | The viewer opens a window per `WindowId`. | No monitor window mode, title or "whole desktop" indicator. | after the protocol change |
| Pairing / identity | SPAKE2 + signed transcript, pinned `TrustStore`, 60 s PIN lockout. Tests in `pairing`, `identity`, `transport`. | No revoke action reachable from a UI; no host-side confirmation of a new device found in the app. | needs a `HostControl` action |

What this note does not claim: any Windows run, any stream to a real viewer,
or any whole-desktop pass.
