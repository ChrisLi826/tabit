#!/bin/bash
# Make tabit.app at the path given, from what `cargo build
# --release` made on a Mac.
#   scripts/mac-app.sh dist/tabit.app           it uses this Mac's Homebrew
#   scripts/mac-app.sh dist/tabit.app --whole   GTK, tmux and all else inside
#
# macOS ties what the owner allows a program to its signature. With our own key
# ("tabit signing", in the keychain of the Mac that makes the releases) a new
# version keeps what was allowed. Without the key the signature is good for
# this one copy: fine to try things (TABIT_TRY=1), not for a release.
set -eu
key=2CAD0E3A93C489E0DA3A3DEA60CCCC492E8D2B0D   # which key: public, it is in every copy
out=$1
whole=${2:-}
cd "$(dirname "$0")/.."
case "$out" in /*) ;; *) out="$PWD/$out" ;; esac
bin=rust/target/release/tabit
version=$("$bin" --version | sed -n 's/^tabit v\([0-9.]*\).*/\1/p')
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

rm -rf "$out"
mkdir -p "$out/Contents/MacOS" "$out/Contents/Helpers" "$out/Contents/Resources/share" "$work/tabit.iconset"
install -m 755 "$bin" "$out/Contents/MacOS/tabit"
# tabit puts these in the user's folders when it starts (mac_app.rs)
for p in tty_shim tabit-tabs grok_status_hook sudo_askpass; do
    install -m 755 "rust/target/release/$p" "$out/Contents/Helpers/$p"
done
cp chat.html remote.html settings.js kb.html kb.js tabit_chrome.toml grok_status_hook.py \
    tabit.svg tabit-app.svg tabit-remote.svg tabit-remote-app.svg "$out/Contents/Resources/share/"
cp -R agent-detection vendor "$out/Contents/Resources/share/"
cp LICENSE "$out/Contents/Resources/"
[ "$whole" != --whole ] || python3 scripts/mac-libs.py "$out"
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
    <key>CFBundleName</key><string>tabit</string>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleLocalizations</key><array><string>en</string><string>zh-Hant</string></array>
    <key>CFBundleIdentifier</key><string>io.github.chrisli826.tabit</string>
    <key>CFBundleExecutable</key><string>tabit</string>
    <key>CFBundleIconFile</key><string>tabit</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>15.0</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
xattr -cr "$out"
# the parts inside first. Only the app itself is what macOS remembers, so
# only it needs the key: each use of the key asks for the Mac's password
find "$out/Contents/Helpers" "$out/Contents/Frameworks" -type f -exec codesign --force --sign - {} + 2> /dev/null || true
if [ "${TABIT_TRY:-}" = 1 ]; then
    codesign --force --sign - "$out" 2> /dev/null
    echo "tabit.app has no lasting signature: only for a try" >&2
elif security find-certificate -a -Z -c "tabit signing" 2> /dev/null | grep -q "SHA-1 hash: $key"; then
    codesign --force --timestamp=none --sign "$key" "$out"
elif [ "$whole" = --whole ]; then
    echo "the key \"tabit signing\" is not on this Mac, so this pack would lose what people" >&2
    echo "allowed tabit in macOS. For a try: TABIT_TRY=1" >&2
    exit 1
else
    codesign --force --sign - "$out"
fi
codesign --verify --deep --strict "$out"
