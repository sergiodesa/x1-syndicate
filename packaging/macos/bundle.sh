#!/bin/sh
# Build "dist/X1 Syndicate.app" from a release binary: bundle.sh <binary> <version>
set -e
BIN="$1"; VERSION="$2"
APP="dist/X1 Syndicate.app"
rm -rf "$APP" && mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/X1 Syndicate"
sed "s/VERSION/$VERSION/g" packaging/macos/Info.plist > "$APP/Contents/Info.plist"
ICONSET="$(mktemp -d)/icon.iconset" && mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s assets/icon.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s*2)) $((s*2)) assets/icon.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/icon.icns"
codesign --force --deep --sign - "$APP"   # ad-hoc signature (not notarized)
echo "built $APP"
