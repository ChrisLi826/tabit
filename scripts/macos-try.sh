#!/bin/bash
# Used by .github/workflows/macos-try.yml: opens tabit on GitHub's Mac with a
# home folder of its own and a stand-in for claude, uses it, takes pictures.
# Each check prints ok or FAIL.
#
# Never anywhere else: it types keys, and restarts the tabit that answers on
# this computer.
if [ "$(uname)" != Darwin ] || [ "$GITHUB_ACTIONS" != true ]; then
    echo "only for GitHub's Mac" >&2
    exit 1
fi
set -u
cd "$(dirname "$0")/.." || exit 1
export HOME=/tmp/h
bin=$PWD/rust/target/debug
out=$PWD/out
web=http://127.0.0.1:47810
mkdir -p "$HOME/.local/bin" "$HOME/.config/tabit" "$HOME/.local/share/tabit" "$out"
cp "$bin/tty_shim" "$HOME/.local/bin/"
cp chat.html remote.html settings.js kb.html kb.js "$HOME/.local/share/tabit/"
cp scripts/macos-try-ai.sh "$HOME/.local/bin/claude"
chmod 755 "$HOME/.local/bin/claude"
echo '{"remote_enabled": true, "remote_send": true}' > "$HOME/.config/tabit/settings.json"

bad=0
check() { # words, then the command
    local what=$1
    shift
    if "$@" > /dev/null 2>&1; then echo "ok    $what"; else echo "FAIL  $what"; bad=1; fi
}
key() { cat "$HOME/.config/tabit/remote-local-key"; }
get() { curl -s -m 10 -b "tabit_key=$(key)" "$web$1"; }
post() { curl -s -m 10 -b "tabit_key=$(key)" -H 'X-Tabit: 1' -H 'Content-Type: application/json' -X POST -d "$2" "$web$1"; }
page() { [ "$(curl -s -o /dev/null -w '%{http_code}' -b "tabit_key=$(key)" "$web$1")" = 200 ]; }
answers() { get /api/status | grep -q '"tabs"'; }
screen_has() { tmux -L tabit capture-pane -p -t "$1" | grep -q "$2"; }
gone() { ! kill -0 "$1"; }
shot() { screencapture -x "$out/$1.png" || echo "no picture"; }
press() { # what System Events should do
    osascript -e "tell application \"System Events\" to set frontmost of (first process whose unix id is $pid) to true" \
        -e 'delay 1' -e "tell application \"System Events\" to $1" || echo "no key sent"
    sleep 2
}

# as from the Finder: no language set
env -u LANG -u LC_ALL -u LC_CTYPE "$bin/tabit" > "$out/tabit.log" 2>&1 &
pid=$!
sleep 8
check "it runs" kill -0 "$pid"
check "its web address answers" answers
for p in /chat /kb /settings.js /kb.js; do
    check "page $p" page "$p"
done

echo "new AI tab: $(post /api/new '{"kind":"ai","cli":"claude","cwd":"~","name":"helper"}' | cut -c1-200)"
sleep 5
s=$(tmux -L tabit ls -F '#S' | head -1)
check "the AI tab is in tmux ($s)" test -n "$s"
check "through tty_shim" pgrep -f tty_shim
tmux -L tabit capture-pane -p -t "$s" | head -5
check "Chinese is whole there" screen_has "$s" 中文
shot ai-tab

# plain commands that end at once: what they said has to stay on the screen
new_id() { sed -E 's/.*"id":"([^"]+)".*/\1/'; }
empty=0
opened=0
for round in $(seq 10); do
    ids=
    for i in $(seq 20); do
        ids="$ids $(post /api/new '{"kind":"command","command":"printf \"the last words\\n\"","cwd":"~","name":"short"}' | new_id)"
    done
    sleep 2
    for i in $ids; do
        opened=$((opened + 1))
        get "/api/tabs/$i/screen" | grep -q "the last words" || empty=$((empty + 1))
    done
    [ "$round" = 1 ] && shot short-commands
    for i in $ids; do post "/api/tabs/$i/close" '{}' > /dev/null; done
done
echo "commands that end at once: $empty of $opened with an empty screen"
check "their words stay" test $empty = 0
sleep 1
osascript -e "tell application \"System Events\" to set frontmost of (first process whose unix id is $pid) to true"

press 'keystroke "touch ~/typed"'
press 'key code 36'
check "typed letters arrive" test -e "$HOME/typed"
press 'keystroke "t" using command down'
shot command-t
press 'key code 53'
press 'keystroke "," using command down'
shot settings
press 'key code 53'

echo "restart: $(post /api/admin/restart '{}' | cut -c1-200)"
sleep 10
check "it is back after a restart" answers
check "the AI tab lived on" tmux -L tabit has-session -t "=$s"
shot after-restart
ps -axo pid,ppid,stat,rss,command | grep -E "tabit|tty_shim|tmux" | grep -v grep | cut -c1-150

press 'keystroke "h" using command down'
hidden() { [ "$(osascript -e "tell application \"System Events\" to get visible of (first process whose unix id is $pid)")" = false ]; }
check "Command+H hides it" hidden
press 'keystroke "q" using command down'
sleep 3
check "Command+Q ends it" gone "$pid"
kill "$pid" 2> /dev/null
echo "--- what tabit said"
tail -40 "$out/tabit.log"
[ $bad = 0 ] && echo "all ok"
exit $bad
