#!/bin/bash
# Used on GitHub's Mac by macos-try.yml, as its last step: puts Homebrew out
# of the way, then installs the packed tabit as on a Mac that never had it.
#   scripts/macos-try-brew.sh dist/tabit-macos-arm64.tar.gz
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
bad=0
check() { # words, then the command
    local what=$1
    shift
    if "$@" > /dev/null 2>&1; then echo "ok    $what"; else echo "FAIL  $what"; bad=1; fi
}
lacks_ok() { ! "$@"; }

sudo mv /opt/homebrew /opt/homebrew-away || exit 1
sudo rm -f /etc/paths.d/homebrew
export PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME=/tmp/a-new
unset CARGO_HOME RUSTUP_HOME
mkdir -p "$HOME"
tar -C "$HOME" -xzf "$dist/$name.tar.gz" || exit 1
cd "$HOME/$name" || exit 1
app=$HOME/Applications/tabit.app
check "there is no brew" test -z "$(command -v brew)"
check "there is no tmux" test -z "$(command -v tmux)"

./install.sh < /dev/null || bad=1
check "the app is whole" codesign --verify --deep --strict "$app"
check "the command runs" "$HOME/.local/bin/tabit" --version
check "the window test" "$app/Contents/MacOS/tabit" --smoke-test-layout
check "its own tmux runs" "$app/Contents/Helpers/tmux" -V

echo "--- the disk image"
hdiutil attach -nobrowse -readonly "$dist/$name.dmg" || bad=1
check "it does not run from there" lacks_ok "/Volumes/tabit/tabit.app/Contents/MacOS/tabit" --settle
mkdir -p "$HOME/Drag"
cp -R /Volumes/tabit/tabit.app "$HOME/Drag/"
hdiutil detach /Volumes/tabit
rm -rf "$HOME/.local"
check "dragged, it puts its files in place" "$HOME/Drag/tabit.app/Contents/MacOS/tabit" --settle
check "the command is the dragged one" grep -q /Drag/ <(readlink "$HOME/.local/bin/tabit")

open --env HOME="$HOME" "$app" || bad=1
sleep 10
pid=$(pgrep -f "$app/Contents/MacOS/tabit" | head -1)
check "the Finder's way opens it (pid $pid)" test -n "$pid"
screencapture -x "$out/app-new.png" || echo "no picture"
[ -n "$pid" ] && kill "$pid"
[ $bad = 0 ] && echo "all ok"
exit $bad
