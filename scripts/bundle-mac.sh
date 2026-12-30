#!/usr/bin/env bash
set -euo pipefail

APP_NAME="p2p-oda"
BUNDLE_DIR="dist/${APP_NAME}.app"
BIN_PATH="target/release/${APP_NAME}"

if [ ! -f "$BIN_PATH" ]; then
  echo "Release binary bulunamadı, derleniyor..."
  cargo build --release --bin "$APP_NAME"
fi

rm -rf "$BUNDLE_DIR"
mkdir -p "$BUNDLE_DIR/Contents/MacOS"
mkdir -p "$BUNDLE_DIR/Contents/Resources"

cp "$BIN_PATH" "$BUNDLE_DIR/Contents/MacOS/$APP_NAME"
chmod +x "$BUNDLE_DIR/Contents/MacOS/$APP_NAME"

cat > "$BUNDLE_DIR/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>tr</string>
    <key>CFBundleExecutable</key>
    <string>p2p-oda</string>
    <key>CFBundleIdentifier</key>
    <string>com.huseyinosmanoglu.p2p-oda</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>p2p-oda</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>0.1.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSCameraUsageDescription</key>
    <string>p2p-oda görüşme sırasında kameranızı diğer katılımcılarla paylaşmak için kamera izni ister.</string>
    <key>NSMicrophoneUsageDescription</key>
    <string>p2p-oda görüşme sırasında sesinizi diğer katılımcılara iletmek için mikrofon izni ister.</string>
    <key>NSScreenCaptureUsageDescription</key>
    <string>p2p-oda ekran paylaşımı özelliği için ekran kaydı izni ister.</string>
    <key>NSLocalNetworkUsageDescription</key>
    <string>p2p-oda aynı Wi-Fi/LAN ağındaki katılımcıları sunucusuz keşfetmek için yerel ağ izni ister.</string>
</dict>
</plist>
PLIST

echo "macOS uygulaması hazır: $BUNDLE_DIR"
du -sh "$BUNDLE_DIR"
