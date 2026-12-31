#!/bin/sh
set -eu
cd /out
test "$(apk --print-arch)" = "$ARCH"
cp ./*.rsa.pub /etc/apk/keys/
apk add --no-cache ./*.apk
apk info -a windowcast-viewer > package.txt
apk info -R windowcast-viewer > depends.txt
apk info -L windowcast-viewer > files.txt
apk info -v > installed.txt
ldd /usr/libexec/windowcast/windowcast-app > ldd.txt 2>&1 || { cat ldd.txt; exit 1; }
grep -F "ld-musl-$ARCH.so.1" ldd.txt
if grep -E 'not found|Error (loading|relocating)' ldd.txt; then exit 1; fi
apk add --no-cache jq weston weston-backend-headless weston-shell-desktop
adduser -D viewer
su - viewer -c 'sh /source/packaging/alpine/peer.sh' > smoke.txt 2>&1 || { cat smoke.txt; exit 1; }
cat smoke.txt
apks=$(for a in ./*.apk; do basename "$a"; done | tr '\n' ' ')
printf 'source=%s\narch=%s\napk=%s\n' "$REV" "$ARCH" "$apks" > manifest.txt
sha256sum ./*.apk ./*.rsa.pub > SHA256SUMS
