> Historical design notes. Current protocol, implementation and explicit per-peer capability grants supersede any conflicting assumptions below.

# Plan: the first real KWin run (Bazzite host to the Windows laptop)

A checklist for the first time a real KDE monitor is streamed with
windowcast. It is a plan: nothing here has been run, and **writing it changed
no host**. Every step that changes the Bazzite host (installing, opening a
port, enabling a service) needs the owner's go-ahead first. Result words come
from [WHOLE-DESKTOP.md](WHOLE-DESKTOP.md): only step 8 earns "whole-desktop
pass".

Reachability over Tailscale between the two machines is **not** a stream test;
it only gives the viewer an address to connect to.

## 0. Preconditions (nothing to install yet)

- A windowcast build from a CI-built commit that contains whole-desktop
  streaming end to end. **That does not exist yet**: the protocol, host-core
  and viewer pieces in WHOLE-DESKTOP.md are not written. Until they are, step 1
  and 2 can run (they need only the capture layer); steps 3 onward cannot.
- Record the exact commit SHA and which CI run built it. The Windows viewer
  and the Linux agent must come from the same commit.
- The Plasma session on the host is a Wayland session (not X11). Note the
  KWin and Plasma versions (`kwin_wayland --version`, `plasmashell --version`).

## 1. Does KWin offer the capture protocols? (read-only probe)

On the host, in the Plasma session, with nothing installed:

```bash
wayland-info | grep -E "ext_image_copy_capture_manager_v1|ext_output_image_capture_source_manager_v1|ext_foreign_toplevel_list_v1|wl_output|wl_shm"
```

Expected for the capture path: `ext_image_copy_capture_manager_v1` and
`ext_output_image_capture_source_manager_v1` present, `wl_output` at version 4
or later (needed for output names). Record the output verbatim.

- Both present: the `Capture::output` route is viable. Continue.
- Either missing: the whole-desktop capture on KDE must use the portal and
  PipeWire route instead (what krdp uses). That is new capture code and a
  design decision for the owner; stop and report. Do not call a window-only
  path a fallback.

Also record the monitor names and sizes (`kscreen-doctor -o`), the scale and
any rotation of each output. `Capture::output` refuses a rotated or flipped
buffer, so a rotated monitor will fail with that message, not stream sideways.

## 2. Capture layer on the real monitor (needs a test binary, not the stream)

Run a small binary built by CI that calls `Capture::output_names()` and then
`Capture::output(Some(name))` and writes one picture to a PNG. No network.

Checks:
- the names match `kscreen-doctor -o`;
- with two or more outputs, `Capture::output(None)` fails and lists them;
- the PNG is the monitor's own size (times scale) and **shows the whole
  monitor**: panel, wallpaper and open windows, not one window;
- moving a window, then capturing again, shows the change;
- unplugging or disabling the output ends the capture with "the output went
  away" rather than hanging.

## 3. Host side, view only first

Start the agent as the Plasma user (not root), with desktop input **off**
(the default; the grant is in WHOLE-DESKTOP.md). Open pairing and note the
PIN. Confirm the host window or log shows: the monitor listed as a monitor
(not a window), its size, and "input: off".

## 4. Pair and connect from the Windows laptop

On the laptop, pair with the PIN over the Tailscale address. Checks:
- pairing succeeds once with the PIN; a wrong PIN fails and the host shows the
  lockout; a second connect after that **resumes without a PIN**;
- the host shows the laptop as a trusted device with its short fingerprint;
- the viewer lists the monitor, labelled as a monitor.

## 5. The picture

Start the monitor stream. Checks:
- the viewer window is the monitor's size (or scaled, with the same aspect);
- the viewer's statistics show the codec, frame rate and bitrate the host
  chose; a frame arrives while nothing changes (the one-second refresh);
- dragging a window on the host shows on the laptop with a latency you can
  read off the clock (put a clock app on the monitor and film both, or compare
  a millisecond clock);
- the host and viewer logs name the backend as the whole-desktop one, never
  `Desktop` crop and never `Native` window.

## 6. Input, with and without authorization

1. With the desktop-input grant **off**: click and type in the viewer. Nothing
   happens on the host; the viewer shows input as blocked.
2. Turn the grant on **on the host** for this device only. The host shows who
   holds it. Click a known spot on the monitor: the host's pointer lands there
   (check at a corner and the centre, and on a scaled output). Type into a
   focused window.
3. Revoke on the host: input stops at once, mid-session, with no reconnect.
4. A second, unpaired or different device never gets input.

## 7. Audio

- Play a known tone on the host. The viewer plays it; its level follows the
  host's. Whole-desktop audio plays only for a stream granted Desktop
  explicitly, from the default playback sink's monitor (see BACKENDS.md). CI runs an
  isolated-sink fixture, but no run on real hardware has been
  recorded: record what you hear here, and "no audio" if the grant was not
  given. Do not substitute a window's sound.
- Stopping the stream stops the audio; muting the viewer does not stop the
  stream.

## 8. Reconnect

- Disconnect the laptop's network for 20 s, then restore it. The viewer
  resumes by itself (the schedule in `app/src/reconnect.rs`: 1, 2, 4, 8, 15,
  30 s), without a PIN, and the picture returns.
- Stop the host agent and start it again within a minute: the viewer resumes.
- A manual disconnect in the viewer does **not** reconnect.
- Revoke the laptop on the host, then try to resume: it must be refused, and
  the viewer gives up after its eight attempts.
- Unplug the monitor: the stream ends with a reason and does not freeze.

A run that passes 1, 2 and 5 with the picture of a real KDE monitor on the
laptop, and 6 to 8 as written, is the "live-verified whole-desktop pass".
Report it with: the commit SHA, the CI run, KWin and Plasma versions, the
`wayland-info` output, and for each numbered check pass, fail or not run.

## What to record on any failure

The agent's and viewer's logs, `WAYLAND_DEBUG=1` output of the capture
connection (first 200 lines), the exact error string, and the monitor
configuration. Do not change the host to make a check pass.
