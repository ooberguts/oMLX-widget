#!/bin/zsh
# Package a built app as the two release downloads.
#
#   ./package.sh ["path/to/oMLX Widget.app"]  -> dist/oMLX-Widget.zip and .dmg
set -euo pipefail
ROOT="${0:A:h}"
APP="${1:-$ROOT/dist/oMLX Widget.app}"
OUT="${OUT_DIR:-$ROOT/dist}"
[[ -d "$APP" ]] || { print -u2 "no app at $APP: run ./build.sh first"; exit 1; }

mkdir -p "$OUT"
rm -f "$OUT/oMLX-Widget.zip" "$OUT/oMLX-Widget.dmg"
ditto -c -k --keepParent "$APP" "$OUT/oMLX-Widget.zip"

STAGE="$(mktemp -d "${TMPDIR:-/tmp}/omlx-package.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT
ditto "$APP" "$STAGE/oMLX Widget.app"
ln -s /Applications "$STAGE/Applications"
hdiutil create -quiet -volname "oMLX Widget" -srcfolder "$STAGE" -format UDZO "$OUT/oMLX-Widget.dmg"
[[ -n "${DEVELOPER_ID:-}" ]] && codesign --force --timestamp -s "$DEVELOPER_ID" "$OUT/oMLX-Widget.dmg"

echo "packaged: $OUT/oMLX-Widget.zip and $OUT/oMLX-Widget.dmg"
