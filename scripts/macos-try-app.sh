#!/bin/bash
# Used by .github/workflows/macos-try.yml: installs tabit.app into a home
# folder of its own, opens it the way the Finder does, removes it again.
if [ "$(uname)" != Darwin ] || [ "$GITHUB_ACTIONS" != true ]; then
    echo "only for GitHub's Mac" >&2
    exit 1
fi
set -u
cd "$(dirname "$0")/.." || exit 1
out=$PWD/out
mkdir -p "$out" /tmp/a
# the toolchain lives in the real home
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME=/tmp/a
app=$HOME/Applications/tabit.app
bad=0
check() { # words, then the command
    local what=$1
    shift
    if "$@" > /dev/null 2>&1; then echo "ok    $what"; else echo "FAIL  $what"; bad=1; fi
}
gone() { [ ! -e "$1" ]; }

./install.sh || exit 1
check "the app is whole" codesign --verify --strict "$app"
check "its Info.plist reads" plutil -lint "$app/Contents/Info.plist"
check "it has a picture" test -s "$app/Contents/Resources/tabit.icns"
"$HOME/.local/bin/tabit" --version

open --env HOME="$HOME" "$app"
sleep 10
pid=$(pgrep -f "$app/Contents/MacOS/tabit" | head -1)
check "the Finder's way opens it (pid $pid)" test -n "$pid"
screencapture -x "$out/app.png" || echo "no picture"
osascript -e 'tell application "System Events" to get name of every process whose background only is false'
[ -n "$pid" ] && kill "$pid"
sleep 2

mkdir -p "$HOME/.local/share/tabit/chats/keep"
./install.sh --uninstall
check "the app is gone" gone "$app"
check "the command is gone" gone "$HOME/.local/bin/tabit"
check "the pages are gone" gone "$HOME/.local/share/tabit/chat.html"
check "the chats are kept" test -d "$HOME/.local/share/tabit/chats/keep"
[ $bad = 0 ] && echo "all ok"
exit $bad
