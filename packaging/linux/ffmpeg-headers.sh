#!/bin/sh
# Fetches FFmpeg's headers for every release in pins.env, so one build of
# the Linux host takes whichever FFmpeg the computer has:
#
#   packaging/linux/ffmpeg-headers.sh DIR
#
# Leaves DIR/<tag>/libavcodec and DIR/<tag>/libavutil, and prints the
# directories joined by ':' for WINDOWCAST_FFMPEG_INCLUDES. Only headers are
# taken; nothing of FFmpeg is built or shipped. Needs git.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
# shellcheck disable=SC1091
. "$here/pins.env"

[ $# -eq 1 ] || { echo "usage: ffmpeg-headers.sh DIR" >&2; exit 2; }
mkdir -p "$1"
out=$(cd "$1" && pwd)
dirs=
for pin in $FFMPEG_HEADERS; do
    tag=${pin%%=*}
    commit=${pin#*=}
    dir=$out/$tag
    if [ ! -f "$dir/libavcodec/avcodec.h" ]; then
        rm -rf "$dir"
        git init -q "$dir"
        git -C "$dir" remote add origin https://github.com/FFmpeg/FFmpeg.git
        git -C "$dir" sparse-checkout set --no-cone '/libavcodec/*.h' '/libavutil/*.h' >/dev/null
        git -C "$dir" fetch -q --depth 1 --filter=blob:none origin "$commit"
        git -C "$dir" checkout -q FETCH_HEAD
        [ "$(git -C "$dir" rev-parse HEAD)" = "$commit" ] || { echo "ffmpeg-headers.sh: $tag is not $commit" >&2; exit 1; }
        # Written by FFmpeg's configure; the values for the little-endian
        # targets the packages are built for.
        printf '#define AV_HAVE_BIGENDIAN 0\n#define AV_HAVE_FAST_UNALIGNED 1\n' > "$dir/libavutil/avconfig.h"
    fi
    dirs=${dirs:+$dirs:}$dir
done
printf '%s\n' "$dirs"
