#!/bin/sh
# Builds Freedom.app (ad-hoc signed). Then grant it Full Disk Access:
# System Settings > Privacy & Security > Full Disk Access > + > Freedom.app
set -e
cd "$(dirname "$0")"
cargo build --release
APP=target/Freedom.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"
cp target/release/freedom "$APP/Contents/MacOS/Freedom"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Freedom</string>
  <key>CFBundleDisplayName</key><string>Freedom</string>
  <key>CFBundleIdentifier</key><string>com.kevolution.freedom</string>
  <key>CFBundleExecutable</key><string>Freedom</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSAppleEventsUsageDescription</key><string>Freedom usa el Finder para mover archivos a la Papelera.</string>
</dict></plist>
PLIST
codesign --force --deep -s - "$APP"
echo "Listo: $APP"
