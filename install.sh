#!/bin/sh
# Install tabit for the current user (Ubuntu/Debian).
#   ./install.sh              the native (Rust) tabit. A plain git checkout
#                             has no binaries: they are downloaded from the
#                             GitHub release of the version in rust/Cargo.toml
#                             (checked against its SHA256SUMS), or built with
#                             cargo when the download fails.
#   ./install.sh --python     the Python tabit (tabit.py), on purpose
#   ./install.sh --uninstall  remove tabit
set -e
cd "$(dirname "$0")"
[ "$(uname)" = Darwin ] && exec bash ./install-mac.sh "$@"

if [ "$1" = "--uninstall" ]; then
    rm -f "$HOME/.local/bin/tabit" "$HOME/.local/bin/tabit.bin" \
          "$HOME/.local/share/applications/tabit.desktop" \
          "$HOME/.local/share/icons/hicolor/scalable/apps/tabit.svg" \
          "$HOME/.config/autostart/tabit.desktop" \
          "$HOME/.config/autostart/tabit-login.desktop"
    rm -rf "$HOME/.local/share/tabit"
    echo "tabit removed"
    exit 0
fi

PYTHON_TABIT=0
if [ "$1" = "--python" ]; then
    PYTHON_TABIT=1
fi

# Prefer sudo -A when SUDO_ASKPASS is set (GUI password from tabit update).
if [ -n "${SUDO_ASKPASS:-}" ]; then
    SUDO="sudo -A"
else
    SUDO="sudo"
fi

# Non-interactive apt (no more config prompts during GUI update).
export DEBIAN_FRONTEND=noninteractive

is_elf() {
    [ -x "$1" ] || return 1
    if command -v file >/dev/null 2>&1; then
        file "$1" 2>/dev/null | grep -q "ELF"
    else
        [ "$(dd if="$1" bs=4 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')" = "7f454c46" ]
    fi
}

# fetch URL FILE: curl, else wget
fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --proto '=https' -o "$2" "$1"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$2" "$1"
    else
        echo "Neither curl nor wget is installed" >&2
        return 1
    fi
}

# Download the release binaries of the version in rust/Cargo.toml into
# $DL_DIR/pkg, checked against the release's SHA256SUMS.
download_native() {
    case "$(uname -m)" in
        x86_64|amd64) ;;
        *) echo "No prebuilt tabit for $(uname -m)" >&2; return 1 ;;
    esac
    ver="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\(.*\)"$/\1/p' rust/Cargo.toml 2>/dev/null | head -n 1)"
    if [ -z "$ver" ]; then
        echo "No version found in rust/Cargo.toml" >&2
        return 1
    fi
    url="https://github.com/ChrisLi826/tabit/releases/download/v$ver"
    DL_DIR="$(mktemp -d)" || return 1
    echo "Downloading tabit v$ver from $url ..."
    fetch "$url/tabit-linux-x86_64.tar.gz" "$DL_DIR/tabit-linux-x86_64.tar.gz" || return 1
    fetch "$url/SHA256SUMS" "$DL_DIR/SHA256SUMS" || return 1
    (cd "$DL_DIR" && grep ' [ *]\{0,1\}tabit-linux-x86_64\.tar\.gz$' SHA256SUMS | sha256sum -c -) || return 1
    mkdir "$DL_DIR/pkg" || return 1
    tar -xzf "$DL_DIR/tabit-linux-x86_64.tar.gz" --strip-components=1 --no-same-owner \
        -C "$DL_DIR/pkg" || return 1
    is_elf "$DL_DIR/pkg/tabit"
}

# Where the native binaries come from (empty: none, Python tabit only)
NATIVE_DIR=""
DL_DIR=""
trap 'rm -rf "$DL_DIR"' EXIT
if is_elf "./tabit"; then
    NATIVE_DIR=.
elif [ -x "./rust/target/release/tabit" ]; then
    NATIVE_DIR=./rust/target/release
elif [ "$PYTHON_TABIT" = "1" ]; then
    :
elif download_native; then
    NATIVE_DIR="$DL_DIR/pkg"
elif command -v cargo >/dev/null 2>&1 \
    && echo "Download failed; building tabit with cargo ..." \
    && cargo build --release --manifest-path rust/Cargo.toml \
    && [ -x "./rust/target/release/tabit" ]; then
    NATIVE_DIR=./rust/target/release
else
    echo "tabit: could not get the native tabit: there is no binary here, the release" >&2
    echo "download failed (see above), and it could not be built with cargo." >&2
    echo "Fix one of:" >&2
    echo "  - install Rust (https://rustup.rs) and libgtk-3-dev libvte-2.91-dev, then run ./install.sh again" >&2
    echo "  - download tabit-linux-x86_64.tar.gz from https://github.com/ChrisLi826/tabit/releases," >&2
    echo "    unpack it and run its install.sh" >&2
    echo "  - or install the Python tabit on purpose: ./install.sh --python" >&2
    exit 1
fi

HAS_NATIVE_GUI=0
if [ -n "$NATIVE_DIR" ] && [ "$PYTHON_TABIT" = "0" ]; then
    HAS_NATIVE_GUI=1
fi

if [ "$HAS_NATIVE_GUI" = "1" ]; then
    GTK_PKG=libgtk-3-0
    if ! dpkg -s libgtk-3-0 >/dev/null 2>&1 && dpkg -s libgtk-3-0t64 >/dev/null 2>&1; then
        GTK_PKG=libgtk-3-0t64
    fi
    if ! dpkg -s "$GTK_PKG" libvte-2.91-0 picocom screen >/dev/null 2>&1; then
        $SUDO apt-get install -y "$GTK_PKG" libvte-2.91-0 picocom screen
        $SUDO apt-get install -y libgtksourceview-4-0 libnotify4 >/dev/null 2>&1 || true
        $SUDO apt-get install -y libwebkit2gtk-4.1-0 \
            || $SUDO apt-get install -y libwebkit2gtk-4.0-37 \
            || echo "WebKit2 not found; note Markdown preview will be disabled"
    fi
elif ! dpkg -s python3-gi gir1.2-gtk-3.0 gir1.2-vte-2.91 \
    gir1.2-gtksource-4 gir1.2-notify-0.7 python3-markdown python3-yaml \
    picocom screen >/dev/null 2>&1; then
    $SUDO apt-get install -y python3-gi gir1.2-gtk-3.0 gir1.2-vte-2.91 \
        gir1.2-gtksource-4 gir1.2-notify-0.7 python3-markdown python3-yaml \
        picocom screen
    # WebKit for the note Markdown preview: 4.0 on older Ubuntu, 4.1 on 24.04+.
    # Optional - if neither is available the app just runs without the preview.
    $SUDO apt-get install -y gir1.2-webkit2-4.0 \
        || $SUDO apt-get install -y gir1.2-webkit2-4.1 \
        || echo "WebKit not found; note Markdown preview will be disabled"
fi

mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications" \
         "$HOME/.local/share/icons/hicolor/scalable/apps" \
         "$HOME/.local/share/tabit"
# The native tabit replaces a Python one: keep that script for a rollback
FROM_PYTHON=0
if [ "$HAS_NATIVE_GUI" = "1" ] && [ -f "$HOME/.local/bin/tabit" ] \
    && head -n 1 "$HOME/.local/bin/tabit" 2>/dev/null | grep -q "^#!.*python"; then
    FROM_PYTHON=1
    cp -p "$HOME/.local/bin/tabit" "$HOME/.local/bin/tabit.python-bak"
    echo "Old Python tabit kept. Roll back: quit tabit, then run: cp -p ~/.local/bin/tabit.python-bak ~/.local/bin/tabit"
fi
if [ "$HAS_NATIVE_GUI" = "1" ] && [ "$FROM_PYTHON" = "1" ]; then
    # The Python tabit that runs this update restarts itself with
    # "python3 ~/.local/bin/tabit": leave a starter there that works both as
    # sh and as Python, and runs the binary beside it. The next update (from
    # the native tabit) puts the binary itself in its place.
    install -m 755 "$NATIVE_DIR/tabit" "$HOME/.local/bin/tabit.bin"
    cat > "$HOME/.local/bin/tabit.new" <<'STARTER'
#!/bin/sh
# tabit starter, left by the update from the Python tabit (see install.sh)
''''exec "$(dirname "$0")/tabit.bin" "$@" # '''
import os, sys
real = os.path.join(os.path.dirname(os.path.abspath(__file__)), "tabit.bin")
os.execv(real, [real] + sys.argv[1:])
STARTER
    chmod 755 "$HOME/.local/bin/tabit.new"
    mv -f "$HOME/.local/bin/tabit.new" "$HOME/.local/bin/tabit"
elif [ "$HAS_NATIVE_GUI" = "1" ]; then
    install -m 755 "$NATIVE_DIR/tabit" "$HOME/.local/bin/tabit"
    rm -f "$HOME/.local/bin/tabit.bin"
else
    install -m 755 tabit.py "$HOME/.local/bin/tabit"
fi
if [ -n "$NATIVE_DIR" ] && [ -x "$NATIVE_DIR/tty_shim" ]; then
    install -m 755 "$NATIVE_DIR/tty_shim" "$HOME/.local/bin/tty_shim"
elif [ -x "./rust/tty_shim/target/release/tty_shim" ]; then
    install -m 755 "./rust/tty_shim/target/release/tty_shim" "$HOME/.local/bin/tty_shim"
fi
install -m 755 tty_shim.py "$HOME/.local/bin/tty_shim.py"
install -m 644 tabit.svg "$HOME/.local/share/icons/hicolor/scalable/apps/tabit.svg"
# agent status: pure detector + herdr manifests (no herdr binary)
install -m 644 agent_detect.py "$HOME/.local/share/tabit/agent_detect.py"
install -m 644 agent_status.py "$HOME/.local/share/tabit/agent_status.py"
install -m 644 grok_status_hook.py "$HOME/.local/share/tabit/grok_status_hook.py"
if [ -n "$NATIVE_DIR" ] && [ -x "$NATIVE_DIR/grok_status_hook" ]; then
    install -m 755 "$NATIVE_DIR/grok_status_hook" "$HOME/.local/share/tabit/grok_status_hook"
fi
install -m 644 tabit_chrome.toml "$HOME/.local/share/tabit/tabit_chrome.toml"
# Settings > Remote: the status page tabit serves over Tailscale
install -m 644 remote.html "$HOME/.local/share/tabit/remote.html"
# Tabit Chat: the chat page and the code behind it
install -m 644 chat.html "$HOME/.local/share/tabit/chat.html"
install -m 644 settings.js "$HOME/.local/share/tabit/settings.js"
# Knowledge: the notes page
install -m 644 kb.html "$HOME/.local/share/tabit/kb.html"
install -m 644 kb.js "$HOME/.local/share/tabit/kb.js"
install -m 644 tabit_chat.py "$HOME/.local/share/tabit/tabit_chat.py"
if [ "$HAS_NATIVE_GUI" = "1" ] && is_elf "$NATIVE_DIR/tabit-tabs"; then
    install -m 755 "$NATIVE_DIR/tabit-tabs" "$HOME/.local/bin/tabit-tabs"
else
    install -m 755 tabit-tabs "$HOME/.local/bin/tabit-tabs"
fi
install -m 644 tabit.svg tabit-app.svg tabit-remote.svg tabit-remote-app.svg "$HOME/.local/share/tabit/"
install -m 755 sudo_askpass.py "$HOME/.local/share/tabit/sudo_askpass.py"
if [ -n "$NATIVE_DIR" ] && [ -x "$NATIVE_DIR/sudo_askpass" ]; then
    install -m 755 "$NATIVE_DIR/sudo_askpass" "$HOME/.local/share/tabit/sudo_askpass"
fi
rm -rf "$HOME/.local/share/tabit/agent-detection" "$HOME/.local/share/tabit/vendor"
cp -a agent-detection "$HOME/.local/share/tabit/agent-detection"
cp -a vendor "$HOME/.local/share/tabit/vendor"
# where this copy came from, so Update Now finds the checkout wherever it
# lives (a release download is no checkout, and is updated as a release)
pwd -P > "$HOME/.local/share/tabit/source-dir"
gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" 2>/dev/null || true

# leftover from the pre-v2 window-tab version
rm -f "$HOME/.config/autostart/tabit.desktop"

cat > "$HOME/.local/share/applications/tabit.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=tabit
Comment=Terminal sessions as vertical tabs
Exec=$HOME/.local/bin/tabit
Icon=tabit
Categories=System;TerminalEmulator;
EOF

echo "tabit installed. Start it with: ~/.local/bin/tabit &"
echo "(also available from the app menu)"
