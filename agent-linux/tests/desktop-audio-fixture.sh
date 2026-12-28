#!/usr/bin/env bash
# The native virtual-sink test; no hardware modules, no existing sound server.
set -euo pipefail
scratch=$(mktemp -d /tmp/windowcast-test-pulse.XXXXXX)
pulse_pid=
cleanup() {
    if [[ -n "$pulse_pid" ]]; then kill "$pulse_pid" 2>/dev/null || true; wait "$pulse_pid" 2>/dev/null || true; fi
    rm -rf -- "$scratch"
}
trap cleanup EXIT
export PULSE_SERVER="unix:$scratch/native.sock" WINDOWCAST_TEST_PULSE_NULL=1
# Run as the ordinary user on CI. The root mode is only for an explicitly
# isolated disposable test container, never a host system daemon.
if [[ $(id -u) == 0 ]]; then
    [[ ${WINDOWCAST_TEST_CONTAINER:-} == 1 ]] || { echo 'Root requires an isolated test container'; exit 1; }
    chown pulse:pulse "$scratch"
    chmod 0755 "$scratch"
    mode=(--system)
else
    export XDG_RUNTIME_DIR="$scratch" PULSE_RUNTIME_PATH="$scratch"
    mode=()
fi
pulseaudio "${mode[@]}" --daemonize=no --disallow-exit --disallow-module-loading \
    --exit-idle-time=-1 --disable-shm=1 --log-target=stderr -n \
    -L "module-native-protocol-unix socket=$scratch/native.sock auth-anonymous=1" \
    -L 'module-null-sink sink_name=wc_playback' \
    -L 'module-null-sink sink_name=wc_decoy' &
pulse_pid=$!
for _ in $(seq 1 100); do
    if pactl info >/dev/null 2>&1; then break; fi
    kill -0 "$pulse_pid"
    sleep 0.05
done
pactl set-default-sink wc_playback
pactl set-default-source wc_decoy.monitor
pactl info | grep -E 'Default Sink|Default Source'
cargo test --locked -p windowcast-host -p windowcast-agent-linux --lib \
    desktop_audio_tests::desktop_monitor_captures_only_selected_playback_and_stops_on_route_change -- --ignored --nocapture
