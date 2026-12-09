#!/bin/sh
# Makes rosh.app from the release build, so that rosh has its icon in the
# Dock and can be started from Finder, Spotlight and Launchpad.
#
#   cargo build --release && tools/bundle-macos.sh [DIRECTORY]
#
# The app is written to DIRECTORY (default: target/release).
#
# ROSH_SIGN_IDENTITY names the certificate to sign with, for an app to give
# to others ("Developer ID Application: NAME (TEAM)"). Without it the app
# gets an ad-hoc signature, which is enough on the Mac that built it.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-"$root/target/release"}
app="$out/rosh.app"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$root/target/release/rosh" "$app/Contents/MacOS/rosh"
cp "$root/assets/icon.icns" "$app/Contents/Resources/rosh.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>rosh</string>
  <key>CFBundleDisplayName</key><string>rosh</string>
  <key>CFBundleIdentifier</key><string>io.github.caffeineaddiction.rosh</string>
  <key>CFBundleExecutable</key><string>rosh</string>
  <key>CFBundleIconFile</key><string>rosh</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
if [ -n "${ROSH_SIGN_IDENTITY:-}" ]; then
    # Notarization wants the hardened runtime and a timestamp.
    codesign --force --options runtime --timestamp --sign "$ROSH_SIGN_IDENTITY" "$app"
else
    # An ad-hoc signature: Apple silicon runs nothing unsigned, and copying
    # the binary into the bundle leaves it without a valid one.
    codesign --force --sign - "$app" >/dev/null 2>&1 || echo "warning: codesign failed; the app may not start" >&2
fi
echo "$app"
