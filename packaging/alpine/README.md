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
repository's normal signing process. Pin `windowcast-viewer=0.40.1-r0`
from that repository and record its signed digest. Never install the CI
public key as a system trust anchor. Bump pkgrel for a changed build on
the same upstream version. Edge dependencies float, see installed.txt.
