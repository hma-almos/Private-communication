# Sourced by the other scripts: keep caches and temporary data inside the
# project folder instead of the system drive.
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -W 2>/dev/null || pwd)"
mkdir -p "$ROOT/.cache/gradle" "$ROOT/.cache/tmp"
export GRADLE_USER_HOME="$ROOT/.cache/gradle"
export TMP="$ROOT/.cache/tmp" TEMP="$ROOT/.cache/tmp" TMPDIR="$ROOT/.cache/tmp"
