# Alpine Edge Wayland viewer

Use `windowcast-viewer HOST:PORT APP_OR_TITLE` in the current Wayland session
as the user who already trusts the host in Windowcast. The launcher uses the
app's existing client state under `$XDG_CONFIG_HOME/windowcast/app` (normally
`~/.config/windowcast/app`). It accepts no PIN or host options. The private
app executable still contains upstream sharing code. No service, desktop
capture grant, autostart entry or test host is installed. Kerberos is disabled.

Push the committed tree to a fresh `ci/alpine-viewer-*` branch for the
Alpine Edge viewer workflow. Keep pkgver in sync with Cargo.toml. Each job
archives HEAD, generates a local source checksum and ephemeral signing key,
builds with abuild, then installs in a fresh container. Only the synthetic
loopback peer uses initial PIN enrollment. The second invocation must display
a decoded frame with the installed launcher and saved trust.

For a test image require both green jobs for the same full commit. Select
`windowcast-viewer-edge-aarch64-<sha>` (x86_64 for desktop testing).
Check manifest.txt against the expected source and architecture and run
`sha256sum -c SHA256SUMS` inside the trusted Actions download. Record the
source SHA, arch, APK filename and SHA256 in the image manifest. Rebuild
the same git archive with the supplied checksummed APKBUILD using the image
repository's normal signing process. Pin `windowcast-viewer=0.41.0-r0`
from that repository and record its signed digest. Never install the CI
public key as a system trust anchor. Bump pkgrel for a changed build on
the same upstream version. Edge dependencies float, see installed.txt.

## Required repositories

Building and installing need the official Alpine Edge `main` and `community`
repositories (`pulseaudio-utils` is in `community`). Only the disposable CI
containers enable `community`, in the workflow's `docker run` commands.
`build.sh` and `smoke.sh` never change repository configuration. Local users
must enable the official community repository themselves, for example by
adding the same mirror's `/edge/community` line to `/etc/apk/repositories`.
Nothing is published.

## Guest app windows

Run `windowcast-viewer --guest-windows HOST:PORT` as the paired desktop user.
On success stdout is a JSON object with version 1, host_id (string), windows
(array of id, app_id and title strings), audio false and input false. Pass
the selected values as separate arguments to
`windowcast-viewer --guest-window HOST:PORT HOST_ID WINDOW_ID`.
Treat titles as untrusted display text. Refresh on each launch, verify the
expected guest identity and never persist window IDs across guest restarts.
Only top-level normal windows qualify. An empty list means there is no
selectable app now. A list alone establishes neither sound nor input (the
list's `audio` and `input` stay false) and does not establish playback.

### Sound and input

Both are off unless asked for, with trailing options on `--guest-window`:
`--audio` plays the window's sound, `--input` sends this viewer's pointer and
keys. They are requests. The host decides, under the pairing this viewer
already has and the host's own stream grants and policy; nothing here
bypasses or widens them, and the viewer never pairs, signs in or changes a
grant. Each change is printed as one JSON line:
`{"capabilities":{"audio":{...},"input":{...}},"version":1}`.

- audio `state`: `off` (not requested), `waiting` (requested, no sound has
  played; the host may grant none, e.g. no consent for this window),
  `playing` (`granted` true, with a `packets` count: only once a host packet
  was decoded and written to the player) or `failed` (with `reason`, e.g. no
  `pacat`; the picture goes on). Sound plays through `pacat` on the user's
  PulseAudio or PipeWire-Pulse default sink, started on the first packet.
  The APK, .deb and .rpm all depend on `pulseaudio-utils`, which provides
  `pacat`. On Alpine Edge it is in the official `community` repository
  (`cmd:pacat`), so installing the APK needs the matching official Edge
  `community` repository enabled alongside `main`. When `--audio` is given
  and no executable `pacat` is on `PATH`, the viewer reports audio `failed`
  at once instead of `waiting`. The .deb and .rpm also install the same
  `windowcast-viewer` entry point to `/usr/bin`.
- stdout is JSON lines only (the capability lines, and the list object for
  `--guest-windows`). The streaming banner, statistics and connection log go
  to stderr in guest mode; without `--guest-*` they stay on stdout.
- input `state`: `off`, `enabled` (this viewer sends it and the host has not
  refused it) or `blocked_by_host` (the host reported remote input blocked,
  and nothing is sent). The host sends no positive acknowledgement, so
  `enabled` is never proof of delivery. The host delivers input only to a
  window this session streams and drops it for good when the grant is
  revoked.

Revocation or a policy change on the host ends the session: sound stops,
input stops, and the viewer exits when its window closes. Check
`host_id` against the expected guest before use; a different identity exits
with an error and streams nothing. Unknown options are errors.

The guest must already expose a paired Windowcast host. Linux can use
droidtop-agent share-granted-window under a live compositor grant. On Windows
use an active Windowcast host exposing the desired window. These commands
neither install an agent nor launch an executable inside a guest. They
do not create pairings or follow popups. Shared home stays on the configured
filesystem transport and is not negotiated by the Linux viewer. A desktop
console is separate.
