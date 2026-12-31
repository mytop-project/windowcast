# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Linux whole-display streams can carry the seat's desktop playback mix, only when the application grants Desktop streaming explicitly. It records the default playback sink's verified monitor (never the default recording source or a microphone) and ends, without rerouting, if the sink, its monitor, the compositor or the grant changes. Pairing alone, a game-window grant and video-only sources stay silent, and per-window sound is unchanged. `agent-linux/tests/desktop-audio-fixture.sh` checks it against isolated virtual sinks, with no hardware and no existing sound server.

### Changed

- Hosts and viewers negotiate the protocol version instead of requiring the same one (mytop-project/tracker#1035; the owner, 2026-12-31: "We need libraries to include a range of compatibility, not direct version ties"). A session runs at the highest version both sides speak, from `MIN_PROTOCOL_VERSION` (17) to `PROTOCOL_VERSION` (18), so a 0.41 viewer connects to a 0.40 host and the other way round, and Droidtop Agent, OniiDroid and Pythia no longer have to update together with a host. A message newer than the session's version is left out (`ControlMessage::since`, `encode_at`): a 17 client gets no rumble. A 0.40 host that refuses an 18 offer is dialled again at 17 (`connect_at`, `retry_version`) on the direct, sign-in and away-from-the-LAN paths; over a conduit the caller owns the stream, so `connect_over_at` and `ClientError::retry_version` let it dial again. `Session::protocol_version`, `ClientSession::protocol_version` and `features_off` (C: `windowcast_session_protocol_version`, `windowcast_session_features_off`) say what an older host leaves out, for "Some features are off because HOST runs an older Windowcast: controller rumble.", which the Android viewer, the desktop app (Windows and Linux) and `windowcast-client` show A peer outside the range is told which side to update: "The other device has an older Windowcast ... Update Windowcast on it to connect." or "The other device needs a newer Windowcast ... Update Windowcast on this device to connect."
- `compat.toml` declares the protocol's current and minimum, which oniidroid-platforms' library spec check holds to its rules.
- Windowcast's own programs and libraries (transport, host-core, client-core, the agents, the app and the tools) call identity, trusted devices and pairing through the shared library libonii-windowcast (mytop-project/tracker#1035) instead of carrying their own copy. Builds stage the library first (`abi/stage-lib.sh`, `android/build-native.sh`); the .deb and .rpm depend on `libonii-windowcast0.41`, the Alpine viewer on its new `libonii-windowcast` subpackage, and the portable Linux programs, the Windows programs and the Android library carry their copy beside the program. Each program checks the library's version at start and says which one it needs when the installed one is too old.

## [0.41.0] - 2026-12-31

### Added
- Guest app windows on Linux (`--guest-window`) can ask for sound (`--audio`) and input (`--input`); both are off unless asked for, and the host's own consent decides. The viewer reports each as requested versus actual (`playing` only once a host packet was decoded and played; input `blocked_by_host` follows the host's remote-input-blocked state live, both ways). Sound is decoded by the new `windowcast_client::playback` and played through `pacat`. Ordinary Linux stream windows are unchanged and stay silent.
- `cli-tools/tests/guest.rs`: synthetic loopback checks of granted tone audio and input scoping, revocation, denial, host-refused input and a host with another identity.
- `windowcast-agent-macos`, the macOS host agent (macOS 13 or later): it lists the shareable windows and streams one at a time through ScreenCaptureKit, with its application's sound, encoded with OpenH264. It lists and captures nothing until the Mac gives it the Screen Recording permission, and takes no input yet. CI builds and tests it on a hosted Mac; a capture on a real Mac is still to be done.
- The Linux host shares the clipboard's text through the compositor's data-control protocol (`ext-data-control-v1`, or `zwlr-data-control-v1`) when its owner turns it on (`--share-clipboard`, or the app's "Share the clipboard"); off, it never touches the clipboard. Selections without text, or with more than 60 KiB, are not shared.
- Rumble back to the client's gamepads (protocol 18, `ControlMessage::GamepadRumble`): a game's force feedback on a Linux uinput pad (FF_RUMBLE only; other effects are refused) or a Windows ViGEm pad goes back to the client that owns that pad, two motors, bounded to 2 s per message and renewed while held. The Windows viewer plays it through XInput and the Android viewer through the pad's vibrator. Pads the client never sent, or that are gone, get nothing.
- The Linux host encodes on the GPU through FFmpeg: NVENC (`h264_nvenc`), VA-API (`h264_vaapi`, Intel and AMD) and AMF (`h264_amf`), with the same low-latency settings as the Windows encoders. FFmpeg is loaded when the host starts, not linked, so a computer without it still streams with OpenH264. `--encoder auto|nvenc|vaapi|amf|openh264` picks one; `auto` takes the first that opens and falls back to OpenH264, and the host prints which one it streams with.
- The user picks which FFmpeg the GPU encoders come from: `--ffmpeg auto|system|bundled|<folder>`, and the same choice in the app's sharing settings on Linux. `auto` takes the system's, else one shipped beside windowcast (`ffmpeg/` next to the binary, or `lib/windowcast/ffmpeg`). FFmpeg 4.4 to 8 (libavcodec 58 to 62) is taken: the build lays out each release's structures from headers that `packaging/linux/ffmpeg-headers.sh` fetches at pinned commits, so one package uses the FFmpeg of Ubuntu, Debian, Fedora, Bazzite or Arch. The .deb and .rpm recommend it. No FFmpeg ships with windowcast yet: `bundled` looks for one in those folders and says so when there is none.
- An encoder is listed as working only after it has turned test pictures into H.264, not when it merely opens; a GPU encoder that fails during a stream is replaced by OpenH264 for that stream, keyframe first, and under `auto` later streams no longer try GPU encoders.
- New crate `windowcast-ffmpeg`. It builds its FFmpeg support from the headers in `WINDOWCAST_FFMPEG_INCLUDES`, `WINDOWCAST_FFMPEG_INCLUDE` or pkg-config's libavcodec, and without any builds with no GPU encoders.

### Changed
- `PROTOCOL_VERSION` is 18: hosts and viewers must update together, as must apps that embed either (Droidtop Agent, OniiDroid, Pythia).
- Clipboard text over `MAX_CLIPBOARD_BYTES` (60 KiB) is no longer sent or written either way, and a session stops sharing the clipboard the moment its consent is taken back.

## [0.40.1] - 2026-12-12

### Added
- `GrantedWindowSource` takes remote input for its window while the Mytop compositor grants control through `mytop-window-control-v1` (agent-linux/protocols), a grant separate from capture that the person at the computer gives and takes back. The viewer's input-blocked report follows the grant as it changes. Pointer, wheel, keys, typed text (US layout) and touch as a left button reach that window only.
- `WindowSource::allows_compatibility` says whether a window may enter compatibility mode; by default, whenever remote input is allowed. Compositor grants never allow it.

### Fixed
- The Android library's host bridge (`libwindowcast_host_jni.so`) names `libwindowcast_host_android.so` by name instead of by a path on the build machine, so Android can load it. The host library now has its own SONAME, as the client library already did, and CI checks both bridges.

## [0.40.0] - 2026-12-11

### Added
- The Linux host runs under KDE Plasma, through KWin's own window, screencast and input protocols. `SeatSource` picks KWin or the wlroots protocols for the session it finds.
- Whole-desktop mode: each display is listed beside the windows (`WindowKind::Display`, `WindowId::display`) and streams, takes input and ends as a window does, on sway, KDE Plasma and Windows.
- The Windows viewer sends up to four XInput gamepads to the host from the stream window in front while it sends input. A window that loses the front lets go of every button and keeps the host's pad plugged in.
- `serve_until` runs a host until a switch turns it off, then ends the sessions it started, so an application can pause sharing and share again.
- Linux embedders can use `LinuxSource::window_only` to disallow desktop crop capture.
- Linux embedders can use `LinuxSource::video_only` for per-window video without audio, remote input, or remote session switching.
- Linux embedders can open a single compositor-granted capture over a private Wayland socket without a second connection.
- `GrantedWindowSource` serves one video stream from a private compositor grant through the embeddable host API.
- Desktop and Android viewers show when the host or session policy blocks remote window input. The shared client stops sending window input after that report.

### Changed
- The reference app works like Parsec's: one app shares this computer in the background and lists your other computers to connect to, with no role to choose. It has one window with "This computer" at the top (shared or paused, the pairing PIN, approved devices) and the sharing settings in Settings. Closing the window leaves it in the tray, still sharing; it starts with the computer unless that is turned off; another launch opens the running app's window. When the Linux host agent's service already shares the computer, the app leaves sharing to it. `--role` is still accepted: `client` leaves sharing off for that run, and older configuration files set to client-only start with sharing paused.
- The host-state message uses protocol 17. Hosts and viewers require matching protocol versions. Update embedded hosts such as Droidtop Agent together with their viewers, including Droidtop's pinned Android library.

### Fixed
- An updated host sends its protocol version when a viewer connects with a mismatched version, so the viewer can explain why it could not connect.
- Linux capture releases a one-use window grant when the viewer stops while capture is still waiting for the first frame. A signal interrupting a Wayland poll no longer revokes the grant.
- Linux Wayland capture handles already queued frame events without waiting for another socket wakeup and checks the frame deadline before retrying a failed capture.
- When a window resize invalidates the capture buffers, Windowcast discards the old picture and waits for replacement constraints within the caller's frame timeout.
- Linux capture stops publishing old pictures as soon as it receives a new buffer constraint batch.
- Linux window discovery discards a list if the host switches compositor sessions while collecting it.
- The Sway input adapter drops remote key and text events when the target window cannot be focused.
- Sway desktop-crop capture skips frames when the selected window's crop changes or moves to another output.
- Sway desktop-crop capture refuses rotated or mirrored buffers until crop coordinates can be transformed.

## [0.39.0] - 2026-11-05

### Changed
- IronRDP comes from its repository at master (`f96f664abf0b`), on `sspi` 0.23.1 and `winscard` 0.4.1 as published, instead
  of patched copies of `ironrdp-connector` 0.10, `sspi` 0.21.3 and `winscard` 0.3.4 under `vendor/`, which are gone.
  sspi 0.21.3 pinned `ed25519-dalek = "=3.0.0-rc.1"`, and a `[patch]` does not reach programs that depend on
  windowcast, so droidtop-agent and droidtop could not also take russh 0.65 for SFTP (mytop-project/tracker#573). The RDP
  host and client are moved to that IronRDP (mouse buttons carry their position, the display trait takes a context,
  RAIL capability sets are typed, the connector says if the server redirects); RDP itself is unchanged.

### Added
- `serve_over` (host) and `WindowcastClient::connect_over` (client): one session over a signaling stream and a
  conduit another program carries (mytop-project/tracker#113), as droidtop-agent's WireGuard tunnel carries them (its side
  link and its datagrams). Only a host or client already trusted gets in; there is no PIN pairing over it.

## [0.38.0] - 2026-11-05

### Changed
- GameStream's control thread waits on its socket instead of waking every millisecond: traffic and a queued
  message (a loopback datagram from the sender) wake it at once, and ENet's timers get a look every 10 ms at most
  (mytop-project/tracker#760).

### Added
- An Android host (mytop-project/tracker#615): `dev.windowcast.host.AndroidHost` runs each app on a virtual display of
  its own, encoded by MediaCodec straight from the display's surface, and `windowcast-agent-android` serves them
  as one window per app. It runs as the shell user, through Shizuku or Sui. Input, sound and the in-container
  client come next.

### Added
- The reference app's client role shows streams on Linux (mytop-project/tracker#615): each streamed window opens as a
  Wayland window of its own (xdg-shell), H.264 decoded by OpenH264 into `wl_shm` buffers, with pointer, wheel and
  keys going to the host while input is on. Before, Linux said "this platform has no native stream window yet".
  It is the client inside droidtop's Linux container for the Android host.

### Added
- `HostControl::limit_device`: a host application can limit one paired device to the windows a few globs match (app
  id or title), on top of the host's policy (mytop-project/tracker#116). droidtop-agent uses it so a handheld that
  started a game sees only that game's windows. It is the policy's own window filter (`Decision::limited_to`),
  not a second one.

### Added
- `Session::over_conduit`: a session carried by a tunnel another program owns, such as droidtop-agent's WireGuard
  tunnel (mytop-project/tracker#113). The session binds loopback only. A bridge socket stands in for the peer, every
  remote description names it as the peer's one candidate, and the datagrams go through the `conduit::Conduit`
  queues. ICE, DTLS, the control channel and the media are unchanged. `Session::conduit_counts` says how many
  datagrams went each way.
- `windowcast-record`: local recording (mytop-project/tracker#429). `Recorder` writes a watched window's H.264 frames and
  its Opus sound into a Matroska file exactly as they arrived, with no decoding or encoding. It is written as it
  goes, so a recording that is cut short still plays. Each stream is placed by the wall clock at its first packet,
  then by its own RTP clock. H.265 and AV1 are refused with a reason for now.
- Recording a shown window from a client: `ClientSession::start_recording` and `stop_recording`, in C
  `windowcast_session_start_recording` and `windowcast_session_stop_recording`, and in the Android library
  `WindowcastSession.startRecording` and `stopRecording`. What the session hands out is also written on a thread of
  its own, so the decode thread never waits on the file, and a keyframe is asked for so the file starts at once.
- `windowcast_discovery::macs::local()`: this computer's hardware addresses for Wake-on-LAN (Linux sysfs, Windows
  `getmac`), shown in the reference app's host window (mytop-project/tracker#113). Not sent over the wire.

## [0.37.0] - 2026-10-30

### Added
- Android library: `WindowLayout` (the size of a floating window on a screen, and where a popup sits against
  its owner) and `Letterbox` (fitting a picture without changing its shape) are in the library, so
  droidtop lays windows out the way the viewer does (mytop-project/tracker#428).
- Android library: `WindowRenderers` (which renderer shows a started stream, and its progress) and
  `InputAdapter` (touches and keys as the host's input) are in the library, so droidtop shows a stream and
  sends input the way the viewer does; the viewer's four renderer choices and its touch and key code now
  call them (mytop-project/tracker#428).

## [0.36.0] - 2026-10-30

### Added
- Android library: `SessionHolder` is the one way a client starts, replaces and ends its session
  (stop and join the old reader, close the old session, open the new one, follow it, ask for its
  windows), with `adopt`/`release` for an activity's recreation. The viewer uses it, so droidtop can make
  the same calls (mytop-project/tracker#428).
- Local discovery and Wake-on-LAN (mytop-project/tracker#113, docs/DISCOVERY.md): the `windowcast-discovery`
  crate; a host broadcasts a small beacon (name, device id, port) every 3 s when its application
  turns it on (`HostControl::set_announce`; setting "Announce this computer on the local network" in
  the reference app, off by default); `discover_hosts` lists the hosts heard and `wake_host` sends the
  magic packet. A beacon is a hint, never trust. The C interface (`windowcast_discover_hosts`,
  `windowcast_wake_host`) and the Android library (`HostDiscovery.find`, `HostDiscovery.wake`) expose both.
- Android library: `Event.StreamQuality` and `Quality` (adaptive quality as the host sees it), which
  the viewer shows beside the frame count in its title while a window is watched
  (mytop-project/tracker#114; docs/ANDROID-VIEWER.md, "Stream statistics").
- Android library: `SignInPlan` and `SignInAttempts`, the account sign-in rules (confirm an untrusted host
  by fingerprint, the methods to offer and the words, ignoring a cancelled sign-in's late answer),
  moved out of the viewer (mytop-project/tracker#428, #115).
- Android library: `EventPump` and `SessionListener` (one way to follow a session's events),
  `WantedWindow` (waiting for a window asked for by title), and `ConnectRequest` and `WatchSet`,
  moved out of the viewer, so the viewer and droidtop make the same calls (mytop-project/tracker#428,
  #115; docs/ANDROID-LIBRARY.md). The viewer's behaviour is unchanged.
- Android library: `CarrierSwitcher`, the carrier-switch state and the memory of switches a host
  refused (mytop-project/tracker#471), moved out of the viewer; the viewer's behaviour is unchanged.
- File transfer on shared folders (mytop-project/tracker#613, docs/COMMAND-STREAM.md, "Files"):
  a new `Files` channel kind. The host application sets what is shared
  (`HostControl::set_file_shares`; nothing is shared by default) and whether each share is
  writable; a client can only name a share and a path inside it. Paths are refused by spelling
  (`..`, absolute and drive paths, streams, device names) and again by where they land, with
  links followed. Listing, stat, download and upload with resume; uploads are written under a
  temporary name and renamed when complete. `ClientSession::open_files` on the client. Each kind
  is authorized on its own.
- Folder watch (save sync) for the Files channels (mytop-project/tracker#613): `ChannelKind::Watch`.
  A client asks the host to watch a folder of a share (optionally by file-name pattern) and
  `ClientSession::watch_folder` files each file into a folder it chose once the file has stopped
  changing on the host, so a half-written save is never sent. The client checks every path the
  host names.
- Chat and notices (mytop-project/tracker#613): `ChannelKind::Chat`, short text both ways. Off unless
  the host application sets a `ChatHub` (`HostControl::set_chat`); the application hears clients
  through its `ChatSink` and speaks with `ChatHub::notice` and `say_to`. Messages are size
  limited, free of control characters, rate limited, and not stored; the client drops a host
  message that fails the same checks. `ClientSession::open_chat` on the client.
- `windowcast-bud`, the packet layer of `Direct`, windowcast's own low-latency datagram
  transport built from the public design of Parsec's BUD between our own peers
  (mytop-project/tracker#441, docs/research/parsec.md): a 24-byte header, ChaCha20-Poly1305
  datagrams with the header as associated data and the packet number as the nonce, a
  1024-packet replay window, a Noise IK handshake between pinned identities, and
  cutting a frame into datagrams and reassembling it (bounded in-flight frames and
  frame size, late and repeated fragments handled, no jitter buffer), and parity: a frame's
  fragments are grouped into blocks of at most 128, each with Cauchy parity from
  `windowcast-fec`, and a lost fragment is rebuilt as soon as its block has enough shards. How
  much parity a block gets is a `ParityPolicy`: `NoParity`, or `AdaptiveParity`, which follows
  the loss the receiver reports. GameStream audio keeps its own fixed 4+2 code. When parity is not enough, a fallback
  stands behind it: a frame still missing fragments gets a NACK for them if a resend can
  still arrive in time, the sender's `Retransmitter` answers (each fragment at most twice),
  and a frame that misses its deadline is given up on with a rate-limited refresh request so
  the encoder can send a picture that does not need it; a `LossMeter` turns the receiver's
  packet counts into the loss reports `AdaptiveParity` follows. `AdaptiveParity::layered`
  covers only the expected loss, for use with that fallback. On a simulated lossy link
  (random loss, 4 ms round trip) all three together delivered 295 to 300 of 300 frames
  at 3 to 25 % loss for 7 to 44 % more packets, where no defence delivered 3 to 172.
  `windowcast-fec` has a benchmark: `cargo run --release -p windowcast-fec --example bench`. No
  sockets and no clock, and nothing uses it yet: NACKs, the reliable channel, congestion
  control and pacing are the next steps.
- Viewer: a soft keyboard. The menu's Keyboard (and a button on each floating window) brings
  it up over the bottom of the screen without moving the stream; keys reach the host as a
  hardware keyboard's would, and text a keyboard can only commit as characters goes as text
  input. "Watch another window" in the menu lists the host's windows not yet showing.

- Releases carry the Android library: the "Viewer release" workflow also attaches
  `windowcast-android-<version>.aar` (both ABIs inside) with its own `SHA256SUMS-android-library`, so
  droidtop can pin and embed it (mytop-project/tracker#428).

### Changed
- The Reed-Solomon code moved out of `windowcast-gamestream` into a new
  `windowcast-fec` crate, split into the general code (the field, encoding, recovery from
  any shards that arrive, and a Cauchy matrix for any data and parity count) and
  GameStream's fixed 4+2 code with Sunshine's matrix, which stays in `gamestream::fec` with
  the same functions. GameStream's parity is byte-identical to before (a known-answer test
  pins it). The Direct transport uses the general code for parity that follows the loss.
- The reference app's host lets clients drive the windows they stream (`input`) by
  default, since a host that streams but ignores the pointer and keys looks broken to
  a new user. A saved configuration that sets it to `false` keeps that choice, and the
  switch stays in the host window.

- `windowcast-app --open-pairing` reaches the running host over a loopback port and a random token it keeps
  in `host-ipc` (0600 on Unix) and waits for the host's answer; the host no longer deletes a marker file
  once a second to find out.
- Waits instead of sleeps: Windows capture waits on the frame pool's `FrameArrived` instead of looking
  every 2 ms; a piped command's exit is waited for, not polled every 20 ms; the RDP server's stop is
  awaited, not a flag polled every 100 ms; a carrier switch gives up on a timer task, not a thread that
  sleeps five seconds; one video `Pacer` holds the catch-up policy every source shares.
- Viewer: account sign-in is `SignInFlow` and starting a session goes through the library's
  `SessionHolder`; sign-in waits end with the activity.
- Internal: the host's per-client session is `Serving` with one method per message, and the client's and
  the app's event loops hand their long arms to functions of their own.

### Fixed
- Viewer: every library failure is an `IOException`, so the viewer catches that and logs it instead of
  turning any exception into a status line; the timed window-list refreshes after a launch are gone
  (the host already pushes the list when it changes).
- The viewer's "Started <program>" line is no longer wiped by the window list arriving a moment
  later; it stays in front of the window count (mytop-project/tracker#466).
- Viewer: a picture keeps its shape. It used to be stretched to fill the screen whatever the
  window's proportions were, so a 4:3 window on a 16:9 handheld came out wide. It is now the
  largest picture of the window's own shape that fits, centred, with black bars, and it
  follows the host resizing the window (the viewer used to ignore `WindowResized`). The host's
  pointer is drawn at the right place inside the bars.
- Viewer: a link from another app that fails because the host is off or the network is down
  says so. It used to say every failure was because the viewer had not paired with the host,
  which is true only when it is the cause.
- Viewer: watching a second window no longer puts a second decoder on the first window's
  surface. The first window watched fills the screen; any other gets a floating window of its
  own with its own surface, decoder and sound, kept until the user closes it, the host closes
  the window, or the session ends. Asking for a window already showing does nothing (the
  owner's rule, docs/ANDROID-VIEWER.md, "Several windows at once").
- Viewer: once a host has refused to switch a window's carrier, the options menu stops
  offering that switch for that window on that host (mytop-project/tracker#471).

## [0.35.0] - 2026-10-16

### Added
- The secure-screen helper (mytop-project/tracker#467): an optional, separately installed Windows helper that runs as a scheduled SYSTEM task, only after the person approves it, and shows and controls the Winlogon desktop (UAC, lock and sign-in) for windowcast's own host. It does three things only: capture the secure desktop, enter text, mouse and a few keys (Enter, Backspace, Tab, Esc, arrows), and report whether the secure desktop is up. Managed with `windowcast-app secure-screen install|enable|disable|uninstall|status`; see docs/BACKENDS.md "Secure screen" and docs/SECURITY.md.
- The Android viewer opens a paired host from another app (docs/ANDROID-VIEWER.md; mytop-project/tracker#552): `windowcast://connect?host=<device id>&address=<HOST:PORT>[&window=<title>]`, or the action `dev.windowcast.viewer.action.CONNECT` with the same values as extras. It never pairs: it resumes only with a host in its trust store, and only with the host the device id names; it then watches the first window whose title contains `window`, waiting up to 90 s for it to open.
- `windowcast-viewer-<version>.apk` on each release, signed with the release key (`.github/workflows/viewer-release.yml`, run when a release is published).
- Compatibility mode (docs/BACKENDS.md, "Third-party clients and RemoteApp"; mytop-project/tracker#457, protocol 16): a window a client streams, or one the host's owner picks, is also offered to third-party clients: an RDP desktop of the window (mstsc, FreeRDP) with a login made for it, a GameStream app for Moonlight (pairing by the PIN typed on the host), and a VNC server with a password made for it. `windowcast_host::compat` (`Compatibility`, `CompatProvider`), `CompatibilityRequest` and `Compatibility`; client-core `ClientSession::set_compatibility`, `Event::Compatibility`, `windowcast_session_set_compatibility`; the app's per-stream checkbox and host section (with Moonlight's PIN), the viewer's menu item.
- `windowcast-vnc`: RFB 3.8 for one window, VNC Authentication, Raw updates of what changed, DesktopSize, any true-colour pixel format, keys and pointer.
- `windowcast_gamestream::compat`: the windows in compatibility mode as Moonlight's apps, the server started on first use.
- `windowcast_host::command::ProcessStarter` (`set_process_starter`, `Started`, `RunningProcess`; the host's own `HostProcesses` by default): how the host starts a client's terminals, commands and launches, so a Windows host running as SYSTEM starts them as the user signed in at the PC (docs/BACKENDS.md, "The secure screen"; mytop-project/tracker#467).
- `windowcast_agent_windows::user_process`: `UserProcesses`, which starts them with the console user's token (WTSQueryUserToken), environment block and profile folder through CreateProcessAsUserW, and refuses with a plain message when nobody is signed in; `running_as_system`. The agent installs it when it runs as SYSTEM. Terminals go through `windowcast-agent-windows pty-relay` (`relay`), started as the user, which opens the pseudo-terminal and takes typed text and resizes as frames.

### Fixed
- The Windows agent is per-monitor DPI-aware, so pointer input lands where it should on scaled displays.
- A key is posted to the target window when Windows refuses the foreground switch, instead of going to whatever has focus.
- The viewer keeps one instance: a request from another app reaches the open session instead of starting a second viewer.
- Held keys, mouse buttons and touch are released when a session ends.
- A link that would replace an open session to another host asks first.

## [0.34.1] - 2026-10-14

### Fixed
- A RemoteApp launch is waited for as long as the host allows Windows to start the program (100 s), not the 15 s other channels get: on CI Notepad took 12.7 s in one run and longer in the next, and the client gave up ("the host did not answer"). 0.34.0 was tagged but not released because of it.

## [0.34.0] - 2026-10-14

### Changed
- RemoteApp launches run on the host (docs/BACKENDS.md, "RemoteApp"; mytop-project/tracker#457 step 5, protocol 15): the host logs in to its own Remote Desktop and runs the program, and its windows join the host's window list (`windowcast_rdp::remoteapp_windows`: `RemoteAppWindows`, `WithRemoteApps`), so any client streams them on any carrier, as video (`windowcast_host::video::EncodedPictures`, OpenH264) or RDP pictures, and switches them like any window. `ChannelKind::Launch` carries the client's Windows password for that one login; the host answers `PasswordNeeded` instead of handing out a login (`CommandMessage::RemoteApp` is gone). `RemoteApps::launch` takes the password and runs the program.

### Removed
- client-core's own RemoteApp connections (`REMOTE_APP_WINDOW` windows, its RDP login and picture cutting): the host does that now. A client no longer needs to show RDP pictures or be on the host's network for a RemoteApp launch.

## [0.33.0] - 2026-10-14

### Added
- A private session (docs/BACKENDS.md, "A private session"; mytop-project/tracker#467, protocol 14): a host option, off by default, under which a client may move the host's programs out of sight of its screen. Windows Pro and up: the host logs in to its own Remote Desktop as its user, which takes the session off the screen (shown the sign-in screen) and keeps it running unlocked; Windows Home is detected and told it has no Remote Desktop. Linux: a headless sway of the agent's own, whose windows the agent serves while the session is on; programs, shells and commands clients start go there. `HostState::private_session`, `PrivateSessionRequest` and `PrivateSessionRefused`; `WindowSource::set_private_session`; client-core `ClientSession::private_session`, `Event::HostState`'s `private_session`, `Event::PrivateSessionRefused`, `windowcast_session_private_session`; the app's host setting and client button, the viewer's menu and password prompt.

## [0.32.0] - 2026-10-14

### Added
- The session's pointer (docs/BACKENDS.md, "The session owns the window"; mytop-project/tracker#457 step 4b, protocol 13): `ControlMessage::Cursor` and `CursorShape`, `WindowSource::cursor` and `cursor_image`. Windows hosts capture without the pointer and send it while a window streams. client-core: `Event::Cursor`, `ClientSession::cursor` and `cursor_image`, and `windowcast_session_cursor_image` in C. The Windows client shows the host's pointer shape over its stream windows while it sends input; the viewer draws it over the watched window. `windowcast-testhost --cursor` circles a drawn pointer over its window.

## [0.31.0] - 2026-10-14

### Added
- A locked host keeps streaming (docs/BACKENDS.md, "A locked host"; mytop-project/tracker#467). The host tells clients when it is locked or unlocked: `ControlMessage::HostState` (protocol 12), `WindowSource::host_state`, client-core `Event::HostState { locked }` (`host_state` in the C interface's events). The Windows agent asks Remote Desktop Services; the app and the viewer say "This PC is locked; its windows keep streaming". `windowcast-testhost --locked` says it is locked for the first 30 s of every minute.
- Input while a Windows host is locked goes to the window as posted messages (SendInput is refused then): pointer moves, buttons and wheel to the child window under the point, keys as WM_KEYDOWN/WM_KEYUP with their scan codes, text as WM_CHAR. Best effort: programs that read raw input or the key state (most games) do not see it.
- Linux packages (mytop-project/tracker#118): with each release, a portable `.tar.zst`, one runnable `.run` file (uruntime), a `.deb` and an `.rpm` for x86_64 and aarch64 holding `windowcast-agent-linux`, `windowcast-app`, `windowcast-client` and `windowcast-testhost`, with `install.sh` (per user, no root, `--autostart` optional) and `uninstall.sh` (removes exactly what the install manifest lists; `--purge` also deletes the device's data) and `SHA256SUMS-linux`. Built by `.github/workflows/linux-packages.yml` from `packaging/linux`. The systemd user unit `windowcast-agent.service` ships in the packages, not enabled.

### Changed
- The desktop backend serves the window's own capture while the Windows host's screen is locked (a cut of the screen would show the lock screen), and the screen's again once it is unlocked.

### Removed
- 0.30.0's refusal on a locked Windows host ("the host computer is locked; unlock it to stream its windows"): window capture goes on while locked, as `agent-windows/tests/lock.rs` and `agent-linux/tests/lock.rs` now check on CI.

### Fixed
- The locked-session test no longer crashes as its process exits: it closes its window and joins the window's thread before returning.

## [0.30.0] - 2026-10-10

### Added
- `windowcast_pairing::exchange`: the pairing and resume exchange without
  I/O. It covers the hellos, the transcript and each side's proof (an
  identity signature, plus the PIN-derived tag while pairing). Signaling
  uses it, with the transcript bytes unchanged, and droidtop-agent pairs
  with the same code under its own label (mytop-project/tracker#373).
- One identity per computer for windowcast and droidtop-agent:
  `windowcast_identity::app_dir` (the reference app's default data folder)
  and `computer_dir` (its `host` folder), and the file names
  `HOST_IDENTITY_FILE` and `HOST_TRUST_FILE`. droidtop-agent keeps its
  identity and its trusted handhelds there, so a computer paired once is
  paired for both.
- `Identity::from_seed`, the identity from the seed its file holds.
- `TrustStore::update`: pin or revoke against the list as it is on disk,
  so two programs sharing one list keep each other's changes. `save` now
  writes beside the file and renames it over.
- `windowcast-app --open-pairing [--data-dir DIR]` asks the host running on that data
  folder (over a loopback port and token it keeps in `host-ipc`, answered at once, no
  file polled) for a new PIN, window or not (pairing closes once a client pairs); the host
  window's button reads "Open pairing" while pairing is closed.
- `windowcast-testhost --pattern still`: the window stands still (lines of "text" sent
  once a second), for trying a client's selector moving still content to RDP pictures
  by itself.
- Viewer: a "Refresh the window list" button; window lists and refusals are logged.

### Changed
- The host reads its trusted-client list from disk when a client connects
  and when it lists them, so a device paired through droidtop-agent can
  resume at once.

### Fixed
- Windows host: the app no longer crashes opening its window (`OleInitialize` failed
  with RPC_E_CHANGED_MODE): the main thread is made single-threaded COM before winit
  starts, and the capture check initialises WinRT on a thread of its own
  (mytop-project/tracker#464).
- Shells on a Windows host show output: the terminal answers the cursor-position,
  status and attribute queries, and ConPTY waits for the cursor position before
  printing anything (mytop-project/tracker#466).
- A Windows host that is locked refuses streams with "the host computer is locked;
  unlock it to stream its windows" instead of a stream that never shows a picture.
  The viewer shows why a popup (such as Save As) was refused, and a refused switch or
  popup shows as a toast while a stream is on screen (mytop-project/tracker#467, #471).
- A client in an emulator reaches the host's stream: the host's candidates are also
  tried at the address the client dialled (10.0.2.2 from BlueStacks or the Android
  emulator). When no path comes up, the error says so plainly instead of timing out
  (mytop-project/tracker#465).

## [0.29.0] - 2026-10-10

### Added
- Window positions (mytop-project/tracker#457 step 4, protocol 11): `WindowInfo::position` is the window's top-left on the host (Windows hosts and RemoteApp windows; Wayland does not say). The Windows client opens a popup's, menu's or dialog's window borderless and above its owner's stream window, where it is on the host against its owner (`Placement::at`, `owner`; each stream window publishes its `View`); the viewer places a popup's floating window the same way against the watched window.

### Fixed
- Viewer: a carrier switch, by hand or by itself, no longer drops to the connect form ("Stream ended after N pictures"): the replaced carrier's end, which the switch causes, ended the stream now on the new carrier. A renderer's callbacks act only while it is the stream's renderer, a stream that really ends is stopped (renderer and sound), and a surface stops the renderer drawing on it before it is destroyed, so no decoder writes to a surface that is gone (the "SoftwareRenderer dequeueBuffer -19" lines) (mytop-project/tracker#463).
- `windowcast-testhost --carriers native` offers video only, so a switch to RDP pictures is refused (for trying a refused switch).

## [0.28.1] - 2026-10-10

### Fixed
- Viewer: the menu's "Show as video / Show as RDP pictures" can be opened. The menu was built once, at start, with both items hidden (no stream yet), so no overflow button appeared; it is now rebuilt when a stream starts or stops and when a carrier switch starts, finishes or is given up (mytop-project/tracker#460).

## [0.28.0] - 2026-10-10

### Added
- Carriers switch by themselves (docs/BACKENDS.md, "When a carrier switches"; mytop-project/tracker#457 step 3): the client measures how much each shown window moves (pictures or frames per second) and, with the host's content class, moves a still text window to RDP pictures and a moving one to video, with a 25% margin held 3 s, at most one switch per 15 s per window, and backoff after a failed switch. A user's rule for the app, or a switch by hand, pins the window. On by default: `ClientSession::set_auto_switch`, C `windowcast_session_auto_switch`, Kotlin `autoSwitch`; the Windows app's "Switch between video and RDP by themselves".
- `RdpStream::pictures`, the count of pictures received.

## [0.27.0] - 2026-10-10

### Added
- Switching a window's carrier without a break, by hand (docs/BACKENDS.md, "One window, any carrier"; mytop-project/tracker#457 step 2): `ClientSession::switch_window` starts the new carrier beside the one on screen, `Event::CarrierStarted` hands it to the app, which swaps to it on its first picture and calls `carrier_shown`; the old carrier then stops. A switch the host refuses, or whose carrier shows nothing within 5 s, is given up (`Event::CarrierRefused`) and the window stays as it was. C: `windowcast_session_switch_window`, `windowcast_session_carrier_shown`; Kotlin `switchWindow`, `carrierShown`.
- The Windows client shows video and RDP pictures through one presenter and swaps carriers in one present; the app's Streams panel has "Switch to video / RDP pictures". The Android viewer shows the new carrier on a second surface and swaps on its first picture; its menu has "Show as video / Show as RDP pictures".

## [0.26.0] - 2026-10-10

### Added
- Protocol 10, carrier generations (docs/BACKENDS.md, "One window, any carrier"; mytop-project/tracker#457): a window's stream may run on several carriers at once while it switches. `StreamStartRequest` and `StreamStartResponse` name a `generation`; `CarrierStop` stops one carrier; the host sends `StreamStopped` once when the stream ends, and the transport `TrackEnded` when a window's video track ends.

### Changed
- Input always goes over the session, whatever carries the window: a window streamed over RDP no longer takes its input over the RDP connection, and the RDP server a stream is handed to takes no RDP input (the session's input rules cover every carrier). An account that may not drive windows is no longer moved off RDP for it.
- A window's sound plays whatever carries its picture: a window streamed over RDP now has its sound too.

## [0.25.0] - 2026-10-10

### Added
- Window by window, always (docs/BACKENDS.md): every dialog, popup and menu is its own window-list entry. `WindowInfo` gains `owner` and `kind` (normal, dialog, popup, menu); protocol version 9. The Windows agent lists the windows the Alt+Tab ones own and the menus, tooltips and drop-downs their threads show, and captures a window Windows.Graphics.Capture refuses (menus, tooltips) from its part of the screen. RemoteApp sessions list each window too.
- The host sends the window list again when it changes, once a client has asked for it.
- A client shows a shown window's dialogs, popups and menus, each as its own window, as they open, and stops them with it (`ClientSession::set_follow_popups`, C `windowcast_session_follow_popups`, Kotlin `followPopups`; on by default). The Windows app has the switch and lists owned windows under their owner; the Android viewer shows them in floating windows.

### Changed
- A RemoteApp connection no longer draws a menu inside its owner's picture: the menu is a window of its own.

## [0.24.1] - 2026-10-10

### Changed
- Launches run in the user's own session on the host's desktop by default, on every system: Windows RemoteApp launches (a session of their own, which Windows licenses) are now opt-in, off on every Windows edition until the host's owner turns them on (docs/BACKENDS.md, "RemoteApp"; mytop-project/tracker#111). The Windows app saves the setting under a new name, so the "automatic" that 0.24.0 saved by default is not read back.

## [0.24.0] - 2026-10-10

### Added
- RemoteApp launches through a session (docs/BACKENDS.md, "RemoteApp"): a program the client's rules give RDP, launched on a Windows host, runs as a RemoteApp of that host's own Remote Desktop. The client logs in itself (the host hands over the login and Remote Desktop's certificate to pin) and each window Windows reports joins the session's window list (ids with `REMOTE_APP_WINDOW` set), with its own picture and input. `ChannelKind::Launch` gains `remote_app` and the host may answer `CommandMessage::RemoteApp`; protocol version 8.
- A host setting for it: automatic (on for Windows Server with a session free, off on Windows 10 and 11, where Remote Desktop takes over the screen; turning it on there shows that warning), on or off; signing in as the user who signed in (their Windows password, kept by the client in memory only for the session, or asked for: `ClientError::PasswordNeeded`, `launch_with_password`, C: `WINDOWCAST_PASSWORD_NEEDED`, `windowcast_session_launch_with_password`) or as a user the host makes per account, with a random password it keeps under DPAPI (`windowcast_rdp::remoteapp_host`). The Windows app and the Android viewer ask for the password when needed.
- `RdpStream::windows`, `picture_after`, `input_to` and `exec_result`, and `RgbaPicture::cut`: a RemoteApp connection gives the session's whole desktop and the windows on it (with their menus) instead of cutting out one window.

### Fixed
- The viewer reports the release it belongs to: its versionName is the workspace version and its versionCode major * 10000 + minor * 100 + patch, instead of 0.6.0 and 2 (mytop-project/tracker#456).

## [0.23.3] - 2026-10-10

### Fixed
- `windowcast-testhost`: input reaches the test pattern through `--content` (`WithContent`), the tone and the microphone wrappers, which dropped every event; the test pattern prints each event it gets (mytop-project/tracker#450).
- A client given a PIN for a host that already paired it resumes with its device key first and uses the PIN only when the host does not know it, instead of being refused with "pairing is not open" (mytop-project/tracker#453). A forgotten device's resume attempt does not count toward the host's PIN lockout (refused as an unknown peer, not a failed authentication).
- Viewer: the session and shell survive a screen size, density or rotation change; the stream's title is cleared after Back; a browser sign-in can be cancelled and times out after 2 minutes (mytop-project/tracker#451, #452, #454).

## [0.23.2] - 2026-10-10

### Fixed
- RemoteApp works against Windows' own Remote Desktop: `windowcast-rdp connect HOST USER --app PROGRAM` (and `ClientConfig::remote_app`) shows only the program's window. The host's RemoteApp process ignored everything the client sent on the `rail` channel, because IronRDP opened it with no channel options; the client now opens it with INITIALIZED, ENCRYPT_RDP, COMPRESS_RDP and SHOW_PROTOCOL and flags its chunks SHOW_PROTOCOL, as FreeRDP does, and sends FreeRDP's set of system parameters. Tested in CI: Notepad as a RemoteApp on a Windows Server runner.

## [0.23.1] - 2026-10-10

### Added
- `windowcast-testhost --content text` (or `game`, `video`, `general`) sets its window's content hint, so the default rules can pick RDP for it (`WithContent`; mytop-project/tracker#449).
- The viewer's debug APKs are signed with one committed key, `android/viewer/debug.keystore`, so a new debug build installs over the last. It identifies debug builds only; release builds keep their own signing. Debug installs of 0.22.0 or 0.23.0 need one uninstall first.

### Fixed
- Android library: no native call runs under a lock the UI needs, and a handle is freed only after the last call on it returns (`NativeHandle`): terminal input no longer waits behind `terminalWait` (ANRs), and closing a session during `nextEvent` no longer crashes (mytop-project/tracker#446, #447). The library's unit tests run in CI.
- Viewer: Connect again stops the old event thread before closing its session; the window list scrolls and shows several rows, refreshes after "Start on the host", and marks windows it cannot capture; the status line resets after Back (mytop-project/tracker#447, #448).

## [0.23.0] - 2026-10-10

### Added
- SSH logins from an account sign-in: `SshAuth::Certificate` logs in with an OpenSSH user certificate a host issued (`ControlMessage::SshCertificateRequest`) for the client's own SSH key, kept in its data folder (`Client::ssh_public_key`, `Client::ssh_certificate_auth`; C: `windowcast_client_ssh_public_key`, `WINDOWCAST_SSH_CERTIFICATE`). Tested against an SSH server that trusts the host's CA.
- The OpenID Connect device flow in the C interface: `windowcast_oidc_device_start`, `windowcast_oidc_device_wait` (waits a while at a time, so a caller can give up) and `windowcast_oidc_device_free`; `DeviceSignIn::wait` beneath them.
- Windows accounts carry their group names, read from the logon token (`group:` policy rules match the bare name or `DOMAIN\name`).
- Account sign-in in the Android viewer: the host's fingerprint to confirm first, then a password, a provider in Custom Tabs, or a provider's code to enter on another device (`WindowcastClient.signInOptions`, `connectAccount`, `oidcBrowser`, `oidcDevice`).

### Changed
- The command stream follows account policy: with sign-in on, a session's `Principal::account` is the account it signed in with (`windowcast_accounts::Account`, replacing the placeholder `Account { id }`), and a policy rule's `commands` decides shells, commands and launches (`false` refuses, `true` admits); a rule without it, and every session while sign-in is off, leaves it to the host's own check (`set_command_authorizer`, paired devices by default) as before.
- `Accounts::check_password` is public, for endpoints that check a password with no windowcast device behind it.

## [0.22.0] - 2026-10-10

### Added
- The command stream (docs/COMMAND-STREAM.md): numbered channels between a client and a host for a shell on a pseudo-terminal (ConPTY on Windows, openpty elsewhere), one command, or an application launch whose windows then appear in the window list. They ride the session's control channel, are checked by `CommandAuthorizer` (a paired device may open them by default; `HostControl::set_command_authorizer` is where the account layer plugs in), and end with the session.
- An SSH client (`windowcast-terminal`, on russh) that opens the same channels on any SSH server: password or private-key login, host keys pinned per server (trust on first use, a typed fingerprint, an ask callback or pinned-only; a changed key is always refused).
- A screen model in the client library (vt100): one JSON snapshot of coloured cells and the cursor for every viewer, keys by name, bracketed pastes, OSC 52 clipboard writes. C interface in `windowcast.h` (`windowcast_session_open_terminal`, `windowcast_client_ssh_terminal`, `windowcast_session_launch`, `windowcast_terminal_*`).
- Terminals in the reference app (egui) and in the Android library and viewer (`TerminalSession`, `TerminalView`).

### Changed
- `ironrdp-connector`, `sspi` and `winscard` are patched copies under `vendor/` (`[patch.crates-io]`): their pinned picky pre-releases (7.0.0-rc.25, rc.26) could not share a workspace with russh, which the command stream needs. Only their requirements move to picky 7.0.0-rc.27; see `NOTICE` and each copy's `README.windowcast.md`. They go once upstream releases on picky rc.27 (`docs/upstream/ironrdp-picky-rc27.md`).

## [0.21.0] - 2026-10-09

### Added
- Account sign-in beside PIN pairing (mytop-project/tracker#443, docs/ACCOUNTS.md), in the new `windowcast-accounts` crate: a client signs in once and the host registers its device key to the account; later connections resume with the key while the registration lasts (30 days by default). Sign-in methods: the host's own accounts (Argon2id), the host OS's accounts (PAM on Linux, `LogonUserW` on Windows), LDAP and Active Directory (bind template or search then bind, groups from `memberOf` or a group search), OpenID Connect (authorization code with PKCE through a loopback redirect, or the device code flow; ID tokens checked against the provider's keys, bound to the device by their nonce, used once; SAML through an OIDC broker), and Kerberos with the user's tickets (GSS-API on Linux, SSPI on Windows). The credential crosses sealed with HPKE to a host key the client already trusts or the user confirmed by its fingerprint. A per-host policy decides who connects, which windows they see and stream, and whether they send input or use commands. A host with an SSH CA key signs short-lived SSH user certificates for signed-in accounts. Protocol version 6.
- client-core: `Client::sign_in_options`, `Client::connect_account`, `Client::oidc_browser`, `Client::oidc_device`, `ClientSession::request_ssh_certificate`, and their C functions. The reference app signs in on the client (password, a provider in the browser, Kerberos) and keeps accounts and registered devices on the host.

### Changed
- Protocol version 7: the account sign-in messages. Peers on version 6 and before are refused.
- An account whose policy forbids driving windows gets windows its rules send to RDP natively instead: RDP input goes to the window over its own connection, past the session's input rule.
- The account crate removed in 0.16.0 is back as `windowcast-accounts`: its Argon2id account store is the local accounts; its directory CA and PASETO session certificates are gone (an organisation's own identity provider is the directory).

## [0.20.0] - 2026-10-09

### Added
- RDP (mytop-project/tracker#111), on IronRDP's protocol crates (Devolutions, MIT or Apache-2.0; listed in the new `NOTICE`), as the owner decided: crates may carry a protocol, never an external program. The new `windowcast-rdp` crate serves one window of a host over RDP, so any RDP client shows that window and types into it (the desktop is the window; TLS with a certificate made per host, NLA with a login the host sets; RemoteFX or plain bitmaps as the client supports; keys and pointer to the window through the host's own input delivery), and is a client for RDP hosts, windowcast's or Windows' own Remote Desktop, with the picture as RGBA and windowcast's input as RDP input. `windowcast-rdp connect HOST USER` and `windowcast-rdp serve` try it. Tested in CI: our client against our host (the pattern moves, keys and pointer arrive, a wrong password is refused), stock FreeRDP (`wlfreerdp3`) against our host, and our client logging in to a Windows runner's own Remote Desktop.
- RemoteApp in our RDP client, not yet working end to end (`ClientConfig::remote_app`, `windowcast-rdp connect ... --app PROGRAM`): the client asks for RemoteApp and runs the `rail` channel, and is meant to show only the program's window, cut from the session's picture by the window orders the server sends. IronRDP has no option for this yet, so `rdp::remoteapp` adds INFO_RAIL and the Remote Programs and Window List capability sets to the two PDUs IronRDP writes, sends the rail PDUs with the client's own MCS ID (IronRDP's channel replies carry the server's), reads window orders fast-path and slow-path, and skips slow-path PDUs IronRDP cannot read; `docs/upstream/ironrdp-remoteapp.md` drafts the upstream change. Against a Windows Server runner the server takes the RemoteApp session and sends its rail handshake in some runs, but no window has appeared yet (it logs the session off), so the CI test is off until that is solved.
- Hosts can hand out a window's raw pictures (`WindowSource::open_pictures`), for backends that encode their own way; the Linux and Windows agents do (Windows reads them back as BGRA), sending a picture when the window changes and once a second regardless.
- RDP as a session backend: a window the client's rules send to RDP is handed to an RDP server started for that one stream (`rdp::host::WithRdp`, in the app, the agents and the test host; the app's "Offer windows over RDP" setting, on by default), with a one-time login and the host's certificate fingerprint passed over the paired session (`HandoffTarget`, protocol version 6). client-core logs in, gives the window's pictures as RGBA (`ClientSession::next_picture`, `windowcast_session_next_picture`) and sends that window's input over RDP. A client asks for RDP only once it says it shows pictures (`accept_pictures`, `windowcast_session_accept_pictures`), and never away from the LAN. The Android viewer shows RDP windows (`WindowPictures`, drawing each picture onto the surface). Tested end to end in CI (`cli-tools/tests/rdp_backend.rs`).

### Changed
- One table for PC scan codes and evdev key codes (`windowcast_protocol::keys`), used by the Windows agent, the Windows client and RDP, in place of the two copies the Windows crates had.
## [0.19.1] - 2026-10-09

### Fixed
- The stock-Moonlight check pairs again when moonlight-qt says "Incorrect PIN" for a correct one. moonlight-qt cuts its PIN key at the first zero byte (`QByteArray(hash.constData())` in `nvpairingmanager.cpp`), so about one salt in sixteen gives it a key no host can match; this failed main's CI for 0.19.0, which was tagged but not released. A person pairing hits the same moonlight-qt bug and pairs again.

## [0.19.0] - 2026-10-09

### Added
- Parity for GameStream sound: every four audio packets are followed by two Reed-Solomon parity packets (Sunshine's and Moonlight's fixed 4+2 matrix over GF(2^8)), so a client rebuilds up to two lost packets of each four; the host encodes the sound at a constant rate so each block's packets are one size. Our client rebuilds lost packets and plays the rest in order, skipping a block only once a later one can play.
- Encrypted GameStream video, both ends: when the client asks (Sunshine's `SS_ENC_VIDEO`), the host seals every video packet with AES-128-GCM under the launch's input key (Sunshine's 32-byte prefix: counter IV, frame index, tag), and our client opens it, asking for it when the host offers it and `StreamRequest::encrypt_video` is set or the host requires it. A host can ask clients for it (`GameStreamServer::request_video_encryption`, off by default). Checked in CI: stock moonlight-qt, asked by our host, negotiates encrypted control, video and audio and decodes 30 fps; our client decodes an encrypted stream.

## [0.18.0] - 2026-10-09

### Added
- Sound over GameStream, both ends: the host sends the window's sound as Opus in RTP packets (5 or 10 ms, as the client asks) to where the client's audio pings come from, AES-CBC encrypted under the launch's input key when the client wants it (Moonlight does), and our client receives, decrypts and hands on the packets. Its sound is stereo; a client set to 5.1 or 7.1 is offered one coupled stream mapped over its speakers, so it still plays. Checked in CI: our client hears the test window's 440 Hz tone (a second of it, level 0.18, 440 cycles), and stock moonlight-qt receives and decrypts it.

## [0.17.0] - 2026-10-09

### Added
- Stock Moonlight streams from a windowcast host (mytop-project/tracker#110): our own GameStream host answers `/launch`, sets the stream up over RTSP (Sunshine's attributes, ping payloads and connect data), sends the window as H.264 GameStream video packets to the address the client pings from, and keeps the AES-GCM-encrypted ENet control stream (keyframe requests, the end of the stream). The host's windows are the apps Moonlight lists. Tested in CI: Arch's moonlight-qt 6.2.0 pairs, lists and streams the test pattern window, decoding 30 fps with no frames lost.
- Our own GameStream client streams too: it sets the stream up over RTSP, pings, reassembles the video packets into frames and keeps the control stream (`windowcast-gamestream stream HOST APP_ID`). In CI it decodes 30 of 30 frames from a windowcast host.
- Input over GameStream, both ends: the host reads Moonlight's input packets (keys as Windows virtual keys, absolute and relative mouse, buttons, both scroll axes, text, touch and pen, and up to four controllers, unplugged when the client drops them) and hands them to the streamed window and the host's virtual gamepads through the same input delivery a windowcast session uses; our client writes the same packets. The host now offers touch and pen to Moonlight.

### Fixed
- The Android viewer loads its native library again: the client library has a SONAME, so the JNI library no longer records a build-machine path for it.
- The Android microphone works on devices without an Opus encoder (BlueStacks has none): client-core encodes the microphone with libopus, once, for every client. Checked on BlueStacks through the PC's microphone: the viewer asks for the permission and the host hears a non-silent level.

## [0.16.0] - 2026-10-09

### Added
- GameStream, our own implementation (mytop-project/tracker#110), first piece: pairing at both ends, a client for Sunshine and Apollo hosts (server info, pairing, app list, launch, quit), and a host face that stock Moonlight pairs with and lists apps from (`windowcast-gamestream`). Streaming over GameStream comes next.

### Removed
- `windowcast-apollo`, the Sunshine `serverinfo` and app-list reader: `windowcast-gamestream`'s client does both, with pairing.
- The account-login crate (`windowcast-directory`: password accounts and directory-issued session certificates). Nothing used it; windowcast's credential is the paired device.

## [0.15.0] - 2026-10-09

### Added
- Away from the LAN (mytop-project/tracker#113): a host can be reachable by the clients it trusts from anywhere ("Reachable away from home", off by default; UDP 47101). Both sides find each other the way Syncthing's devices do, with the code droidtop-agent uses, now shared as the `windowcast-rendezvous` crate: STUN for the address the NAT gives the rendezvous socket, Syncthing's global discovery for announcing and looking it up, and hole punching. Signaling runs over a small reliable stream on the punched socket (`transport::punched`) and the session crosses the NATs with ICE (`Session::away`). Only addresses go to discovery and STUN; nothing is ever relayed. The two sides learn each other's discovery IDs on a trusted session (`ControlMessage::Rendezvous`); a client then looks for a paired host away when it does not answer on the LAN (the reference app, `Client::connect_away`, `windowcast_connect_away`). A host takes no pairing from away.

### Removed
- The TURN relay wiring (`RelayConfig`, `Session::with_relay`): windowcast never sends a session through a relay.

## [0.14.0] - 2026-10-09

### Added
- Adaptive quality (mytop-project/tracker#114): the host holds each stream's encoder to what the network carries, cutting the bitrate on packet loss (the client's RTCP receiver reports) or a growing round trip (the host now pings the client too, and clients answer), and growing it back on a clean network until the settings rule again; when the rate is thin for the picture it lowers the frame rate to 30, then the picture to three quarters and half size, then 20 and 15 fps, and climbs back in reverse. Encoders change bitrate mid-stream where they can (NVENC, OpenH264; others are reopened), and the picture is scaled on the GPU (Windows) or by a box filter (Linux, read-back pictures).
- Per-stream ceilings from the client (`StreamOptions::limits`, `ControlMessage::StreamLimits`, `set_stream_limits` and `windowcast_session_set_stream_limits`): bitrate, frame rate and height, which the host never goes above. The reference app keeps them per app and shows each stream's quality, loss and round trip on both sides; the host reports them as `StreamQuality` (`stream_quality` events).
- `windowcast-testhost --microphone-level`: takes a client's microphone and prints its level once a second, keeping nothing.

### Changed
- Protocol version 5: stream options carry the client's limits. Hosts and clients from before do not connect to these.

## [0.13.0] - 2026-10-09

### Added
- Gamepads reach the host: each of a client's pads (up to four) becomes a virtual Xbox 360 pad, through ViGEmBus on Windows hosts and uinput on Linux hosts (laid out as the kernel's xpad driver reports one, with the same USB ids, so SDL, Steam and games map it as one). A session's pads are made at its first gamepad event and unplugged when the client removes them or the session ends. In the reference app they follow "Clients may drive streamed windows and use gamepads"; switched off, the pads are unplugged rather than left holding buttons. Hosts supply them through `WindowSource::gamepads` (a `GamepadSink` per session).

### Fixed
- A client that leaves while the host is renegotiating (for example right after stopping a stream) ends its session at once; the host used to wait out the 15 s negotiation timeout first.

## [0.12.1] - 2026-10-09

### Fixed
- Linux hosts no longer let the virtual microphone take over the speakers: where the sound server hands the default output, and the streams on it, to every new sink (module-switch-on-connect), the desktop's sound went into the microphone. The default and its streams are put back. (0.12.0 was tagged with this fault and not released.)

## [0.12.0] - 2026-10-09

### Added
- A client's microphone reaches the host, as Opus on its own track of the session, when the host allows it (off by default; "Clients may use their microphone here" in the reference app). Linux hosts make a virtual microphone through the PulseAudio API (a null sink and a source remapped from its monitor, `windowcast_microphone`), removed again when the client stops. Windows hosts play the voice into a virtual audio cable that applications record from (VB-CABLE, VoiceMeeter, Virtual Audio Cable or the Steam streaming microphone are picked up; `--microphone-device` names another).
- The Windows client sends the default recording device ("Send my microphone to the host" in the reference app), and the Android library (`Microphone`) and viewer send the device's microphone on Android 10 and later. client-core gains `start_microphone`, `send_microphone` and `stop_microphone` (and the same in the C interface).

## [0.11.0] - 2026-10-09

### Added
- Linux hosts send a window's sound too: through the PulseAudio API (PulseAudio, or PipeWire's pulse server) the window's application's own playback streams are recorded, and nothing else (found by its process, and the processes it started, from sway's tree). An application that starts playing later is picked up.
- `windowcast-testhost --tone`: the test pattern with a 440 Hz tone, for trying a client's sound; `windowcast-client` reports a window's sound (packets, level, pitch).
- The Android viewer shows how many sound packets it has played, and logs it every second.

## [0.10.0] - 2026-10-09

### Added
- A window's sound streams with its picture. Windows hosts capture what the window's application plays, and only that (WASAPI process loopback, Windows 10 2004 and later; a browser's sound from its child processes too), and send it as Opus on an audio track of the session. The Windows client plays it (with a mute switch in the reference app), and the Android library and viewer play it with MediaCodec and AudioTrack. Clients get each window's Opus packets from client-core (`next_audio`, and `windowcast_session_next_audio` in the C interface).

## [0.9.0] - 2026-10-09

### Added
- Linux hosts stream real windows: the Linux agent captures a window under any Wayland compositor with ext-image-copy-capture (wlroots 0.19 and sway 1.11 and later), encodes it with OpenH264, and serves the desktop backend under sway. Window ids stay the same across connections.
- Input on Linux under sway: pointer clicks land where they were made on the picture, and keys, typed text and Shift reach the window through a virtual pointer and keyboard.
- The reference app runs as a host on Linux in a Wayland session.

### Changed
- The software encoder (OpenH264) and the BGRA conversions are part of the library (host-core), shared by the Windows and Linux agents.

## [0.8.0] - 2026-10-09

### Changed
- Windows hosts convert each captured picture to the encoder's colour format on the graphics card and read back only that, instead of converting on the processor: about 8 ms less work per 1440p frame (NVENC H.265 at 60 fps: 30 to 37 frames a second on the owner's PC).
- When the encoder is on the same graphics card as the capture, pictures never leave the card: the encoder takes the converted texture as it is (NVENC H.265 at 60 fps: 37 to about 50 frames a second, 14 to 8 ms a frame). An encoder on another card (Quick Sync on the Intel side) still gets them through memory.

### Added
- `windowcast-client --codec h264|h265|av1` asks for a codec other than H.264 (only H.264 frames are decoded to check them).

### Fixed
- NVIDIA's encoders ignored the keyframe interval and sent one every second; they now keep the two-second interval the others keep, and send bitrate as set.
- `windowcast-app --no-window` exits when the host cannot start instead of running with nothing to do.

## [0.7.0] - 2026-10-09

### Added
- The reference application, `windowcast-app`: the minimal, complete demonstration of the library, a host, a client or both by its configuration, with a native window for each role. Pair by PIN, see the host's windows with what each shows and the backend the rules pick, set a backend per app, choose codec, encoder, frame rate and bitrate (changes reach running streams), switch input and clipboard sharing, watch live statistics, and keep paired hosts. Each streamed window opens in a window of its own, normal or fullscreen on a chosen display (F11 switches). `--connect HOST --stream APP` streams one window straight from the command line, and `--no-window` runs a host without its window. The host role is Windows-only for now.
- A Windows client end (`client-windows`): each streamed window is decoded on the graphics card by Windows' own decoder (Media Foundation with Direct3D 11) and shown through a flip-model swap chain, with no copy through the processor; pointer and keys go back when input is on. It decodes the codecs Windows has decoders for: H.264 always, H.265 and AV1 with Microsoft's HEVC and AV1 Video Extensions.
- The whole-desktop backend on Windows: a window cut out of a capture of its whole screen, with whatever covers it.
- Windows hosts can pick one graphics card's encoder (`--encoder nvenc`, `quicksync` or `amf`) on machines with more than one, and AV1 where the card encodes it.
- A host application can watch and steer a running host (`HostControl`: the PIN, a new PIN, the trusted clients, who is connected and every stream's counters), and clients can measure the round trip to the host and ask for a keyframe.
- Browser windows on video sites are detected as video.

### Fixed
- A window streamed a second time in one session never arrived at the client.
- Windows hosts sent pictures faster than the frame rate they were set to.

### Changed
- A host listening on a loopback address, and a client connecting to one, open no network ports at all: the session uses loopback only.

## [0.6.0] - 2026-10-09

### Added
- Input from the client: mouse, keyboard, typed text, touch and gamepads. Windows hosts click, type and scroll in the streamed window (a touch moves and clicks the pointer); gamepads reach the host but are not delivered on Windows yet.
- The clipboard's text is shared both ways while a session is open.
- The Android viewer sends touches, keyboard keys and gamepads, and shares the clipboard.
- The client is told a window's picture size before its first frame and whenever it changes.

### Security
- Input reaches only the windows the session is streaming; a client cannot click or type into any other window on the host.

### Changed
- The protocol version is now 4; older peers are refused.

## [0.5.0] - 2026-10-09

### Added
- A Windows host agent (`windowcast-agent-windows`). It lists the windows you would see in Alt+Tab, captures any one of them on its own (even when other windows cover it), and encodes it on the graphics card with NVIDIA, AMD or Intel's encoder, in H.265 when the card offers it, or in software. Choose the encoder with `--encoder` and see what the machine has with `--list-encoders`.

## [0.4.0] - 2026-10-09

### Added
- Real video streams end to end. A test-pattern host (`windowcast-testhost`, also for Windows) streams H.264 to any client, and the reference client can watch a window and checks every frame decodes.
- The client side is one surface for every client: a C interface (`client-core/include/windowcast.h`) to connect, pair or reconnect, list windows, start and stop streams, and pull events and whole frames ready for a hardware decoder.
- An Android library over that interface that decodes windows with the device's hardware decoders (AV1, H.265 or H.264, whichever it has), and a small viewer app to try it. Built for both arm64 and x86_64 Android.
- The host side is a library too: host agents now only supply their windows and encoders; pairing, sessions and streams are shared.

## [0.3.0] - 2026-10-09

### Added
- Each window can use the protocol that suits it. Windows carry a content hint (text, game, video, general), clients choose a backend from the user's own per-app rules and then a default table (text over RDP, games over GameStream, video by passthrough, everything else native), and hosts fall back to the native backend for anything they cannot serve yet. Only the native backend exists so far; the others are named and documented in docs/BACKENDS.md.
- Window video in H.265 and AV1 as well as H.264, chosen per window from what the client can decode.
- A client and host on the same device now connect even with no network up, over loopback.
- A host whose PIN was withdrawn after three wrong guesses shows a new one a minute later instead of needing a restart.

### Changed
- The protocol version is now 3; older peers are refused.
- Closing a session now tells the other side at once instead of leaving it to notice half a minute later.
- Moved to the current webrtc-rs release line (0.21).

## [0.2.0] - 2026-10-08

### Added
- Two devices now actually connect: the first time by the PIN the host shows, afterwards with the identities they pinned then. Each side's connection details are signed end to end, so whatever carries them (a LAN socket today) cannot swap them.
- Per-window video: the host can start and stop sending any number of windows as separate video streams on one connection, and the client receives each as whole frames ready for a hardware decoder, asking the host for a fresh keyframe after a loss.
- The Linux host agent now accepts clients over the network and answers their window-list requests, and the reference client pairs with it, reconnects to it and lists its windows.

### Changed
- The protocol version is now 2; version 1 peers are refused.

### Security
- A host stops accepting a PIN after three failed pairing attempts.

## [0.1.0] - 2026-09-28

### Added
- Core streaming stack: a versioned message protocol, persistent device identities with a pinned-peer trust store, and PIN pairing that authenticates the WebRTC fingerprint exchange, so an untrusted signaling channel cannot silently substitute keys.
- Multiple concurrent streams per session: each window or game stream is started and stopped on its own and carries its own backend, so the built-in WebRTC capture can run alongside a stream handed off to another protocol library.
- Account credentials through a directory server: password-based accounts and short-lived signed session certificates, so one host can serve many users without pairing every device individually.
- TURN relay support for sessions that need a relay to connect.
- A client for a local Sunshine/Apollo host that reads server information and parses the application list.
- A Linux host agent that lists the compositor's open windows, and a reference command-line client.

### Changed
- Session certificates now use the standardized PASETO v4.public token format instead of a custom envelope, with expiry enforced by the token format itself.
- CI cancels a run made obsolete by a newer push instead of letting both finish in parallel and report the same failure repeatedly.
- Rewrote the README introduction in a plainer, first-person voice.

### Fixed
- CI no longer leaves a write-capable repository token inside the checkout where build steps can read it, and pins the third-party steps it runs to exact revisions instead of moving tags.
