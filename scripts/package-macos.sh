#!/bin/bash
# Pack what `cargo build --release` made on a Mac into dist/:
#   tabit-macos-arm64.dmg      to download: open it, drag tabit to Applications
#   tabit-macos-arm64.tar.gz   what tabit's own update takes, with its checksum
#                              in a file of its own
# SHA256SUMS is the Linux updater's: nothing here may touch it.
[ "$(uname)" = Darwin ] || { echo "run this one on a Mac" >&2; exit 1; }
set -eu
cd "$(dirname "$0")/.."

name=tabit-macos-arm64
rm -rf "dist/$name" "dist/$name.dmg" "dist/$name-dmg"
mkdir -p "dist/$name" "dist/$name-dmg"
install -m 755 install.sh install-mac.sh "dist/$name/"
cp LICENSE "dist/$name/"
bash scripts/mac-app.sh "dist/$name/tabit.app" --whole
cp -R "dist/$name/tabit.app" "dist/$name-dmg/"
ln -s /Applications "dist/$name-dmg/Applications"
# both at once: each takes some seconds. No "._" files with a Mac's extra
# attributes, and not the name of who packed it
COPYFILE_DISABLE=1 tar -C dist --uid 0 --gid 0 --uname root --gname wheel -czf "dist/$name.tar.gz" "$name" &
hdiutil create -quiet -volname tabit -fs HFS+ -format ULMO -srcfolder "dist/$name-dmg" "dist/$name.dmg"
wait $!
rm -rf "dist/$name-dmg"
(cd dist && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256" && cat "$name.tar.gz.sha256" && ls -l "$name.dmg")
