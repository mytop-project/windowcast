#!/bin/sh
set -eu
apk add --no-cache alpine-sdk cargo clang-dev cmake linux-headers linux-pam-dev nasm \
    opus-dev pipewire-dev pulseaudio-dev wayland-dev libxkbcommon-dev openssl-dev
adduser -D builder
addgroup builder abuild
mkdir -p /home/builder/local/windowcast-viewer
cd /home/builder/local/windowcast-viewer
cp /source/packaging/alpine/APKBUILD .
. ./APKBUILD
cp "/source/windowcast-$pkgver.tar.gz" .
chown -R builder:builder /home/builder/local
su builder -c 'abuild-keygen -an && abuild checksum && abuild'
cp /home/builder/packages/local/"$(apk --print-arch)"/*.apk /out/
cp /home/builder/.abuild/*.rsa.pub /out/
cp fixture/windowcast-testhost /fixture/
cp APKBUILD /out/
