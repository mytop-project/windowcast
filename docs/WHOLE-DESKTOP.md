> Historical design notes. Current protocol, implementation and explicit per-peer capability grants supersede any conflicting assumptions below.

# Whole-desktop mode: status, gaps and how to call it verified

Tracker: mytop-project/tracker#112 ("whole desktop as one track as well as
single windows"). Under master #118. Read [ARCHITECTURE-MAP.md](ARCHITECTURE-MAP.md) first.

## What counts as a whole-desktop pass

A pass is: a real compositor output (a KDE monitor on the owner's Bazzite
host), captured whole, encoded, carried over a paired and authenticated
windowcast session, decoded and shown by the Windows desktop viewer, with the
output's own size and content. These are **not** passes: a test pattern
(`windowcast-testhost`), a single-window capture, or a window cropped out of
its output (`Capture::desktop`, `BackendKind::Desktop`). A Tailscale link from
Bazzite to the Windows laptop shows reachability only.

## State of each layer (this branch)

| Layer | State |
| --- | --- |
| `agent-linux` capture of a whole output | **Written** (`Capture::output`, `Capture::output_names`). Pure logic unit-tested; a sway-headless integration test added (`tests/output.rs`). Neither has run: no Rust toolchain on the workstation, CI only. Never run against KWin. |
| `agent-linux` `WindowSource` for a monitor | **Missing.** `list_windows` lists toplevels only; `open_desktop` still takes a window id and crops it. |
| `protocol` | `StreamTarget::Desktop` exists and carries no output name; `StreamBackend::Desktop` is documented as "not built yet" for it. No way to list monitors. |
| `host-core` | Refuses every non-window `StreamStartRequest`. No per-desktop authorization. |
| Windows viewer | Shows window streams. A desktop stream would need an output-sized window, a desktop-specific input mapping, and a distinct title and indicator. |
| KWin | **Unverified**: whether the compositor in Plasma 6.8 offers `ext_output_image_capture_source_manager_v1` and `ext_image_copy_capture_manager_v1` (and the buffer formats and transform events it sends) must be read from a live session with `wayland-info` or `WAYLAND_DEBUG`. If it does not, the other route is the portal/PipeWire path (what KDE's `krdp` uses), which is not written. |

## Design for the missing pieces

1. **Naming a monitor.** Add a monitor entry to the window list rather than a
   second list: a `WindowInfo` whose `kind` is a new `WindowKind::Monitor`
   variant, `title` the output name and make/model, `width` and `height` the
   picture size, and an id from a hash of a `monitor:` prefix plus the output
   name (never colliding with a toplevel identifier). Older clients that do not
   know the variant must not list it as a normal window; check `WindowKind`'s
   serde handling before adding (a new variant is a wire change and bumps the
   protocol version).
2. **Opening it.** `WindowSource::open_desktop` already exists; for a monitor
   id it opens `Capture::output(name)` and never `Capture::desktop`. A monitor
   id passed to `open` (the per-window path) is refused.
3. **Selecting `StreamTarget::Desktop`.** Keep the explicit target: a client
   that asks for the desktop names the monitor. `Session::handle` routes it to
   the same `start_stream` with a monitor id. A client never receives a
   whole-desktop picture unless it asked for one (BACKENDS.md already says so).
4. **Input needs its own authorization.** Today the gate is "the session
   streams that window" (`Session::input`). A monitor stream must not inherit
   it. Required: a per-peer, per-host-owner grant of **desktop input**, off by
   default, separate from the existing view-only flag, shown on the host
   (who has it, a revoke button) and sent to the client as
   `remote_input_blocked`. Until it exists a desktop stream is view-only, and
   `accepts_remote_input` must be false for monitor targets. Clipboard follows
   input. The injector needs output-relative coordinates (sway or KWin layout),
   not window-relative ones.
5. **Rotation, scale, several monitors.** `Capture::output` refuses a buffer
   whose transform event reports a rotation or flip rather than streaming a
   sideways monitor; handling it is follow-up work. Scale is already carried
   by the buffer size. Several monitors are several streams, never an
   implicit pick: `Capture::output(None)` fails when more than one output
   exists.
6. **Reconnect.** A monitor stream must survive the viewer reconnecting
   (`Resume`) without re-pairing, and must end when the output goes away
   (the session's `stopped` event).

## Verification ladder (use these words in reports)

1. **local**: committed on a branch on the workstation.
2. **published**: pushed to a `review/*` branch.
3. **built**: CI built it (`cargo build --workspace --all-targets`).
4. **tested**: CI unit and sway-headless tests passed. Says nothing about KDE.
5. **installed**: put on the Bazzite host (needs the owner's go-ahead).
6. **live-verified**: a real KDE monitor on the Windows viewer, with the
   input, audio and reconnect checks below. Only this earns "whole-desktop
   pass".

Live checks: picture size equals the monitor's; moving a window on the monitor
shows on the viewer; input without the desktop-input grant does nothing;
with it, a click lands where the viewer's pointer is; audio plays and stops
with the stream; killing the network and restoring it resumes without a PIN;
unplugging the monitor ends the stream with a reason.

## Not done here

No KWin probe, no Windows viewer change, no protocol or host-core change, no
installation. Those are the next steps, in order: the KWin probe (decides the
capture route), the protocol variant, host-core routing and the input grant,
the viewer.
