#!/bin/sh
set -eu
export XDG_RUNTIME_DIR="$(mktemp -d)" WAYLAND_DISPLAY=wayland-test
addr=127.0.0.1:43871
app=windowcast.testpattern
weston --backend=headless-backend.so --socket="$WAYLAND_DISPLAY" --idle-time=0 >weston.log 2>&1 &
display=$!
/fixture/windowcast-testhost --listen "$addr" --carriers native >host.log 2>&1 &
host=$!
trap 'kill "$host" "$display" 2>/dev/null || true' EXIT
for i in $(seq 1 30); do
    pin=$(sed -n 's/^pairing PIN .*: //p' host.log)
    if [ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ] && [ -n "$pin" ]; then break; fi
    sleep 1
done
[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ] || { cat weston.log; exit 1; }
test -n "$pin"

show_frame() {
    "$@" >viewer.log 2>&1 &
    viewer=$!
    for i in $(seq 1 35); do
        if grep -E 'OpenH264 .*Some\(\([1-9][0-9]*, [1-9][0-9]*\)\)' viewer.log; then
            kill "$viewer"
            wait "$viewer" || true
            return 0
        fi
        kill -0 "$viewer" 2>/dev/null || break
        sleep 1
    done
    cat viewer.log
    exit 1
}
if windowcast-viewer --guest-windows "$addr"; then exit 1; fi
# Only the disposable fixture needs initial enrollment.
show_frame /usr/libexec/windowcast/windowcast-app --connect "$addr" --pin "$pin" --stream "$app"
echo 'Resuming via installed viewer'
show_frame windowcast-viewer "$addr" "$app"

windowcast-viewer --guest-windows "$addr" >guest.json
jq -e '.version == 1 and .audio == false and .input == false and
    (.windows | length == 1) and .windows[0].app_id == "windowcast.testpattern"' guest.json
identity=$(jq -er '.host_id | strings | select(length > 0)' guest.json)
window=$(jq -er '.windows[0].id | strings' guest.json)
if windowcast-viewer --guest-window "$addr" wrong "$window"; then exit 1; fi
if windowcast-viewer --guest-window "$addr" "$identity" 18446744073709551615; then exit 1; fi
if windowcast-viewer --guest-window "$addr" "$identity" "$window" --root; then exit 1; fi
# Nothing is requested unless the user says so.
show_frame windowcast-viewer --guest-window "$addr" "$identity" "$window"
grep '"capabilities"' viewer.log | head -n 1 |
    jq -e '.capabilities.input.state == "off" and .capabilities.audio.state == "off"'
# A request is reported as a request: the loopback fixture has no sound
# server, so sound must not be reported as granted.
show_frame windowcast-viewer --guest-window "$addr" "$identity" "$window" --input --audio
grep '"capabilities"' viewer.log | head -n 1 |
    jq -e '.capabilities.input.requested == true and .capabilities.audio.requested == true
        and .capabilities.audio.granted != true'
# Guest stdout is JSON lines only; diagnostics are on stderr.
windowcast-viewer --guest-window "$addr" "$identity" "$window" --input --audio \
    >guest-out.txt 2>guest-err.txt &
viewer=$!
sleep 12
kill "$viewer" 2>/dev/null || true
wait "$viewer" || true
test -s guest-out.txt
jq -e . guest-out.txt >/dev/null
grep -q '^streaming ' guest-err.txt
