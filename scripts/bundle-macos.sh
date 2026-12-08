#!/bin/sh
# Builds "Microduck.app" in target/: a menu-bar-only app (no Dock icon) that declares Bluetooth
# use, so macOS asks once and duckctl, which it runs, inherits the grant, and Local Network use,
# without which macOS refuses its connections to the robot's wifi address.
set -eu
cd "$(dirname "$0")/.."

# The duckctl the app ships with: the build `uvx duckctl` runs, taken from its PyPI wheel. Pinned,
# so an app build always contains the same one; raise it to follow a robot release.
DUCKCTL_VERSION=0.24.0

cargo build --release
app=target/Microduck.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/duck-companion "$app/Contents/MacOS/"

# duckctl beside the app's binary, where the app looks first. Downloaded once per version and
# checked against the hash PyPI publishes for it.
case "$(uname -m)" in
  arm64) platform=macosx_11_0_arm64 ;;
  x86_64) platform=macosx_10_12_x86_64 ;;
  *) echo "no duckctl wheel for $(uname -m)" >&2; exit 1 ;;
esac
cache=target/duckctl-$DUCKCTL_VERSION-$platform
if [ ! -x "$cache/duckctl" ]; then
  rm -rf "$cache" && mkdir -p "$cache"
  meta=$(curl -fsSL "https://pypi.org/pypi/duckctl/$DUCKCTL_VERSION/json")
  read -r url sha <<EOF2
$(printf '%s' "$meta" | python3 -I -c "
import json, sys
for f in json.load(sys.stdin)['urls']:
    if f['filename'].endswith('-$platform.whl'):
        print(f['url'], f['digests']['sha256'])
")
EOF2
  [ -n "$url" ] || { echo "duckctl $DUCKCTL_VERSION has no $platform wheel on PyPI" >&2; exit 1; }
  curl -fsSL "$url" -o "$cache/duckctl.whl"
  echo "$sha  $cache/duckctl.whl" | shasum -a 256 -c - >/dev/null
  unzip -p "$cache/duckctl.whl" "duckctl-$DUCKCTL_VERSION.data/scripts/duckctl" > "$cache/duckctl"
  chmod +x "$cache/duckctl"
  rm "$cache/duckctl.whl"
fi
cp "$cache/duckctl" "$app/Contents/MacOS/duckctl"

# The app icon, from the sticker.
iconset=target/duck.iconset
rm -rf "$iconset" && mkdir -p "$iconset"
for s in 16 32 64 128 256 512; do
  sips -s format png -Z $s assets/duck-head-full.png --out "$iconset/icon_${s}x${s}.png" >/dev/null
  sips -s format png -Z $((s * 2)) assets/duck-head-full.png --out "$iconset/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/duck.icns" 2>/dev/null || true

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Microduck</string>
  <key>CFBundleIdentifier</key><string>com.pollen-robotics.microduck-companion</string>
  <key>CFBundleExecutable</key><string>duck-companion</string>
  <key>CFBundleIconFile</key><string>duck</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSUIElement</key><true/>
  <key>NSBluetoothAlwaysUsageDescription</key><string>Microduck talks to your robot over Bluetooth through duckctl.</string>
  <key>NSLocalNetworkUsageDescription</key><string>Microduck talks to your robot over your Wi-Fi when it can: much faster than Bluetooth.</string>
</dict>
</plist>
PLIST
# macOS keys the Bluetooth and Local Network permissions to the signature. An ad-hoc one changes
# with every build, so each rebuild asks for both again. So: CODESIGN_IDENTITY if set, else the
# identity scripts/create-signing-identity.sh makes, else ad hoc.
identity=${CODESIGN_IDENTITY:-}
if [ -z "$identity" ] && security find-identity -p codesigning 2>/dev/null | grep -q '"Microduck Local Signing"'; then
  identity="Microduck Local Signing"
fi
if [ -z "$identity" ]; then
  echo "note: signing ad hoc, so macOS will ask for Bluetooth and Local Network again." >&2
  echo "      ./scripts/create-signing-identity.sh once makes that stop." >&2
  identity=-
fi
codesign --force --deep -s "$identity" "$app"
echo "built $app with duckctl $("$app/Contents/MacOS/duckctl" --version | cut -d' ' -f2) — drag it to /Applications, or: open $app"
