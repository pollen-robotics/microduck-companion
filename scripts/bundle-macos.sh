#!/bin/sh
# Builds "Microduck.app" in target/: a menu-bar-only app (no Dock icon) that declares Bluetooth
# use, so macOS asks once and duckctl, which it runs, inherits the grant, and Local Network use,
# without which macOS refuses its connections to the robot's wifi address.
set -eu
cd "$(dirname "$0")/.."
cargo build --release
app=target/Microduck.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/duck-companion "$app/Contents/MacOS/"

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
# with every build, so each rebuild asks for both again; a real identity keeps them:
# CODESIGN_IDENTITY="Apple Development: …" ./scripts/bundle-macos.sh
codesign --force --deep -s "${CODESIGN_IDENTITY:--}" "$app"
echo "built $app — drag it to /Applications, or: open $app"
