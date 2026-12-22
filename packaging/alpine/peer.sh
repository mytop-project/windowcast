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
# Only the disposable fixture needs initial enrollment.
show_frame /usr/libexec/windowcast/windowcast-app --connect "$addr" --pin "$pin" --stream "$app"
echo 'Resuming via installed viewer'
show_frame windowcast-viewer "$addr" "$app"
