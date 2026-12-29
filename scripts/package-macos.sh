#!/bin/bash
# Pack what `cargo build --release` made on a Mac into
# dist/tabit-macos-arm64.tar.gz, with its checksum in a file of its own.
# SHA256SUMS is the Linux updater's: nothing here may touch it.
[ "$(uname)" = Darwin ] || { echo "run this one on a Mac" >&2; exit 1; }
set -eu
cd "$(dirname "$0")/.."

name=tabit-macos-arm64
rm -rf "dist/$name"
mkdir -p "dist/$name"
cp install.sh install-mac.sh chat.html remote.html settings.js kb.html kb.js \
    tabit_chrome.toml grok_status_hook.py tabit.svg tabit-app.svg \
    tabit-remote.svg tabit-remote-app.svg LICENSE "dist/$name/"
for p in tabit tty_shim tabit-tabs grok_status_hook sudo_askpass; do
    install -m 755 "rust/target/release/$p" "dist/$name/$p"
done
cp -R agent-detection vendor "dist/$name/"
bash scripts/mac-desktop-app.sh "dist/$name/tabit Desktop.app"
chmod 755 "dist/$name/install.sh" "dist/$name/install-mac.sh"
# no "._" files with a Mac's extra attributes
COPYFILE_DISABLE=1 tar -C dist -czf "dist/$name.tar.gz" "$name"
(cd dist && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256" && cat "$name.tar.gz.sha256")
