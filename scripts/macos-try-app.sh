#!/bin/bash
# Used on GitHub's Mac by macos-try.yml and by the Release workflow: takes
# the packed tabit, installs it the way a person does into a home folder of
# its own, opens it the way the Finder does, removes it again.
#   scripts/macos-try-app.sh dist/tabit-macos-arm64.tar.gz
if [ "$(uname)" != Darwin ] || [ "$GITHUB_ACTIONS" != true ]; then
    echo "only for GitHub's Mac" >&2
    exit 1
fi
set -u
dist=$(cd "$(dirname "$1")" && pwd) || exit 1
name=$(basename "$1" .tar.gz)
cd "$(dirname "$0")/.." || exit 1
out=$PWD/out
mkdir -p "$out"
# nothing to build with: the pack must hold all it needs
export PATH=/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin
unset CARGO_HOME RUSTUP_HOME
bad=0
check() { # words, then the command
    local what=$1
    shift
    if "$@" > /dev/null 2>&1; then echo "ok    $what"; else echo "FAIL  $what"; bad=1; fi
}
gone() { [ ! -e "$1" ]; }
# with no words it asks nothing and ends; dyld would kill it before that
loads() { DYLD_PRINT_LIBRARIES=1 perl -e 'alarm 3; exec @ARGV' "$1" 2>&1 | grep -q libgtk-3; }
unmarked() { ! xattr -r "$1" | grep -q quarantine; }
sum_fits() { (cd "$dist" && shasum -a 256 -c "$name.tar.gz.sha256"); }

echo "Gatekeeper: $(spctl --status 2>&1)"
echo "cargo: $(command -v cargo || echo none)"
check "the checksum fits" sum_fits

for way in curl browser; do
    echo "--- downloaded with: $way"
    export HOME=/tmp/a-$way
    mkdir -p "$HOME/Downloads"
    tar -C "$HOME/Downloads" -xzf "$dist/$name.tar.gz" || exit 1
    dir=$HOME/Downloads/$name
    app=$HOME/Applications/tabit.app
    if [ $way = browser ]; then
        # a browser marks what it saves, and the Finder marks what it unpacks
        xattr -r -w com.apple.quarantine "0083;676a0000;Safari;" "$dir"
        (cd "$dir" && bash install.sh) || bad=1
    else
        (cd "$dir" && ./install.sh) || bad=1
    fi
    check "the app is whole" codesign --verify --strict "$app"
    check "its Info.plist reads" plutil -lint "$app/Contents/Info.plist"
    check "it has a picture" test -s "$app/Contents/Resources/tabit.icns"
    check "no download mark is left on the app" unmarked "$app"
    check "no download mark is left on the commands" unmarked "$HOME/.local/bin"
    check "the command runs" "$HOME/.local/bin/tabit" --version
    check "the password window finds its libraries" loads "$HOME/.local/share/tabit/sudo_askpass"
    for f in .local/bin/tty_shim .local/bin/tabit-tabs .local/share/tabit/sudo_askpass \
        .local/share/tabit/grok_status_hook .local/share/tabit/chat.html .local/share/tabit/kb.js; do
        check "there is $f" test -s "$HOME/$f"
    done
    "$HOME/.local/bin/tabit" --version

    # the folder it came in may be deleted
    rm -rf "$HOME/Downloads"
    open --env HOME="$HOME" "$app" || bad=1
    sleep 10
    pid=$(pgrep -f "$app/Contents/MacOS/tabit" | head -1)
    check "the Finder's way opens it (pid $pid)" test -n "$pid"
    screencapture -x "$out/app-$way.png" || echo "no picture"
    [ -n "$pid" ] && kill "$pid"
    sleep 2

    mkdir -p "$HOME/.local/share/tabit/chats/keep"
    bash install-mac.sh --uninstall
    check "the app is gone" gone "$app"
    check "the command is gone" gone "$HOME/.local/bin/tabit"
    check "the pages are gone" gone "$HOME/.local/share/tabit/chat.html"
    check "the chats are kept" test -d "$HOME/.local/share/tabit/chats/keep"
done
[ $bad = 0 ] && echo "all ok"
exit $bad
