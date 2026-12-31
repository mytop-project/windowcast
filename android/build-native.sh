#!/bin/sh
# The Android library's native code, for arm64-v8a and x86_64, into the library's jniLibs folder: the shared
# library libonii_windowcast.so first (mytop-project/tracker#1035; every APK carries its own copy), then
# client-core and the host library, which link it. Needs cargo-ndk and ANDROID_NDK_HOME.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
jni=$root/android/windowcast/src/main/jniLibs
cargo ndk -t arm64-v8a -t x86_64 -P 26 -o "$jni" build --release -p onii-windowcast --lib
for abi in arm64-v8a x86_64; do
    ONII_WINDOWCAST_LIB_DIR="$jni/$abi" cargo ndk -t "$abi" -P 26 -o "$jni" \
        build --release -p windowcast-client-core -p windowcast-agent-android
done
