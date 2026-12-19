#!/usr/bin/env bash
# End-to-end tests on the real Windows app.
#   tools/e2e.sh                                  chat, files, stickers (with a command-line peer)
#   tools/e2e.sh integration_test/call_test.dart  voice and video call (with a second copy of the app;
#                                                 build the release app first)
set -e
cd "$(dirname "$0")/.."
source tools/env.sh
(cd core && cargo build --release)
export DCHAT_DIR="$TMPDIR/dchat-e2e-$$"
export DCHAT_LOOPBACK=1
export DCHAT_CLI="$(pwd -W 2>/dev/null || pwd)/core/target/release/dchat.exe"
echo "data folder: $DCHAT_DIR"
# The call test starts a second copy of the app as the other side. Test
# switches do nothing in a release build, so that copy is built on purpose
# with DCHAT_TEST and kept apart from the real release in .cache/testpeer.
export DCHAT_APP="$ROOT/.cache/testpeer/direct_chat.exe"
if [[ "$1" == *call_test* || -n "$DCHAT_PEER" ]]; then
  (cd app && flutter build windows --release --dart-define=DCHAT_TEST=true >/dev/null)
  rm -rf "$ROOT/.cache/testpeer" && cp -r app/build/windows/x64/runner/Release "$ROOT/.cache/testpeer"
  (cd app && flutter build windows --release >/dev/null)   # put the real release back
fi
(cd app && flutter test "${1:-integration_test/chat_test.dart}" -d windows) && STATUS=0 || STATUS=$?
# Keep the data only when asked (DCHAT_KEEP=1), for looking at the app afterwards.
[ -n "$DCHAT_KEEP" ] || rm -rf "$ROOT/.cache/tmp"/dchat-e2e-*
exit $STATUS
