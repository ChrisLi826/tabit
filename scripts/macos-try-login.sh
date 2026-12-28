#!/bin/bash
# Used by .github/workflows/macos-try.yml: the real Claude on GitHub's Mac,
# logged in to nothing. Does "Log in" in Settings reach the login page, and
# where does Claude keep a login there? Each check prints ok or FAIL.
#
# Never anywhere else: it writes a made-up login over the one in the home
# folder. The log is public: no link and no token is ever printed, only
# lengths and names.
if [ "$(uname)" != Darwin ] || [ "$GITHUB_ACTIONS" != true ]; then
    echo "only for GitHub's Mac" >&2
    exit 1
fi
set -u
cd "$(dirname "$0")/.." || exit 1
bin=$PWD/rust/target/debug
out=$PWD/out
web=http://127.0.0.1:47810
claude=$HOME/.local/bin/claude
mkdir -p "$HOME/.local/bin" "$HOME/.config/tabit" "$HOME/.local/share/tabit" "$out"
curl -fsSL https://claude.ai/install.sh -o "$TMPDIR/claude-install.sh" && bash "$TMPDIR/claude-install.sh" > "$out/claude-install.txt" 2>&1
"$claude" --version || exit 1
cp "$bin/tty_shim" "$HOME/.local/bin/"
cp chat.html remote.html settings.js kb.html kb.js "$HOME/.local/share/tabit/"
echo '{"remote_enabled": true, "remote_send": true}' > "$HOME/.config/tabit/settings.json"

bad=0
check() { # words, then the command
    local what=$1
    shift
    if "$@" > /dev/null 2>&1; then echo "ok    $what"; else echo "FAIL  $what"; bad=1; fi
}
key() { cat "$HOME/.config/tabit/remote-local-key"; }
get() { curl -s -m 40 -b "tabit_key=$(key)" "$web$1"; }
post() { curl -s -m 40 -b "tabit_key=$(key)" -H 'X-Tabit: 1' -H 'Content-Type: application/json' -X POST -d "$2" "$web$1"; }
# one value of what Settings is told; a link gives its place and length only
state() {
    get /api/admin/state | python3 -c '
import json, sys
from urllib.parse import urlsplit
d = json.load(sys.stdin)
a = [x for x in d["accounts"] if x["cli"] == "claude" and x["name"] == sys.argv[1]]
j = d["login"] or {}
u = j.get("url", "")
print("account", "logged-in" if a and a[0]["loggedIn"] else "not-logged-in", "| job", j.get("state"), "| link", urlsplit(u).netloc, len(u), "| says", j.get("msg"))
' "${1:-}"
}
logins() { pgrep -f 'auth login' | wc -l | tr -d ' '; }
started() { # waits for the link
    for _ in $(seq 30); do
        case "$(state)" in *"job waiting"*) return 0 ;; esac
        sleep 0.5
    done
    return 1
}
dead_login() { # a login of long ago, all made up, in folder $1
    mkdir -p "$1"
    echo '{"claudeAiOauth":{"accessToken":"made-up","refreshToken":"made-up","expiresAt":1000,"scopes":["user:inference","user:profile"],"subscriptionType":"max"}}' > "$1/.credentials.json"
}
# what Claude writes when it starts a login by itself: its length, not its words
alone() {
    python3 - "$claude" <<'PY_ALONE'
import os, pty, re, select, signal, struct, fcntl, termios, sys, time
pid, fd = pty.fork()
if pid == 0:
    os.environ["BROWSER"] = "true"
    os.execv(sys.argv[1], [sys.argv[1], "auth", "login"])
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 2000, 0, 0))
got, sizes, end = b"", [], time.time() + 10
while time.time() < end and b"Paste code" not in got:
    if select.select([fd], [], [], 0.3)[0]:
        try:
            d = os.read(fd, 4096)
        except OSError:
            break
        got += d
        sizes.append(len(d))
os.kill(pid, signal.SIGKILL)
os.waitpid(pid, 0)
links = re.findall(rb"https://[^\s\x07\x1b]+", got)
print("Claude alone: reads of", sizes, "| links of", [len(x) for x in links])
PY_ALONE
}
# the names in the Keychain that have Claude in them, and may `security`
# read one without a window that asks?
keychain() {
    security dump-keychain 2> /dev/null | grep '"svce"' | grep -i claude | sort | uniq -c
    security dump-keychain 2> /dev/null | sed -nE 's/.*"svce"<blob>="([^"]*[Cc]laude[^"]*)".*/\1/p' | sort -u | while read -r name; do
        python3 - "$name" <<'PY_KEY'
import json, subprocess, sys, time
t = time.time()
try:
    p = subprocess.run(["/usr/bin/security", "find-generic-password", "-s", sys.argv[1], "-w"], capture_output=True, timeout=10, stdin=subprocess.DEVNULL)
except subprocess.TimeoutExpired:
    print("  read", sys.argv[1], ": no answer in 10 s, so it asks somebody")
    raise SystemExit
try:
    d = json.loads(p.stdout)
    shape = {k: sorted(v) if isinstance(v, dict) else type(v).__name__ for k, v in d.items()}
except ValueError:
    shape = f"{len(p.stdout)} letters, not JSON"
print("  read", sys.argv[1], ": exit", p.returncode, f"{time.time() - t:.2f} s", shape)
PY_KEY
    done
}

echo "== Claude by itself"
"$claude" auth status | grep -E 'loggedIn|authMethod'
alone
echo "== the Keychain here"
security default-keychain
security show-keychain-info 2>&1 | sed 's/^/  /'

echo "== tabit, opened as the Finder does"
env -i HOME="$HOME" USER="$USER" LOGNAME="$USER" SHELL=/bin/zsh TMPDIR="$TMPDIR" PATH=/usr/bin:/bin:/usr/sbin:/sbin \
    "$bin/tabit" > "$out/tabit-login.log" 2>&1 &
pid=$!
sleep 8
check "it runs" kill -0 "$pid"
state
check "a fresh Mac is not logged in" eval 'state | grep -q "account not-logged-in"'
browsers() { ps -axo comm | grep -cE '/(Safari|Google Chrome|firefox)$'; }
before=$(browsers)
echo "Log in: $(post /api/admin/login-start '{"cli":"claude","name":""}')"
check "the login page's link comes" started
state
echo "browsers open: $before before, $(browsers) after"
screencapture -x "$out/login.png" || echo "no picture"
echo "a code that is wrong: $(post /api/admin/login-code '{"code":"not-a-code"}')"
sleep 4
state
echo "Log in, once more: $(post /api/admin/login-start '{"cli":"claude","name":""}')"
check "the link comes again" started
echo "logins that run now: $(logins)"

echo "== a login that is dead"
dead_login "$HOME/.claude"
"$claude" auth status | grep -E 'loggedIn|authMethod'
state
echo "Log in again: $(post /api/admin/login-start '{"cli":"claude","name":""}')"
check "the link comes for a dead login too" started
state
echo "its file now: $(wc -c < "$HOME/.claude/.credentials.json" 2> /dev/null || echo gone)"
keychain

echo "== an account of its own"
echo "Add: $(post /api/admin/account-add '{"cli":"claude","name":"work"}')"
check "the link comes" started
acct=$HOME/.local/share/tabit/claude-accounts/work
dead_login "$acct/config"
state work
echo "Log in again: $(post /api/admin/login-start '{"cli":"claude","name":"work"}')"
check "the link comes" started
state work
echo "its file now: $(wc -c < "$acct/config/.credentials.json" 2> /dev/null || echo gone)"
keychain

echo "== tabit ends"
kill "$pid"
sleep 4
echo "logins left: $(logins)"
check "no login is left behind" test "$(logins)" = 0
tail -20 "$out/tabit-login.log"
[ $bad = 0 ] && echo "all ok"
exit $bad
