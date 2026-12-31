<h1 align="center">windowcast</h1>

<p align="center">
  <b>Stream application windows, not whole desktops.</b><br>
  One window per stream, paired by PIN, encrypted end to end, written in Rust.
</p>

<p align="center">
  <a href="https://github.com/mytop-project/windowcast/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/mytop-project/windowcast?style=flat-square"></a>
  <a href="https://github.com/mytop-project/windowcast/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/mytop-project/windowcast/ci.yml?branch=main&label=ci&style=flat-square"></a>
  <img alt="Rust" src="https://img.shields.io/badge/Rust-library-b7410e?style=flat-square&logo=rust">
  <img alt="Hosts: Windows and Linux" src="https://img.shields.io/badge/hosts-Windows%20%C2%B7%20Linux-2f7bf5?style=flat-square">
  <a href="LICENSE"><img alt="License: GPL-3.0" src="https://img.shields.io/github/license/mytop-project/windowcast?style=flat-square"></a>
  <img alt="Status: early" src="https://img.shields.io/badge/status-early-d69e2e?style=flat-square">
</p>

<p align="center">
  <a href="#what-it-does">What it does</a> ·
  <a href="#what-works-today">What works</a> ·
  <a href="#install">Install</a> ·
  <a href="#how-it-stays-safe">Security</a> ·
  <a href="#faq">FAQ</a> ·
  <a href="#build">Build</a> ·
  <a href="#licence">Licence</a>
</p>

windowcast is a library for streaming single application **windows** from a host to a client. Each window travels over the protocol that suits it, and several streams can run at once. It is the core behind droidtop's remote-window feature, and it is kept independent of droidtop so other projects can embed it.

## What it does

| | |
|---|---|
| **One window at a time** | Pick a window from the host's list and stream just that one, with its own sound. |
| **Right protocol per window** | The native WebRTC tracks carry most windows. A game can go over GameStream and a text editor over RDP. The backend is chosen per window. |
| **Pairing by PIN** | A PIN shown on the host authenticates the connection, then both devices pin each other's identity for later reconnects. |
| **Input both ways** | Mouse, keyboard, typed text, touch and up to four gamepads go to the host. The clipboard goes both ways. |
| **Adapts to the network** | The host steps frame rate and picture size down when the link is thin and climbs back when it clears. |
| **Away from home** | Finds a paired device off the local network with hole punching. Addresses only, never data, and no relay. |

## Streaming from Droidtop

Droidtop uses the Windowcast host embedded in Droidtop Agent and opens the
stream in Droidtop’s own Android activity through the Windowcast library.
Pythia can serve the same Windows remote-play flow through its embedded
Droidtop Agent. Pair the desktop with Droidtop and allow the handheld to
start games on it for remote play.

| Desktop host | Droidtop integration |
|---|---|
| Windows | The agent starts the game and streams its window with Windows Graphics Capture and application audio with WASAPI. Host gamepad input uses ViGEmBus. |
| Linux | In a native Mytop compositor session, the agent can share one compositor-granted window as video. The viewer can also drive that window while the person at the computer grants control (Super+Shift+C in the Mytop compositor), and the viewer is told when control is granted or taken back. This requires the agent's `granted-windowcast` feature. |
| macOS | Pairing, library discovery, and save sync are available in the agent. Windowcast now has a macOS capture backend (`windowcast-agent-macos`, view only, not yet run on a real Mac); Droidtop Agent does not embed it yet. |

See the [Droidtop Agent setup guide](https://github.com/mytop-project/droidtop-agent#windowcast-support-by-platform)
and the [embedded client and host upgrade notes](docs/ANDROID-VIEWER.md#upgrading-embedded-hosts-and-clients).

## Windowcast backend capabilities

windowcast is early. The identity, pairing and protocol pieces are real and tested, and the rest is built crate by crate.

| | Windows host | Linux host |
|---|---|---|
| Stream a window (H.264, H.265, AV1 tracks) | yes, GPU or software encoding | yes, Wayland (sway 1.11 and wlroots 0.19 or later, KDE Plasma), GPU through FFmpeg (NVENC, VA-API, AMF) or OpenH264 |
| Window sound | yes | yes |
| Input and clipboard | yes | pointer and keys under sway; clipboard text when sharing is turned on |
| Gamepads (up to four, as Xbox 360 pads) | through ViGEmBus | through uinput |

Clients: the Windows client decodes with Media Foundation and sends pointer and keys back. The Android library and viewer decode with MediaCodec.

Not done: a capture test on a real Mac and input on macOS hosts, rumble tested on physical controllers, GPU encoding on Linux tested on a real GPU (CI has none), and a microphone from the Linux client. The Android library builds in CI for arm64-v8a and x86_64 but has not yet been run on a device.

The full crate-by-crate list is in [docs/OVERVIEW.md](docs/OVERVIEW.md), and the backend design is in [docs/BACKENDS.md](docs/BACKENDS.md).

## Install

Every [release](https://github.com/mytop-project/windowcast/releases/latest) lists its files.

**Linux (x86_64 or aarch64)**, for you only and without root:

```
curl -fsSL https://github.com/mytop-project/windowcast/releases/latest/download/install.sh | sh
```

Add `-s -- --autostart` after `sh` to start the host agent when you sign in. The script checks the download against `SHA256SUMS-linux`, puts the programs in `~/.local/bin` and lists everything it creates in `~/.local/share/windowcast/install-manifest`. `~/.local/share/windowcast/uninstall.sh` removes exactly that list.

Other forms, with the same programs: `windowcast-linux-<arch>.tar.zst`, a single `.run` file, a `.deb` for Debian and Ubuntu, and an `.rpm` for Fedora and openSUSE. There is no Flatpak, because a sandbox would defeat a program that controls the session it runs in.

**Windows (x86_64):** download `windowcast-app-<version>-windows-x86_64.exe` for the reference app, or `windowcast-agent-windows-<version>-x86_64.exe` for the host agent alone. For gamepads on the host, install the ViGEmBus driver.

**Android:** `windowcast-viewer-<version>.apk` is the viewer, signed with the release key (another app, such as droidtop, can open a paired host in it: [docs/ANDROID-VIEWER.md](docs/ANDROID-VIEWER.md)); `windowcast-viewer-<version>-debug.apk` is a test build, and `windowcast-android-<version>.aar` is the library for embedding.

To try the standalone reference app, run `windowcast-app` on two machines. Like Parsec, each one shares its own computer in the background and lists the others to connect to: enter one machine's address and the PIN its window shows into the other, then pick a window or a whole display. Closing the window leaves the app in the tray, still sharing; "Pause sharing" stops it.

## How it stays safe

WebRTC encrypts the media, but its handshake is only as trustworthy as the channel that carries the fingerprints. windowcast closes that gap with a PIN-based key exchange (SPAKE2) that authenticates the fingerprint exchange itself. A persistent Ed25519 identity takes over for every later connection. The full model is in [docs/SECURITY.md](docs/SECURITY.md).

## FAQ

**Is it a whole-desktop remote tool?**
No. It streams windows. A desktop can be one of them.

**Is it compatible with NoMachine, Moonlight or Parsec?**
It is a new design built on WebRTC. A stock Moonlight client can pair with its GameStream host and stream windows from it, but the native protocol is its own.

**Does it need a server?**
No. Devices find each other on the local network, or away from it by hole punching. There is no relay.

**Is it part of droidtop?**
No. droidtop uses it, and any project can embed it through the C interface in `client-core`.

## Build

```
cargo build --workspace
cargo test --workspace
```

The Android library and viewer have their own steps, and the Linux host agent needs Wayland and PulseAudio development headers. Both are in [docs/OVERVIEW.md](docs/OVERVIEW.md).

## Licence

GPL-3.0-only, see [LICENSE](LICENSE) and [NOTICE](NOTICE) for third-party crates. The RDP backend links IronRDP's protocol crates (MIT or Apache-2.0).
