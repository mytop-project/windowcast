> Historical design notes. Current protocol, implementation and explicit per-peer capability grants supersede any conflicting assumptions below.

# Architecture map: host-core, transport, identity, pairing, agent-linux

A reading guide to how one streamed window or monitor gets from a host to a
client, written from the code at the commit this file was added in. For the
backends and why they exist read [BACKENDS.md](BACKENDS.md); for the threat
model read [SECURITY.md](SECURITY.md). Where this file and the code
disagree, the code is right.

## Layers, bottom to top

| Crate | Owns | Does not own |
| --- | --- | --- |
| `protocol` | Wire types: `ControlMessage`, `WindowInfo`, `WindowKind`, `StreamTarget` (`Window`, `Game`, `Desktop`), `StreamBackend`, `InputEvent`, `HostState`. Pure data and codec. | Networking, crypto, capture. |
| `identity` | A persistent Ed25519 identity per peer (`Identity`, `PeerId`) and the pinned-peer list (`TrustStore`, one hex id per line). | Pairing, sessions. |
| `pairing` | SPAKE2 seeded by the host's PIN, and `exchange`: the hellos, the transcript both sides sign, and the proofs. No I/O. Shared with droidtop-agent, each caller naming its own exchange label so transcripts cannot cross. | Framing, sockets. |
| `transport` | One WebRTC `PeerConnection` per client/host session: a pre-negotiated control data channel (id 0), one video track per streamed window, audio tracks. `signaling` runs the signed offer/answer over an untrusted byte stream. `remote`, `punched` and `conduit` reach a paired peer away from the LAN (STUN, Syncthing discovery, UDP punching, or a tunnel someone else owns). | What is captured. |
| `rendezvous`, `discovery` | Away-from-LAN addresses; LAN beacons and Wake-on-LAN. Addresses only, never session bytes. | Trust: a beacon is never trusted. |
| `host-core` (crate `windowcast-host`) | Everything a host does that is not OS-specific: the `WindowSource` trait, `run`, `HostControl`, PIN lockout, the trusted-client list, accounts, per-peer decisions, stream start and stop, backend and codec choice, adaptive quality, compatibility mode, remote reach, files, watch, chat. | Capture and injection. |
| `agent-linux`, `agent-windows`, `agent-android`, `agent-macos` | An implementation of `WindowSource` for one OS. | Pairing, sessions. |
| `ffmpeg` (crate `windowcast-ffmpeg`) | GPU H.264 encoders (NVENC, VA-API, AMF) through an FFmpeg loaded at run time; its API is `ffmpeg/API.md`. | Choosing an encoder (`agent-linux::encode` does), linking FFmpeg. |
| `client-core` | The client's C interface; frames out, input in. | Presenting. |
| `client-windows` | Media Foundation decode into D3D11, a native window per stream, WASAPI audio, input capture. Also a Wayland client (`linux.rs`). | Pairing, transport. |
| `app` | The reference application: egui host and client roles (`gui.rs`, `host.rs`, `client.rs`). | The library. |

## How a session comes up

1. **Identity.** Each side loads or makes its Ed25519 identity.
2. **First contact (`Pair`).** The host shows a PIN (`HostControl`; the
   desktop app's host window, `app/src/gui.rs`). The client sends it nowhere:
   `signaling::connect` and `signaling::accept` run SPAKE2 seeded with it, then
   each side sends its SDP with a proof (signature by identity, HMAC tag by the
   PIN-derived key) over a transcript that binds the mode, both nonces, both
   identities and the whole SDP. A wrong PIN is caught here, and the host locks
   pairing for `PAIRING_LOCKOUT` (60 s) after failures
   (`host-core/src/lib.rs`).
3. **Later contacts (`Resume`).** The same exchange without the PIN: the
   signer must already be in the `TrustStore`. `Account` mode registers a device
   under an account instead (see [ACCOUNTS.md](ACCOUNTS.md)).
4. **Session.** ICE and DTLS come up; the control channel carries
   `ControlMessage`s. The host is the only side that renegotiates (attach or
   detach a window track), so offers never collide.

## What the host does with a client (host-core)

- `WindowSource` (`host-core/src/lib.rs`) is the whole OS surface: `list_windows`,
  `encoders`, `backends`, `open` (per window), `open_desktop` (a window cut from
  its screen), `open_audio`, `microphone`, `gamepads`, `input`, `clipboard`,
  `host_state`, `accepts_remote_input`, `set_private_session`, `handoff`.
- A per-peer **decision** (policy or account) can say `input == Some(false)`
  (view-only). `Session::handle` drops `ControlMessage::Input` and clipboard
  writes then, and `push_host_state` tells the client `remote_input_blocked`
  (also true when the source's `accepts_remote_input()` is false).
- `Session::input` only forwards input for a window the same session streams:
  "the client cannot reach any other window on the host". This is the one
  authorization gate on input, and the reason whole-desktop input needs its
  own (see [WHOLE-DESKTOP.md](WHOLE-DESKTOP.md)).
- `start` picks the backend with `selection::serve(requested, offered)`:
  `Native` (per-window capture), `Desktop` (window cut from a whole-output
  capture), or hands off to RDP, GameStream or VNC. Session-track backends
  attach a video track and feed it frames from a blocking thread.
- `StreamTarget::Desktop` exists in the protocol, but `Session::handle`
  answers any `StreamStartRequest` whose target is not a `Window` with
  "not supported by this host". There is no whole-desktop stream in host-core
  today.

## agent-linux, file by file

- `display.rs`: which Wayland display the agent serves (the seat's, or a
  private session's), and a generation counter that changes when that switches.
  A capture opened on one generation never follows to another.
- `toplevels.rs`: window listing with `ext-foreign-toplevel-list-v1` (wlr
  manager as fallback for the list only). A window's `WindowId` is a hash of the
  protocol identifier (`window_id`). Sizes come from sway when present.
- `capture.rs`: `ext-image-copy-capture-v1` into a `memfd` `wl_shm` buffer
  (XRGB or ARGB, BGRA in memory), double buffered (`back` is the compositor's,
  `front` is the last completed picture). Constructors:
  - `Capture::window(id)`: the toplevel capture source.
  - `Capture::desktop(id)`: the window's output captured with the window's
    rectangle cut out (needs sway for the rectangle).
  - `Capture::granted_window(socket)`: a private socket on which the compositor
    granted exactly one window.
  - `Capture::output(name)`: a whole output, no cut, no sway, no toplevel
    list. Added with this file; see [WHOLE-DESKTOP.md](WHOLE-DESKTOP.md).
- `source.rs`: `LinuxSource` (`Full`, `WindowOnly`, `VideoOnly` modes) and
  `GrantedWindowSource`; `WindowStream` paces, encodes with OpenH264 and
  applies adaptive quality. A static picture is resent once a second.
- `input.rs`: virtual pointer and keyboard (wlroots protocols; positions from
  sway). `gamepad.rs`: uinput pads. `audio.rs`, `microphone.rs`: PulseAudio
  (or PipeWire's pulse server). `private.rs`: the headless-sway private session.
- `sway.rs`: sway IPC (windows, outputs, focus). Everything sway-specific is
  here, which is why input and the desktop crop need sway.

## UI and pairing, for the krdp plan

The PIN is shown by the egui host window (`app/src/gui.rs`, `snapshot.pin`) and typed in the client panel; there is no expiry, lockout state or host-side confirmation of the new device in the UI. See [KRDP-UI-PLAN.md](KRDP-UI-PLAN.md).

## Tests today

- Unit tests live next to the code; `agent-linux/src/capture.rs` now holds the
  pure logic's (output choice, transform acceptance, format and buffer-size
  rules, crop arithmetic).
- `agent-linux/tests/sway.rs` (end to end under a headless sway), `lock.rs`,
  `private.rs`, `gamepad.rs`, and `output.rs` (whole-output capture) run where
  `WINDOWCAST_TEST_SWAY` and friends are set; CI sets them in
  `.github/workflows/ci.yml`.
- Nothing runs against KWin. No test captures a KDE monitor.
