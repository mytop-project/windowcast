> Historical design notes: actual KdeSource/Wayland implementation and scoped per-peer admission take precedence. Portal lifecycle and restore-token experiments are retained in the merged original history, not enabled in the runtime.

# KDE capture and input: portal ScreenCast, PipeWire, RemoteDesktop

Decision (owner's coordinating session, 2026-12-02): on KDE, windowcast
captures a monitor through the desktop portal's ScreenCast (v6) and PipeWire,
and takes input through the RemoteDesktop portal (v2, `ConnectToEIS`) and
libei. Reason: KWin 6.8.3 does not offer ext-image-copy-capture
([KWIN-PROBE.md](KWIN-PROBE.md)). The ext route stays as its own backend
(sway, and Carabiner's compositor-granted capture) behind the same trait.

Status words: **designed and partly written, CI-tested for the pure parts.
Nothing here has captured a real KDE monitor.**

## Two gates, never merged

1. Windowcast's own grant (`desktop`, `desktop_input` in `windowcast-accounts`,
   enforced by `host-core::input_gate`): may *this peer* see or drive a whole
   desktop.
2. KDE's portal dialog: may *this host process* capture or inject input on
   this user's session.

A portal approval never stands in for gate 1, and a granted peer still sees
nothing until gate 2 is passed. A backend is opened only after gate 1 passes.

## Trait boundary (written)

`agent-linux/src/desktop/`:

- `DesktopBackend { name, monitors, open }` and `MonitorCapture { next }`;
  `Monitor`, `CaptureError { Denied, Unavailable, Ended, Failed }`.
- `ext::ExtBackend`: the existing `Capture::output` behind the trait.
- `frame::Frame`: a picture with its own stride and pixel order
  (`Bgrx/Bgra/Rgbx/Rgba`), converted to the encoder's tightly packed opaque
  BGRA (`Picture`), so PipeWire's padded or RGB-ordered buffers feed the
  existing encode path unchanged.
- `session::Lifecycle`: the portal call order (`CreateSession`,
  `SelectSources`, `Start`, streaming, closed) with the meaning of each
  response code (0 ok, 1 cancelled, 2 other), as a pure state machine.
- `restore::RestoreStore`: the portal restore token in one 0600 file.

### Reconnect versus restore (kept distinct)

| | Same-host reconnect | Portal restore after host restart |
|---|---|---|
| Who | a peer this host already trusts | the host's own user, to KDE |
| Skips | the PIN (resume by identity) | KDE's share dialog |
| Never skips | the Windowcast grant | pairing, and the Windowcast grant |
| Stored in | trust store (`identity`) | `RestoreStore` file, never sent to a peer |

A token is saved only after a session streamed, and dropped when KDE revokes
the share (`Lifecycle::token_is_stale`).

## Dependencies (licence check, GPL-3.0-only workspace)

From crates.io on 2026-12-02. All are MIT, which GPL-3.0 can include.

| Crate | Version | Licence | Use | Pick |
|---|---|---|---|---|
| `ashpd` | 0.14.3 | MIT | ScreenCast and RemoteDesktop portal clients, `connect_to_eis` | **yes** |
| `pipewire` + `libspa` | 0.10.1 | MIT | receive the monitor's PipeWire stream | **yes** |
| `reis` | 0.7.1 | MIT | libei protocol in pure Rust, over the fd from `ConnectToEIS` | **yes** |
| `ei` | 0.2.0 | Apache-2.0 | C libei bindings, last updated 2021 | no: stale and needs libei |

Why: ashpd is the maintained portal client (very widely used) and returns the
PipeWire node ids, restore token and EIS fd; pipewire-rs is the upstream
binding; reis avoids a C libei dependency. `pipewire` needs the system
`libpipewire-0.3` development files and libclang at build time, so it goes
behind a cargo feature `kde-portal` (off by default) and CI installs those
packages for that build only. The default build and the sway tests stay as
they are.

## Still to write (in order)

1. `portal` module (feature `kde-portal`): drive `Lifecycle` with ashpd
   (monitor source, `PersistMode::ExplicitlyRevoked`, restore token from
   `RestoreStore`), then a PipeWire stream asking for BGRx/BGRA/RGBx/RGBA
   and handing `Frame`s to `MonitorCapture::next`.
2. Input: RemoteDesktop session on the same portal session,
   `ConnectToEIS`, `reis` sender; events pass `InputGate` first.
3. Host-core: a `StreamTarget::Desktop` arm, a monitor listing, and the
   desktop grant check (`decision.desktop_allowed()`); then wire `InputGate`
   into `Serving::open` and `Serving::input`.
4. Viewer: a monitor picker.

Rotated monitors: PipeWire frames arrive in the output's own orientation; the
viewer must carry the transform. The first real run uses DP-5 (2560x1440, not
rotated), never HDMI-A-4.

## First real run on DP-5

Not done. When a CI-built commit has steps 1 to 3 it is the first stream
test: ask the owner, then follow FIRST-KWIN-RUN.md. The KDE dialog will
appear once; choose DP-5. Until then no claim is made that KDE capture works.
