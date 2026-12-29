#!/bin/bash
# Install tabit on a Mac for the current user. install.sh starts this one.
#   ./install.sh              tabit.app in ~/Applications, and the tabit command
#   ./install.sh --uninstall  remove them (settings, chats and the planner stay)
# It needs an Apple Silicon Mac, macOS 15 and Homebrew (https://brew.sh),
# which it offers to install.
set -eu
cd "$(dirname "$0")"
[ "$(uname)" = Darwin ] || { echo "This one is for a Mac: run ./install.sh" >&2; exit 1; }

app="$HOME/Applications/tabit.app"
share="$HOME/.local/share/tabit"
bin="$HOME/.local/bin"
pages="chat.html remote.html settings.js kb.html kb.js tabit_chrome.toml grok_status_hook.py
    tabit.svg tabit-app.svg tabit-remote.svg tabit-remote-app.svg"

if [ "${1:-}" = "--uninstall" ]; then
    rm -rf "$app"
    rm -f "$bin/tabit" "$bin/tabit-tabs" "$bin/tty_shim"
    # the chats, the planner and the AI accounts are in this folder too
    if cd "$share" 2> /dev/null; then
        # shellcheck disable=SC2086
        rm -f $pages grok_status_hook sudo_askpass source-dir
        rm -rf ./agent-detection ./vendor
    fi
    echo "tabit removed; your chats and settings are still in $share and ~/.config/tabit"
    exit 0
fi

# before anything is installed: can tabit run here at all? The window parts
# are ready-made for Apple Silicon only
mac=$(sw_vers -productVersion)
if [ "$(sysctl -n hw.optional.arm64 2> /dev/null)" != 1 ] || [ "${mac%%.*}" -lt 15 ]; then
    echo "tabit needs a Mac with Apple Silicon (M1 or newer) and macOS 15 or newer." >&2
    echo "This one: $(sysctl -n machdep.cpu.brand_string), macOS $mac" >&2
    exit 1
fi

no_brew() {
    echo "tabit needs Homebrew: see https://brew.sh, then run this again" >&2
    exit 1
}
command -v brew > /dev/null || PATH="/opt/homebrew/bin:/usr/local/bin:$PATH"
if ! command -v brew > /dev/null; then
    [ -t 0 ] || no_brew # nobody to ask
    cat << 'WORDS'
tabit needs Homebrew, a free tool that installs programs on a Mac
(https://brew.sh), and this Mac does not have it. Homebrew's own installer
can put it here now:
  - it asks for your Mac password (nothing shows while you type)
  - it shows what it will do, then waits for the Return key
  - it may add Apple's Command Line Tools too, so it can take a while
WORDS
    printf 'Install Homebrew now? [Y/n] '
    read -r answer || answer=n
    case "$answer" in "" | [Yy]*) ;; *) no_brew ;; esac
    # a file, not a pipe: the installer has to ask, so it needs the keyboard
    get=$(mktemp)
    if curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh -o "$get"; then
        /bin/bash "$get" || true
    fi
    rm -f "$get"
    command -v brew > /dev/null || no_brew
    # brew asks again before it installs. Here the answer was given above, and
    # a new Homebrew has nothing of yours that this could change
    export HOMEBREW_NO_ASK=1
fi
need=
for p in gtk+3 vte3 adwaita-icon-theme librsvg tmux; do
    brew list --versions "$p" > /dev/null 2>&1 || need="$need $p"
done
if [ -n "$need" ]; then
    # shellcheck disable=SC2086
    brew install $need
fi

# the programs: beside this script (a release), or built here
from=.
if [ ! -d ./tabit.app ]; then
    from=rust/target/release
    if ! file $from/tabit 2> /dev/null | grep -q Mach-O; then
        command -v cargo > /dev/null || PATH="$HOME/.cargo/bin:$PATH"
        if ! command -v cargo > /dev/null; then
            echo "tabit has to be built here first: brew install rust, then run this again" >&2
            exit 1
        fi
        cargo build --release --manifest-path rust/Cargo.toml --workspace
    fi
fi
if [ $from = . ]; then
    # a browser marks what it saves, and a Mac does not start a marked
    # program that has no paid Apple signature: you ran this to install it
    xattr -d com.apple.quarantine tty_shim tabit-tabs grok_status_hook sudo_askpass 2> /dev/null || true
fi

mkdir -p "$bin" "$share" "$HOME/Applications"
work=$(mktemp -d)
# the old app waits here until all is in place: when a step fails, or this is
# stopped, it goes back. One left by a stop nobody could catch goes back first
old="$HOME/Applications/.tabit.app.old"
ok=
finish() {
    if [ -z "$ok" ] && [ -d "$old" ]; then
        rm -rf "$app"
        mv "$old" "$app"
    fi
    rm -rf "$work"
}
trap finish EXIT
if [ -d "$old" ]; then
    [ -d "$app" ] || mv "$old" "$app"
    rm -rf "$old"
fi
# it was signed when it was packed: what you allow tabit in macOS counts for
# that signature, so it must stay as it is
if [ $from = . ]; then
    cp -R tabit.app "$work/tabit.app"
else
    bash scripts/mac-app.sh "$work/tabit.app"
fi
xattr -cr "$work/tabit.app"
codesign --verify --strict "$work/tabit.app"
version=$(defaults read "$work/tabit.app/Contents/Info" CFBundleShortVersionString)

[ ! -d "$app" ] || mv "$app" "$old"
mv "$work/tabit.app" "$app"

ln -sf "$app/Contents/MacOS/tabit" "$bin/tabit"
install -m 755 "$from/tty_shim" "$from/tabit-tabs" "$bin/"
install -m 755 "$from/grok_status_hook" "$from/sudo_askpass" "$share/"
# shellcheck disable=SC2086
install -m 644 $pages "$share/"
rm -rf "$share/agent-detection" "$share/vendor"
cp -R agent-detection vendor "$share/"
pwd -P > "$share/source-dir"
ok=1
rm -rf "$old"

echo "tabit $version installed: open it from ~/Applications, or run ~/.local/bin/tabit"
