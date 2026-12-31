> Historical design notes. Current host admission and the active protocol are authoritative. The portable jitter buffer is a tested helper, not yet selected by any client playback pipeline.

# Input, audio and authorization: what exists and what is left

Written 2026-12-02 against `main` at `67c1e55` (v0.39.0), for
mytop-project/tracker#108 (input), #109 (audio), #114 (adaptive quality) and
the whole-desktop work in #112. The tracker bodies are dated 2026-09-28 and
are out of date: most of what they list as missing is built. Nothing here
was compiled or run on the workstation (no Rust toolchain); see "Evidence".

## Input, end to end

1. **Client** builds an `InputEvent` (`protocol/src/lib.rs`) and calls
   `ClientSession::send_input` (`client-core/src/lib.rs`), which sends
   `ControlMessage::Input` on the control channel. Clipboard is its own
   message, `ControlMessage::Clipboard`, both ways.
2. **Host** (`host-core/src/lib.rs`, `Serving::handle`): drops the event when
   the policy decision says `input == Some(false)`; otherwise `Serving::input`
   keeps only events for windows the session streams (an event naming a window
   sets the session's focus; keys, text and gamepads need a streamed focus) and
   queues them on a per-session input thread (`deliver_input`), which tracks
   held keys, buttons and touches and releases them when the session ends, and
   routes gamepads to virtual pads (`gamepad.rs`).
3. **Agent** implements `WindowSource::input` (and `gamepads`, `set_clipboard`):
   Linux in `agent-linux/src/input.rs` (virtual pointer and keyboard, sway for
   window geometry) and `gamepad.rs` (uinput); Windows in
   `agent-windows/src/input.rs`, `posted.rs`, `gamepad.rs`.
4. **Other backends** have their own input paths under the same host input
   rule: GameStream (`gamestream/src/input.rs`), RDP and RemoteApp (`rdp/`),
   VNC (`vnc/`).

### Against the #108 list

| Item | State |
| --- | --- |
| Mouse (absolute, scroll, buttons) | Built: `PointerMove`/`PointerButton`/`PointerScroll`, normalized to the streamed picture. |
| Relative mouse | **Missing.** No relative-motion event; games that capture the pointer need one. |
| Keyboard | Built: evdev keycodes plus `Text` for IME. Layout handling is a US keymap on Linux (`input.rs`). |
| Touch | Built: `Touch` with phases. |
| Gamepad | Built: Xbox layout, four pads, `GamepadGone`. Rumble comes back to the client (`GamepadRumble`, protocol 18) from Linux uinput pads and Windows ViGEm pads, two motors, at most 2 s per message and renewed while held; only for pads the client itself sent, and stopped when the pad goes, input is revoked or the session ends. Played by the Windows viewer (XInput) and the Android viewer (vibrator); not yet on physical controllers in testing. |
| Clipboard | Text only, both ways, up to `MAX_CLIPBOARD_BYTES` (60 KiB). Windows hosts; Linux hosts through the compositor's data-control protocol when sharing is turned on. No images or files (files have their own `host-core/src/files.rs`). |
| Whole desktop | **Not built**: `StreamTarget::Desktop` is refused ("not supported by this host"). Capture is the `windowcast` session's work (`agent-linux`); the protocol-side authorization is in "Authorization" below. |

## Audio, end to end

Host to client: `AudioSource` (agent captures 48 kHz stereo i16: PulseAudio per
window on Linux, WASAPI on Windows) -> `OpusPackets` (20 ms) -> `feed_audio` ->
`AudioTrack::write_packet` (one Opus RTP track per window that has sound,
attached by `Host::start_audio`). Client: `RemoteAudio::next_packet` in
`transport/src/audio.rs` (carries the RTP timestamp and an `after_loss` flag) ->
a 50-packet queue per window in `client-core` -> `ClientSession::next_audio`.
Playback is the embedder's: the Windows viewer decodes and plays through WASAPI
with a 60 ms start and 150 ms cap, dropping the oldest on overflow, and
concealing a loss through Opus when `after_loss` is set.

Microphone back to the host: the client attaches a microphone track,
`receive_microphone` decodes it into a `MicrophoneSink` (a virtual microphone,
`agent-linux/src/microphone.rs`, `agent-windows/src/microphone.rs`).

### Against #109

| Item | State |
| --- | --- |
| Per-window host audio, Linux and Windows | Built. |
| Whole-desktop audio | Built on Linux after this note was written (`DesktopAudio`, explicit Desktop grant only; see BACKENDS.md). Not built on Windows. |
| Microphone back | Built, but on `main` the host takes a client's microphone with **no policy check** (`receive_microphone` ignores `decision`). `review/ci-whole-desktop` passes `decision.input != Some(false)` into it; this should land. |
| Jitter handling | Ordering was not done anywhere: the transport reports a loss flag, the Windows player keeps a sample queue. New: `client-core/src/jitter.rs`, a tested reorder/loss/late buffer any player can use (not wired into a player yet). |
| Android / other players | Not covered here; they poll `next_audio` themselves. |

## Authorization model

Rules, in the order they were decided:

1. **Users pick first** what to share (an app, a window, or a desktop); the
   protocol is then negotiated automatically (`protocol/src/selection.rs`,
   `BackendRule`), with a manual override left to the client.
2. **Windows and RemoteApp keep their path.** A window stream takes input
   unless policy bars input, exactly as before, and a session can reach only
   the windows it streams (`docs/SECURITY.md`, "Input reaches only the windows
   a session streams").
3. **A whole desktop is a separate grant**, because it shows and reaches
   everything on the screen. Policy now has two opt-in flags beside `input`
   (`accounts/src/policy.rs`): `Rule::desktop` (may stream a desktop) and
   `Rule::desktop_input` (may also drive it). Both default to no, including
   when there are no rules, so existing hosts do not start offering desktops.
   Input to a desktop needs `desktop_input` **and** `desktop` **and** not
   `input == Some(false)`; window input does not carry over to a desktop and a
   view-only desktop is possible.
4. `host-core/src/input_gate.rs` is the pure decision function for this
   (`InputGate::check` judges an event by the stream it names or, for keys,
   text and gamepads, by the session's focus; `clipboard_allowed` applies the
   same grants to the clipboard). It is tested on its own.
5. The Windows secure screen keeps its own helper and consent
   (`docs/SECURITY.md`); a desktop grant never implies it.

### Not wired yet (deliberately)

`input_gate` is not called from `Serving::input` and `Serving::handle` does not
parse `StreamTarget::Desktop`, because `review/ci-whole-desktop` rewrites those
exact regions of `host-core/src/lib.rs` (a `SessionInput`, an
`accepts_remote_input` hook, feed lifetime changes). Wiring it now would be a
guaranteed merge conflict. Once that branch lands: build the gate from
`self.decision` in `Serving::open`, call `check` in `Serving::input` with a
`scope_of` over `self.streams`, and add a `Desktop` arm to `handle` that
requires `decision.desktop_allowed()` and answers a refusal reason otherwise.

## Evidence

Local: nothing compiled or run (no toolchain). The code and tests in this
branch were checked by reading only; CI is the first compile.

## Next slices

1. Wire `InputGate` and the `Desktop` target into `host-core` after the
   whole-desktop branch lands (above).
2. Gate `receive_microphone` on the same decision (also in that branch).
3. Relative mouse event in `protocol` and both agents.
4. Adopt `client-core::jitter` in the Windows player (`client-windows` is the
   other session's) and expose its stats through `next_audio` for #114's overlay.
5. Stats for #114: `StreamQuality` and `quality::Controller` exist; the client
   overlay needs decode-side drop counts and audio jitter stats.
6. #113: check what `discovery` and `rendezvous` lack (TURN deployment, wake
   on LAN) before slicing.
7. #110/#111: read `gamestream`, `rdp` and `vnc` against `docs/BACKENDS.md`.
