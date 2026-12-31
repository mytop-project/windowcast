#!/bin/sh
# Regression check for the packaged `windowcast-viewer` entry point.
#
#   packaging/linux/test_viewer.sh --static
#       Checks the packaging sources (needs only sh and grep).
#   packaging/linux/test_viewer.sh --installed [HOST:PORT]
#       Run on a machine where the .deb/.rpm (or the Alpine APK) is installed.
#       Checks /usr/bin/windowcast-viewer, `pacat`, the strict guest argument
#       handling and the legacy usage. With HOST:PORT, a host this user is
#       already paired with, it also checks guest JSON mode and that a
#       requested --audio is reported as a request. It never pairs.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    exit 1
}
ok() { printf 'ok: %s\n' "$*"; }

static_checks() {
    nfpm=$here/nfpm.yaml
    grep -q 'dst: /usr/bin/windowcast-viewer$' "$nfpm" || fail "nfpm.yaml does not install /usr/bin/windowcast-viewer"
    # pulseaudio-utils must be a hard dependency (before `recommends:`) for deb and rpm.
    for fmt in deb rpm; do
        deps=$(sed -n "/^  $fmt:/,/^    recommends:/p" "$nfpm")
        printf '%s\n' "$deps" | grep -q -- '- pulseaudio-utils$' || fail "$fmt does not depend on pulseaudio-utils"
    done
    grep -q '^depends=".*pulseaudio-utils' "$root/packaging/alpine/APKBUILD" || fail "APKBUILD does not depend on pulseaudio-utils"
    grep -q 'windowcast-viewer' "$here/build.sh" || fail "build.sh does not stage windowcast-viewer"
    for w in "$here/windowcast-viewer" "$root/packaging/alpine/windowcast-viewer"; do
        sh -n "$w" || fail "$w is not valid sh"
        grep -q -- '--guest-windows|--guest-window)' "$w" || fail "$w lacks the guest branch"
        # shellcheck disable=SC2016 # $1 and $2 are literal text to find in the wrapper, not expansions
        grep -q -- '--connect "\$1" --stream "\$2"' "$w" || fail "$w lacks the legacy launch"
    done
    ok "packaging sources: viewer entry point and pulseaudio-utils in deb, rpm and apk"
}

installed_checks() {
    addr=${1-}
    viewer=$(command -v windowcast-viewer) || fail "windowcast-viewer is not on PATH"
    command -v pacat >/dev/null || fail "pacat is not installed (pulseaudio-utils)"
    out=$(mktemp)
    trap 'rm -f -- "$out"' EXIT

    # Legacy launch keeps its own usage check.
    status=0
    "$viewer" >"$out" 2>&1 || status=$?
    [ "$status" = 2 ] || fail "no arguments: expected exit 2, got $status"
    status=0
    "$viewer" 127.0.0.1:1 >"$out" 2>&1 || status=$?
    [ "$status" = 2 ] || fail "one argument: expected exit 2, got $status"

    # Guest mode is strict and prints nothing on stdout when it refuses.
    for bad in "--guest-windows" "--guest-windows 127.0.0.1:1 extra" "--guest-window 127.0.0.1:1 id" \
        "--guest-window 127.0.0.1:1 id -1" "--guest-window 127.0.0.1:1 id 7 --root"; do
        status=0
        # shellcheck disable=SC2086
        "$viewer" $bad >"$out" 2>/dev/null || status=$?
        [ "$status" != 0 ] || fail "guest arguments accepted: $bad"
        [ ! -s "$out" ] || fail "guest refusal wrote to stdout: $bad"
    done
    ok "installed viewer: legacy usage and strict guest arguments"

    [ -n "$addr" ] || { printf 'skipped: guest JSON checks (no HOST:PORT given)\n'; return 0; }
    command -v jq >/dev/null || fail "jq is needed for the guest JSON checks"
    "$viewer" --guest-windows "$addr" >"$out" || fail "guest list failed (is this user paired with $addr?)"
    jq -e '.version == 1 and .audio == false and .input == false and (.windows | type == "array")' "$out" >/dev/null || fail "guest list is not the version 1 object"
    id=$(jq -er '.host_id | strings | select(length > 0)' "$out")
    win=$(jq -er '.windows[0].id | strings' "$out") || { printf 'skipped: no selectable window to request audio for\n'; return 0; }
    timeout 15 "$viewer" --guest-window "$addr" "$id" "$win" --audio >"$out" 2>/dev/null || true
    head -n 1 "$out" | jq -e '.capabilities.audio.requested == true and .capabilities.audio.state != "off"' >/dev/null || fail "--audio was not reported as requested"
    ok "installed viewer: guest JSON list and requested audio"
}

case ${1-} in
--static) static_checks ;;
--installed) shift; installed_checks "$@" ;;
*) fail "usage: test_viewer.sh --static | --installed [HOST:PORT]" ;;
esac
