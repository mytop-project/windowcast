#!/bin/sh
# Builds libonii-windowcast and lays it out where Windowcast's own crates link and run against it
# (mytop-project/tracker#1035, step 3). Prints the folder; point ONII_WINDOWCAST_LIB_DIR at it before
# building anything that uses onii-windowcast-rs.
#
#   sh abi/stage-lib.sh [debug|release]
#
# The folder is target/onii-lib, inside cargo's target directory, so cargo also puts it on the library
# search path when it runs tests and programs. It holds the library under its link name and under the
# name programs record (its soname on Linux, its install name on macOS).
set -eu
profile=${1:-debug}
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
case $profile in
release) cargo build --release -p onii-windowcast --lib >&2 ;;
debug) cargo build -p onii-windowcast --lib >&2 ;;
*)
    echo "stage-lib.sh: debug or release, not $profile" >&2
    exit 2
    ;;
esac
target=${CARGO_TARGET_DIR:-$root/target}
out=$target/onii-lib
mkdir -p "$out"
version=$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p}' Cargo.toml | head -n1)
case $version in 0.*) abi=0.$(echo "$version" | cut -d. -f2) ;; *) abi=${version%%.*} ;; esac
case $(uname -s) in
Darwin)
    # rustc names the library @rpath/libonii_windowcast.dylib; the binding links -lonii-windowcast.
    cp "$target/$profile/libonii_windowcast.dylib" "$out/libonii_windowcast.dylib"
    ln -sf libonii_windowcast.dylib "$out/libonii-windowcast.dylib"
    ;;
*)
    cp "$target/$profile/libonii_windowcast.so" "$out/libonii-windowcast.so.$abi"
    ln -sf "libonii-windowcast.so.$abi" "$out/libonii-windowcast.so"
    ;;
esac
echo "$out"
