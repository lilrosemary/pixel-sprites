#!/usr/bin/env bash
# Build the pixel_sprites library for Android into the paths rust/pixel_sprites.gdextension
# expects (rust/target/<rust target>/<profile>/libpixel_sprites.so), which Godot
# packs into exported APKs:
#
#   build_android.sh [debug|release]...
#
# Default both: "Export With Debug" uses the debug build, release exports the
# release one. Rebuild after changing the Rust code, exporting doesn't.
#
# Needs (once): rustup target add aarch64-linux-android, cargo install
# cargo-ndk and ANDROID_NDK_HOME pointing at the NDK. ANDROID_ABIS (default
# arm64-v8a, the export preset's only architecture; space separated, e.g.
# "arm64-v8a x86_64" for an x86_64 emulator, then add the x86_64 target too)
# and ANDROID_API (default 24, the lowest Android Godot 4.7 supports) can be
# overridden.
set -euo pipefail

cd "$(dirname "$0")/rust"
# native libraries are stored uncompressed in APKs: without debug info the
# debug library is ~10 MB instead of ~240 MB (symbols stay for backtraces)
export CARGO_PROFILE_DEV_STRIP=debuginfo
profiles=("$@")
[ ${#profiles[@]} -eq 0 ] && profiles=(debug release)
targets=()
for abi in ${ANDROID_ABIS:-arm64-v8a}; do
    targets+=(-t "$abi")
done
for profile in "${profiles[@]}"; do
    case $profile in
        debug) cargo ndk "${targets[@]}" -P "${ANDROID_API:-24}" build ;;
        release) cargo ndk "${targets[@]}" -P "${ANDROID_API:-24}" build --release ;;
        *) echo "unknown profile $profile (debug or release)" >&2; exit 1 ;;
    esac
done
