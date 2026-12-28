#!/bin/sh
# Builds dist/Wisp.app: one universal binary for Intel and Apple Silicon.
# VERSION=1.2.3 overrides the version from Cargo.toml.
set -e
cd "$(dirname "$0")/.."
version=${VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)}
export MACOSX_DEPLOYMENT_TARGET=10.13
cargo build --release --locked --target x86_64-apple-darwin --target aarch64-apple-darwin
app=dist/Wisp.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create -output "$app/Contents/MacOS/wisp" \
  target/x86_64-apple-darwin/release/wisp target/aarch64-apple-darwin/release/wisp
cp assets/wisp.icns "$app/Contents/Resources/"
cat > "$app/Contents/Info.plist" <<P
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>app.wisp</string>
<key>CFBundleName</key><string>Wisp</string>
<key>CFBundleExecutable</key><string>wisp</string>
<key>CFBundleIconFile</key><string>wisp</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$version</string>
<key>LSMinimumSystemVersion</key><string>10.13</string>
<key>LSUIElement</key><true/>
<key>NSHighResolutionCapable</key><true/>
<key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict></plist>
P
codesign --force --sign - "$app"
(cd dist && ditto -c -k --keepParent Wisp.app Wisp-mac.zip)
du -sh "$app" dist/Wisp-mac.zip
