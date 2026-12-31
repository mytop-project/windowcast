#!/bin/sh
set -eu
apk add --no-cache alpine-sdk cargo clang-dev cmake linux-headers linux-pam-dev nasm \
    opus-dev pipewire-dev pulseaudio-dev pulseaudio-utils wayland-dev libxkbcommon-dev openssl-dev
adduser -D builder
addgroup builder abuild
mkdir -p /home/builder/local/windowcast-viewer
cd /home/builder/local/windowcast-viewer
cp /source/packaging/alpine/APKBUILD .
# Only abuild sets srcdir and the other recipe variables. Read the
# literal version here without executing the recipe as root.
pkgver=$(sed -n 's/^pkgver=\([0-9][0-9.]*\)$/\1/p' APKBUILD)
: "${pkgver:?expected a numeric pkgver in APKBUILD}"
cp "/source/windowcast-$pkgver.tar.gz" .
chown -R builder:builder /home/builder/local
su builder -c 'abuild-keygen -an'
# abuild signs the local repository index with this key and checks it
# against /etc/apk/keys, so the throwaway key must be trusted there.
# Newer abuild keeps it in ~/.config/abuild, older in ~/.abuild.
pubkey=
for key in /home/builder/.config/abuild/*.rsa.pub /home/builder/.abuild/*.rsa.pub; do
    [ -f "$key" ] && pubkey=$key && break
done
: "${pubkey:?abuild-keygen left no public key}"
cp "$pubkey" /etc/apk/keys/
su builder -c 'abuild checksum && abuild'
# abuild's repository folder has moved between releases: take the apk
# wherever this build put it.
apks=$(find /home/builder -path "*/$(apk --print-arch)/windowcast-viewer-*.apk" -type f)
[ -n "$apks" ] || { echo "abuild left no windowcast-viewer apk" >&2; exit 1; }
for apk in $apks; do cp "$apk" /out/; done
cp "$pubkey" /out/
cp fixture/windowcast-testhost /fixture/
cp APKBUILD /out/
