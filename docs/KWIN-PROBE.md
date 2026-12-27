> Historical design notes: actual KdeSource/Wayland implementation and scoped per-peer admission take precedence. Portal lifecycle and restore-token experiments are retained in the merged original history, not enabled in the runtime.

# KWin probe: read-only commands and what each result means

For the first real KDE run (see [FIRST-KWIN-RUN.md](FIRST-KWIN-RUN.md)). Every
command here only reads. None installs, writes, opens a port or starts a
stream. They can be run by the owner on the host, or from the `lavender-f45`
distrobox, which sees the same Plasma Wayland session:

```bash
distrobox-host-exec distrobox enter lavender-f45 -- <command>
```

## Results already obtained (2026-12-02, from lavender-f45, nothing changed)

Host: KWin 6.8.3, Plasma 6.8.3, Wayland session. These are **probe results,
not a stream test**; they say what is possible, not that anything works.

| Probe | Result |
|---|---|
| `kscreen-doctor -o` | four outputs: DP-5, HDMI-A-5, DP-4 each 2560x1440 at scale 1, rotation normal; **HDMI-A-4 rotation 2 (rotated 90 degrees), 1440x2560** |
| Wayland globals | `wl_output` v4 (x4), `wl_shm` v2, `zwp_linux_dmabuf_v1` v6, **`zkde_screencast_unstable_v1` v6**, `org_kde_kwin_fake_input` v6, `zwp_relative_pointer_manager_v1`; **no `ext_image_copy_capture_manager_v1`, no `ext_output_image_capture_source_manager_v1`, no `ext_foreign_toplevel_list_v1`** |
| Portal `ScreenCast` | version 6; `AvailableSourceTypes` = 7 (monitor, window, virtual); `AvailableCursorModes` = 7 |
| Portal `RemoteDesktop` | version 2; `AvailableDeviceTypes` = 7 (keyboard, pointer, touchscreen); has `ConnectToEIS` |
| PipeWire | 1.6.11 running; `kwin_wayland` and `xdg-desktop-portal-kde` are clients |
| Tools missing in the container | `wayland-info`, `pw-dump`, `pw-cli`, `pw-top`, `wayland-scanner` (`wpctl`, `busctl`, `kscreen-doctor`, `python3` present) |

### Host-session result (settles the caveat below)

The same probe run **in the host session itself**, not a container
(`distrobox-host-exec python3 -I docs/probes/wl_globals.py`, read-only):
`ext_image_copy_capture_manager_v1`, `ext_output_image_capture_source_manager_v1`
and `ext_foreign_toplevel_list_v1` are **absent there too**. Only
`zkde_screencast_unstable_v1` v6 offers capture. So on KWin 6.8.3 the ext
route is not merely hidden from a container client: KDE capture goes through
the portal and PipeWire ([KDE-CAPTURE.md](KDE-CAPTURE.md)).

### What this means

1. **`Capture::output` (ext-image-copy-capture) is not available to an
   ordinary client on this KWin.** The globals are not advertised to the probe
   client. The host-session probe above confirms they are absent for an
   ordinary client there too, so the KDE whole-desktop capture must use the **portal ScreenCast + PipeWire**
   route (the route krdp uses), which is new capture code. That is the design
   decision FIRST-KWIN-RUN.md step 1 said to stop and report on. The sway
   capture path stays as it is; it is simply not the KDE path.
2. **Input has a real KDE route**: portal RemoteDesktop with `ConnectToEIS`
   (libei), not uinput. Its permission dialog is a second, KDE-side gate on top
   of the desktop-input grant in WHOLE-DESKTOP.md, and the first-run plan
   should expect that dialog.
3. **HDMI-A-4 is rotated.** On the ext-image-copy route `Capture::output`
   refuses a rotated output on purpose. On the portal route PipeWire delivers
   the compositor's own frame, so the viewer must carry the output's
   transform; do not pick HDMI-A-4 for the first test. Use one of the three
   unrotated 2560x1440 outputs (DP-5 is the primary).
4. **Four monitors**: "whole desktop" must be chosen per monitor (or as a
   chosen union) and never guessed. The 2560x1440 at 75 Hz outputs make a
   good first target; the full desktop is 7680+1440 wide by 2560 tall at the
   extremes, so a union is a later step.

## Commands (copy and run)

Run each on the host in the Plasma session, or prefix with the distrobox line
above. `NO_COLOR=1` keeps `kscreen-doctor` output readable in logs.

### A. Versions and session

```bash
echo "$XDG_SESSION_TYPE $XDG_CURRENT_DESKTOP"; kwin_wayland --version; plasmashell --version
```

Meaning: `wayland KDE` and 6.8.x expected. `x11` means this whole plan does
not apply to this session; stop.

### B. Monitors

```bash
NO_COLOR=1 kscreen-doctor -o
NO_COLOR=1 kscreen-doctor -j > /dev/stdout
```

Per output record: name, size, scale, rotation, geometry, enabled. Meaning:
the names are what the monitor picker must show; `Rotation` other than 1
(normal) flags an output for the transform caveat above; `Scale` other than 1
means the buffer size is size times scale.

### C. Wayland globals (works without `wayland-info`)

```bash
python3 -I docs/probes/wl_globals.py
```

`docs/probes/wl_globals.py` connects to the compositor, prints the globals and
disconnects; it binds nothing. If `wayland-info` exists, `wayland-info` is
equivalent. What to look for:

| Global | Present means |
|---|---|
| `ext_image_copy_capture_manager_v1` + `ext_output_image_capture_source_manager_v1` | `Capture::output` is viable on KDE |
| `ext_foreign_toplevel_list_v1` | window capture by handle is viable |
| `zkde_screencast_unstable_v1` | KWin's own screencast protocol exists (what the portal uses); not usable by windowcast directly without authorization, but proves the portal route has a backend |
| `zwp_linux_dmabuf_v1` | dmabuf frames possible (zero-copy later) |
| `org_kde_kwin_fake_input` | privileged input injection exists; **do not use it**, the portal/EIS route is the authorized one |

### D. Portal ScreenCast and RemoteDesktop (read-only properties)

```bash
busctl --user introspect org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.ScreenCast
busctl --user get-property org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.ScreenCast AvailableSourceTypes AvailableCursorModes version
busctl --user get-property org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.RemoteDesktop AvailableDeviceTypes version
```

Bit values: `AvailableSourceTypes` 1 = monitor, 2 = window, 4 = virtual (7 = all).
`AvailableCursorModes` 1 = hidden, 2 = embedded, 4 = metadata. RemoteDesktop
`AvailableDeviceTypes` 1 = keyboard, 2 = pointer, 4 = touchscreen. Meaning:
monitor bit set means a whole-monitor ScreenCast session can be requested;
`ConnectToEIS` present means libei input is possible. **Reading these
properties starts no session and shows no dialog.** Calling `CreateSession`
and `SelectSources` does, and is part of the capture test, not this probe.

### E. PipeWire

```bash
pw-dump > pw.json        # if installed
wpctl status             # present in the container
```

`pw-dump` lists every PipeWire node. Before any stream: expect audio devices,
no video-source node from KWin. Meaning: after the portal capture test starts,
a new `Video/Source` node owned by `kwin_wayland` (or the portal) appears with
the chosen monitor's size; its absence after a granted `Start` means the
portal route failed. `wpctl status` shows only the audio side and the client
list (it confirms `kwin_wayland` and `xdg-desktop-portal-kde` are connected).
Install `pipewire-utils` in the container (not on the host) to get `pw-dump`.

## Decision table

| After A to E | Next step |
|---|---|
| ext-image-copy globals present for the host-session probe | continue FIRST-KWIN-RUN.md step 2 with `Capture::output` |
| absent, portal monitor bit set, PipeWire running | design the portal ScreenCast + PipeWire capture backend (new code; owner decision); input via RemoteDesktop/EIS |
| absent, portal monitor bit unset | KDE cannot be a whole-desktop host with these components; report |

Nothing here has been run on the Windows laptop, nothing streamed, and no host
or container setting changed.
