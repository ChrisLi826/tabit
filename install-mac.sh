#!/bin/bash
# Install tabit on a Mac for the current user. install.sh starts this one,
# and so does tabit's own update.
#   ./install.sh              put tabit.app in place, and the tabit command
#   ./install.sh --uninstall  remove them (settings, chats and the planner stay)
# The app holds all it needs. Without this script: drag it to Applications.
set -eu
cd "$(dirname "$0")"
[ "$(uname)" = Darwin ] || { echo "This one is for a Mac: run ./install.sh" >&2; exit 1; }

share="$HOME/.local/share/tabit"
bin="$HOME/.local/bin"
# the tabit in use, wherever it was dragged to; else a new one
app=$(readlink "$bin/tabit" 2> /dev/null || true)
app=${app%/Contents/MacOS/tabit}
case "$app" in */tabit.app) [ -d "$app" ] || app= ;; *) app= ;; esac
[ -n "$app" ] || app="$HOME/Applications/tabit.app"

if [ "${1:-}" = "--uninstall" ]; then
    rm -rf "$app"
    rm -f "$bin/tabit" "$bin/tabit-tabs" "$bin/tty_shim"
    # the chats, the planner and the AI accounts are in this folder too
    if cd "$share" 2> /dev/null; then
        rm -f chat.html remote.html settings.js kb.html kb.js tabit_chrome.toml \
            tabit.svg tabit-app.svg tabit-remote.svg tabit-remote-app.svg \
            grok_status_hook.py grok_status_hook sudo_askpass source-dir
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
folder=$(dirname "$app")
mkdir -p "$folder"
if [ ! -w "$folder" ]; then
    echo "This user may not change $folder: update tabit from an administrator's account," >&2
    echo "or drag tabit.app to $HOME/Applications and open it there." >&2
    exit 1
fi

work=$(mktemp -d)
# the old app waits here until all is in place: when a step fails, or this is
# stopped, it goes back. One left by a stop nobody could catch goes back first
old="$folder/.tabit.app.old"
new="$folder/.tabit.app.new"
ok=
finish() {
    if [ -z "$ok" ] && [ -d "$old" ]; then
        rm -rf "$app"
        mv "$old" "$app"
    fi
    rm -rf "$work" "$new"
}
trap finish EXIT
if [ -d "$old" ]; then
    [ -d "$app" ] || mv "$old" "$app"
    rm -rf "$old"
fi

# the app: beside this script (a release), or built here
if [ -d ./tabit.app ]; then
    from=./tabit.app
else
    command -v brew > /dev/null || PATH="/opt/homebrew/bin:$PATH"
    command -v cargo > /dev/null || PATH="$HOME/.cargo/bin:$PATH"
    if ! command -v cargo > /dev/null || ! command -v brew > /dev/null; then
        echo "tabit has to be built here first, with Homebrew (https://brew.sh) and Rust:" >&2
        echo "brew install rust gtk+3 vte3 adwaita-icon-theme librsvg tmux" >&2
        exit 1
    fi
    cargo build --release --manifest-path rust/Cargo.toml --workspace
    from="$work/tabit.app"
    bash scripts/mac-app.sh "$from"
fi
# beside its place first, so that the change itself is one step. It was signed
# when it was packed: what you allow tabit in macOS counts for that signature
rm -rf "$new"
cp -R "$from" "$new"
# a browser marks what it saves, and a Mac does not start a marked program
# that has no paid Apple signature: you ran this to install it
xattr -cr "$new"
codesign --verify --deep --strict "$new"
version=$(defaults read "$new/Contents/Info" CFBundleShortVersionString)

[ ! -d "$app" ] || mv "$app" "$old"
mv "$new" "$app"
# the commands and the page files: the app has them, and puts them in place
"$app/Contents/MacOS/tabit" --settle
[ -d "$PWD/scripts" ] && pwd -P > "$share/source-dir"
ok=1
rm -rf "$old"

echo "tabit $version installed: open it from $folder, or run ~/.local/bin/tabit"
