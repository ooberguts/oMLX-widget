#!/bin/zsh
# Tests for click-to-connect and live speed: Sources/pairing.swift,
# Sources/live.swift and Resources/pair_relay.py.
# Everything stays on 127.0.0.1, on spare ports (never 47113).
#
#   zsh tests/pairing.test.sh
#
#   OMLX_PAIR_TEST_PORT=47901       first of three ports used
#   OMLX_PAIR_PYTHON=/path/python3  Python that runs the relay (default: python3)
set -u
setopt pipefail

REPO="${0:A:h:h}"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/omlx-pair-test.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
trap 'exit 130' INT TERM

PORT="${OMLX_PAIR_TEST_PORT:-47901}"
PY="${OMLX_PAIR_PYTHON:-$(command -v python3)}"
FAILED=0

"$PY" -I -B "$REPO/tests/pair_relay_test.py" "$REPO/Resources/pair_relay.py" "$PORT" || FAILED=1

cp "$REPO/tests/pairing_test.swift" "$TMP/main.swift"
xcrun -sdk macosx swiftc -o "$TMP/pairing-test" "$REPO/Sources/pairing.swift" "$REPO/Sources/live.swift" "$TMP/main.swift" \
  || { print -u2 "FAIL - the Swift tests did not compile"; exit 1; }
"$TMP/pairing-test" "$REPO" "$PY" $(( PORT + 1 )) || FAILED=1

exit $FAILED
