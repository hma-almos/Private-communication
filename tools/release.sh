#!/usr/bin/env bash
# Builds the release artefacts from locked dependencies and writes their
# SHA-256 sums to dist/SHA256SUMS, so anyone can rebuild and compare.
#
#   tools/release.sh           core library + Windows app
#   tools/release.sh android   also the Android APK (needs app/android/key.properties
#                              for a real signature; without it the APK is debug-signed
#                              and must not be published)
set -e
cd "$(dirname "$0")/.."
source tools/env.sh
# Paths of the build machine are kept out of the binary, and the Windows
# linker is told not to stamp the time of day into it.
# (CARGO_ENCODED_RUSTFLAGS, because the project path may contain spaces.)
W() { cygpath -w "$1" 2>/dev/null || echo "$1"; }
export CARGO_ENCODED_RUSTFLAGS="$(printf '%s\x1f%s\x1f%s\x1f%s' \
  "--remap-path-prefix=$(W "$ROOT")=." "--remap-path-prefix=$(W "$HOME")=~" "-C" "link-arg=/Brepro")"
(cd core && cargo build --release --locked)
if [ "$1" = "core" ]; then sha256sum core/target/release/dc_core.dll; exit 0; fi
# No --dart-define here: test switches are compiled out of a release build.
(cd app && flutter build windows --release)
mkdir -p dist && rm -rf dist/windows && cp -r app/build/windows/x64/runner/Release dist/windows
if [ "$1" = "android" ]; then
  unset CARGO_ENCODED_RUSTFLAGS   # /Brepro is a Windows linker option
  bash tools/build-android.sh
  (cd app && flutter build apk --release --target-platform android-arm64)
  cp app/build/app/outputs/flutter-apk/app-release.apk dist/direct-chat.apk
fi
(cd dist && find . -type f ! -name SHA256SUMS | sort | xargs sha256sum > SHA256SUMS)
echo "Artefacts and SHA256SUMS are in dist/"
