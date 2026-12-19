#!/usr/bin/env bash
# Builds the Rust core for Android and puts it where the Flutter app finds it.
# Needs: rustup targets (added below) and an Android NDK.
set -e
cd "$(dirname "$0")/.."
source tools/env.sh
SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$LOCALAPPDATA/Android/Sdk}}"
NDK="${ANDROID_NDK_HOME:-$(ls -d "$SDK"/ndk/* | sort | tail -1)}"
HOST=$(ls "$NDK/toolchains/llvm/prebuilt" | head -1)
BIN="$NDK/toolchains/llvm/prebuilt/$HOST/bin"
EXT=""; case "$HOST" in windows*) EXT=".cmd";; esac
API=24
build() { # rust target, clang prefix, jniLibs folder
  local T=$1 C=$2 ABI=$3 U=${1//-/_}
  rustup target add "$T" >/dev/null
  export "CC_$U=$BIN/$C$API-clang$EXT" "AR_$U=$BIN/llvm-ar" \
         "CARGO_TARGET_$(echo "$U" | tr a-z A-Z)_LINKER=$BIN/$C$API-clang$EXT"
  (cd core && cargo build --release --lib --target "$T")
  mkdir -p "app/android/app/src/main/jniLibs/$ABI"
  cp "core/target/$T/release/libdc_core.so" "app/android/app/src/main/jniLibs/$ABI/"
}
build aarch64-linux-android aarch64-linux-android arm64-v8a
build x86_64-linux-android x86_64-linux-android x86_64
echo "Android libraries are in app/android/app/src/main/jniLibs"
# Build the APK from this same shell so Gradle's cache stays in .cache/gradle.
if [ "$1" = "apk" ]; then (cd app && flutter build apk --debug --target-platform android-arm64,android-x64); fi
