#!/bin/bash
# Used on GitHub's Mac by macos-try.yml, as its last step: puts Homebrew out
# of the way, then installs the packed tabit as on a Mac that never had it.
#   scripts/macos-try-brew.sh dist/tabit-macos-arm64.tar.gz
# That Mac asks for no password, so typing one is not tried here.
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
gone() { [ ! -e "$1" ]; }
lacks() { ! grep -q "$1" "$2"; }

sudo mv /opt/homebrew /opt/homebrew-away || exit 1
sudo rm -f /etc/paths.d/homebrew
export PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME=/tmp/a-new
# Homebrew's installer asks nothing when it sees these
unset CI CARGO_HOME RUSTUP_HOME
export NONINTERACTIVE=
mkdir -p "$HOME"
tar -C "$HOME" -xzf "$dist/$name.tar.gz" || exit 1
cd "$HOME/$name" || exit 1
app=$HOME/Applications/tabit.app
check "there is no brew" test -z "$(command -v brew)"

echo "--- nobody to ask"
./install.sh < /dev/null > "$out/brew-nobody.txt" 2>&1
check "it stops (rc $?)" grep -q "tabit needs Homebrew: see https://brew.sh" "$out/brew-nobody.txt"
check "it did not ask" lacks "Install Homebrew now" "$out/brew-nobody.txt"
check "nothing was installed" gone /opt/homebrew

cat > "$HOME/answer.exp" << 'EXPECT'
# expect answer.exp <what to answer>: gives install.sh a terminal
# seconds without a new line
set timeout 240
spawn ./install.sh
expect {
    -re {Install Homebrew now} { send "[lindex $argv 0]\r" }
    timeout { exit 98 }
    eof { exit 99 }
}
expect {
    -re {Press [^\n]*RETURN} { send "\r"; exp_continue }
    -re {\[y/n\]} { exit 96 }
    -re {\n} { exp_continue }
    timeout { exit 97 }
    eof
}
catch wait result
exit [lindex $result 3]
EXPECT

echo "--- the answer is no"
expect "$HOME/answer.exp" n > "$out/brew-no.txt" 2>&1
rc=$?
check "it stops with an error (rc $rc)" test $rc = 1
check "it says where to get it" grep -q "tabit needs Homebrew: see https://brew.sh" "$out/brew-no.txt"
check "nothing was installed" gone /opt/homebrew

echo "--- the answer is yes"
start=$(date +%s)
expect "$HOME/answer.exp" y > "$out/brew-yes.txt" 2>&1
rc=$?
echo "it took $(($(date +%s) - start)) seconds"
check "it ends well (rc $rc)" test $rc = 0
check "Homebrew's installer could ask" grep -q "Press .*RETURN" "$out/brew-yes.txt"
check "it did not run without questions" lacks "non-interactive mode" "$out/brew-yes.txt"
check "it asked no second time" lacks "\[y/n\]" "$out/brew-yes.txt"
check "brew is there" test -x /opt/homebrew/bin/brew
check "the app is whole" codesign --verify --strict "$app"
check "the command runs" "$HOME/.local/bin/tabit" --version
open --env HOME="$HOME" "$app" || bad=1
sleep 10
pid=$(pgrep -f "$app/Contents/MacOS/tabit" | head -1)
check "the Finder's way opens it (pid $pid)" test -n "$pid"
screencapture -x "$out/app-new.png" || echo "no picture"
[ -n "$pid" ] && kill "$pid"
tail -12 "$out/brew-yes.txt"
[ $bad = 0 ] && echo "all ok"
exit $bad
