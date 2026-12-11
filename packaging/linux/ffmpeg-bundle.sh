#!/bin/sh
# Builds the FFmpeg the packages carry for GPU encoding, for when the
# computer has none the host takes:
#
#   packaging/linux/ffmpeg-bundle.sh WORK OUT
#
# Builds in WORK and leaves in OUT libavcodec and libavutil (their versioned
# names, as the host loads them), FFmpeg's licence, and SOURCE naming the
# commits. Only the encoders the host uses are built (h264_nvenc,
# h264_vaapi, h264_amf), with no GPL or non-free parts; NVENC and AMF need
# only their headers here and the driver at run time, VA-API needs the
# system's libva. Needs git, a C compiler, make, pkg-config, libva-dev and,
# on x86_64, nasm.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
# shellcheck disable=SC1091
. "$here/pins.env"

[ $# -eq 2 ] || { echo "usage: ffmpeg-bundle.sh WORK OUT" >&2; exit 2; }
mkdir -p "$1" "$2"
work=$(cd "$1" && pwd)
out=$(cd "$2" && pwd)

# fetch URL PIN DIR [PATHS...]: the pinned commit of URL into DIR, only the
# given paths when there are any.
fetch() {
    url=$1 commit=${2#*=} dir=$3
    shift 3
    if [ "$(git -C "$dir" rev-parse HEAD 2>/dev/null)" = "$commit" ]; then
        return
    fi
    rm -rf "$dir"
    git init -q "$dir"
    git -C "$dir" remote add origin "$url"
    if [ $# -gt 0 ]; then
        git -C "$dir" sparse-checkout set --no-cone "$@" >/dev/null
    fi
    git -C "$dir" fetch -q --depth 1 --filter=blob:none origin "$commit"
    git -C "$dir" checkout -q FETCH_HEAD
    [ "$(git -C "$dir" rev-parse HEAD)" = "$commit" ] || { echo "ffmpeg-bundle.sh: $url is not at $commit" >&2; exit 1; }
}

fetch https://github.com/FFmpeg/FFmpeg.git "$FFMPEG_BUNDLE" "$work/ffmpeg"
fetch https://github.com/FFmpeg/nv-codec-headers.git "$NV_CODEC_HEADERS" "$work/nv-codec-headers"
fetch https://github.com/GPUOpen-LibrariesAndSDKs/AMF.git "$AMF_HEADERS" "$work/amf" '/amf/public/include/'

# The headers go into a prefix of their own, found through pkg-config and
# the include path.
deps=$work/deps
make -s -C "$work/nv-codec-headers" PREFIX="$deps" install
mkdir -p "$deps/include/AMF"
cp -R "$work/amf/amf/public/include/." "$deps/include/AMF/"

build=$work/build
mkdir -p "$build"
cd "$build"
PKG_CONFIG_PATH="$deps/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}" \
"$work/ffmpeg/configure" \
    --prefix="$work/prefix" \
    --enable-shared --disable-static \
    --disable-programs --disable-doc \
    --disable-avdevice --disable-avformat --disable-avfilter \
    --disable-swresample --disable-swscale --disable-postproc \
    --disable-everything \
    --disable-autodetect \
    --enable-ffnvcodec --enable-nvenc \
    --enable-vaapi \
    --enable-amf \
    --enable-encoder=h264_nvenc,h264_vaapi,h264_amf \
    --extra-cflags="-I$deps/include" \
    >configure.log || { tail -40 ffbuild/config.log >&2; exit 1; }
# libavcodec finds libavutil without a run path: the host loads libavutil
# from the same folder first, and the loader matches it by its soname.
make -s -j"$(nproc)" >build.log 2>&1 || { tail -40 build.log >&2; exit 1; }
make -s install >install.log 2>&1 || { tail -20 install.log >&2; exit 1; }

soname() {
    readelf -d "$1" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p'
}
codec=$(soname "$work/prefix/lib/libavcodec.so")
util=$(soname "$work/prefix/lib/libavutil.so")
# The soname, a real file: the host loads it by that name.
cp -L "$work/prefix/lib/$codec" "$out/$codec"
cp -L "$work/prefix/lib/$util" "$out/$util"
cp "$work/ffmpeg/COPYING.LGPLv2.1" "$out/COPYING.LGPLv2.1"
{
    echo "FFmpeg ${FFMPEG_BUNDLE%%=*}, built by windowcast's packaging/linux/ffmpeg-bundle.sh"
    echo "with only the h264_nvenc, h264_vaapi and h264_amf encoders, under the LGPL 2.1."
    echo "Source: https://github.com/FFmpeg/FFmpeg/tree/${FFMPEG_BUNDLE#*=}"
    echo "Headers: nv-codec-headers ${NV_CODEC_HEADERS%%=*} (${NV_CODEC_HEADERS#*=}), AMF ${AMF_HEADERS%%=*} (${AMF_HEADERS#*=})"
} > "$out/SOURCE"
ls "$out"
