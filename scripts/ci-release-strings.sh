#!/bin/sh
# CI: the debug-only switches leave no trace in a release build. The app's file vault (GOSSAMR_TEST_VAULT), mock switch
# (GOSSAMR_MOCK_SCRIPT) and app data folder (GOSSAMR_APP_DATA), and the harness's work root (HARNESS_WORK_HOME) and workflow wait (HARNESS_WORKFLOW_SETTLE_MS), are
# under cfg(debug_assertions). A debug build does hold the names. `strings -a`, because macOS grep does not match inside
# these binaries. The strings go to a file that must not be empty, so a missing binary or a failed `strings` fails the
# check instead of passing it.
set -eu
cd "$(dirname "$0")/.."
out="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"

absent() { # binary, name, what holds it
  if grep -q "$2" "$1"; then echo "the release build holds $3"; exit 1; fi
}

cargo build -p gossamr --release
strings -a target/release/gossamr > "$out/release-strings.txt"
test -s "$out/release-strings.txt"
grep -q 'gossamr' "$out/release-strings.txt"
absent "$out/release-strings.txt" GOSSAMR_TEST_VAULT "the test vault"
absent "$out/release-strings.txt" GOSSAMR_MOCK_SCRIPT "the mock switch"
absent "$out/release-strings.txt" GOSSAMR_APP_DATA "the app data switch"

cargo build -p harness --release
strings -a target/release/harness > "$out/harness-strings.txt"
test -s "$out/harness-strings.txt"
grep -q 'harness' "$out/harness-strings.txt"
absent "$out/harness-strings.txt" HARNESS_WORK_HOME "the harness's work-root switch"
absent "$out/harness-strings.txt" HARNESS_WORKFLOW_SETTLE_MS "the workflow host's wait switch"
