#!/bin/bash
# Make "tabit Desktop.app" at the path given, from what `cargo build
# --release` made on a Mac.
#   scripts/mac-desktop-app.sh "dist/tabit Desktop.app"
#
# macOS ties what the owner allows a program to its signature. With our own key
# ("tabit signing", in the keychain of the Mac that makes the releases) a new
# version keeps what was allowed. Without the key the signature is good for
# this one copy: fine to try things, not for a release.
set -eu
key=2CAD0E3A93C489E0DA3A3DEA60CCCC492E8D2B0D   # which key: public, it is in every copy
out=$1
cd "$(dirname "$0")/.."
case "$out" in /*) ;; *) out="$PWD/$out" ;; esac
bin=rust/target/release/tabit_desktop
version=$("$bin" --version)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

rm -rf "$out"
mkdir -p "$out/Contents/MacOS" "$out/Contents/Resources" "$work/tabit.iconset"
install -m 755 "$bin" "$out/Contents/MacOS/tabit_desktop"
for s in 16 32 128 256 512; do
    rsvg-convert -w $s -h $s tabit.svg -o "$work/tabit.iconset/icon_${s}x$s.png"
    rsvg-convert -w $((s * 2)) -h $((s * 2)) tabit.svg -o "$work/tabit.iconset/icon_${s}x$s@2x.png"
done
iconutil -c icns -o "$out/Contents/Resources/tabit.icns" "$work/tabit.iconset"
cat > "$out/Contents/Info.plist" << PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>tabit Desktop</string>
    <key>CFBundleIdentifier</key><string>io.github.chrisli826.tabit.desktop</string>
    <key>CFBundleExecutable</key><string>tabit_desktop</string>
    <key>CFBundleIconFile</key><string>tabit</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>15.0</string>
    <key>LSUIElement</key><true/>
</dict>
</plist>
PLIST
xattr -cr "$out"
if security find-certificate -a -Z -c "tabit signing" 2> /dev/null | grep -q "SHA-1 hash: $key"; then
    codesign --force --timestamp=none --sign "$key" "$out"
else
    codesign --force --sign - "$out"
    echo "tabit Desktop has no lasting signature: do not release this one" >&2
fi
