#!/bin/zsh
# Build "oMLX Widget.app". Needs Apple's Command Line Tools (developers and CI
# only: users download the prebuilt app from GitHub Releases).
#
#   ./build.sh                                   -> dist/oMLX Widget.app
#   OMLX_WIDGET_APP=/path/X.app ./build.sh
#   DEVELOPER_ID="Developer ID Application: ..." ./build.sh
set -euo pipefail
cd "${0:A:h}"

APP="${OMLX_WIDGET_APP:-$PWD/dist/oMLX Widget.app}"
VERSION="$(<VERSION)"

# Without developer tools the compiler shims in /usr/bin only open a dialog.
xcode-select -p >/dev/null 2>&1 \
  || { print -u2 "BUILD FAILED: no Swift compiler (install Apple's Command Line Tools)"; exit 1; }

# Build beside the target so a failed build leaves an existing app alone.
mkdir -p "${APP:h}"
WORK="$(mktemp -d "${APP:h}/.build.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
NEW="$WORK/app"
mkdir -p "$NEW/Contents/MacOS" "$NEW/Contents/Resources"

cat > "$NEW/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>            <string>oMLX Widget</string>
  <key>CFBundleDisplayName</key>     <string>oMLX Widget</string>
  <key>CFBundleIdentifier</key>      <string>ai.omlx.widget</string>
  <key>CFBundleExecutable</key>      <string>OMLXWidget</string>
  <key>CFBundlePackageType</key>     <string>APPL</string>
  <key>CFBundleShortVersionString</key> <string>${VERSION}</string>
  <key>CFBundleVersion</key>         <string>${VERSION}</string>
  <key>CFBundleIconFile</key>        <string>AppIcon</string>
  <key>CFBundleIconName</key>        <string>AppIcon</string>
  <key>LSMinimumSystemVersion</key>  <string>14.0</string>
  <key>NSHighResolutionCapable</key> <true/>
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsLocalNetworking</key> <true/>
  </dict>
  <key>NSBonjourServices</key> <array><string>_omlx._tcp</string></array>
  <key>NSLocalNetworkUsageDescription</key>
  <string>Finds oMLX hosts on your network and connects to them.</string>
</dict>
</plist>
PLIST

echo "compiling…"
xcrun -sdk macosx swiftc -O -target arm64-apple-macos14.0 \
  -framework AppKit -framework WebKit \
  -o "$NEW/Contents/MacOS/OMLXWidget" \
  Sources/*.swift || { print -u2 "BUILD FAILED"; exit 1; }
[[ -x "$NEW/Contents/MacOS/OMLXWidget" ]] || { print -u2 "BUILD FAILED: no binary"; exit 1; }

cp -R Resources/. "$NEW/Contents/Resources/"
find "$NEW/Contents/Resources" \( -name .DS_Store -o -name __pycache__ \) -prune -exec rm -rf {} +
chmod 755 "$NEW/Contents/Resources/omlxctl" "$NEW/Contents/Resources/engine.sh"

if [[ -n "${DEVELOPER_ID:-}" ]]; then
  codesign --force --options runtime --timestamp -s "$DEVELOPER_ID" "$NEW"
else
  codesign --force -s - "$NEW"
fi

rm -rf "$APP"
mv "$NEW" "$APP"
echo "built: $APP  (version $VERSION)"
