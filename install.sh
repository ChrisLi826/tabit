#!/bin/sh
# Install tabit for the current user (Ubuntu/Debian).
set -e
cd "$(dirname "$0")"

if [ "$1" = "--uninstall" ]; then
    rm -f "$HOME/.local/bin/tabit" \
          "$HOME/.local/share/applications/tabit.desktop" \
          "$HOME/.local/share/icons/hicolor/scalable/apps/tabit.svg" \
          "$HOME/.config/autostart/tabit.desktop"
    rm -rf "$HOME/.local/share/tabit"
    echo "tabit removed"
    exit 0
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

HAS_NATIVE_GUI=0
if is_elf "./tabit"; then
    HAS_NATIVE_GUI=1
elif [ -x "./rust/target/release/tabit" ]; then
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
if [ "$HAS_NATIVE_GUI" = "1" ] && [ -f "$HOME/.local/bin/tabit" ] \
    && head -n 1 "$HOME/.local/bin/tabit" 2>/dev/null | grep -q "^#!.*python"; then
    cp -p "$HOME/.local/bin/tabit" "$HOME/.local/bin/tabit.python-bak"
    echo "Old Python tabit kept. Roll back: quit tabit, then run: cp -p ~/.local/bin/tabit.python-bak ~/.local/bin/tabit"
fi
if is_elf "./tabit"; then
    install -m 755 "./tabit" "$HOME/.local/bin/tabit"
elif [ -x "./rust/target/release/tabit" ]; then
    install -m 755 "./rust/target/release/tabit" "$HOME/.local/bin/tabit"
else
    install -m 755 tabit.py "$HOME/.local/bin/tabit"
fi
if [ -x "./tty_shim" ]; then
    install -m 755 "./tty_shim" "$HOME/.local/bin/tty_shim"
elif [ -x "./rust/target/release/tty_shim" ]; then
    install -m 755 "./rust/target/release/tty_shim" "$HOME/.local/bin/tty_shim"
elif [ -x "./rust/tty_shim/target/release/tty_shim" ]; then
    install -m 755 "./rust/tty_shim/target/release/tty_shim" "$HOME/.local/bin/tty_shim"
fi
install -m 755 tty_shim.py "$HOME/.local/bin/tty_shim.py"
install -m 644 tabit.svg "$HOME/.local/share/icons/hicolor/scalable/apps/tabit.svg"
# agent status: pure detector + herdr manifests (no herdr binary)
install -m 644 agent_detect.py "$HOME/.local/share/tabit/agent_detect.py"
install -m 644 agent_status.py "$HOME/.local/share/tabit/agent_status.py"
install -m 644 grok_status_hook.py "$HOME/.local/share/tabit/grok_status_hook.py"
if [ -x "./grok_status_hook" ]; then
    install -m 755 "./grok_status_hook" "$HOME/.local/share/tabit/grok_status_hook"
elif [ -x "./rust/target/release/grok_status_hook" ]; then
    install -m 755 "./rust/target/release/grok_status_hook" "$HOME/.local/share/tabit/grok_status_hook"
fi
install -m 644 tabit_chrome.toml "$HOME/.local/share/tabit/tabit_chrome.toml"
# Settings > Remote: the status page tabit serves over Tailscale
install -m 644 remote.html "$HOME/.local/share/tabit/remote.html"
# Tabit Chat: the chat page and the code behind it
install -m 644 chat.html "$HOME/.local/share/tabit/chat.html"
install -m 644 settings.js "$HOME/.local/share/tabit/settings.js"
install -m 644 tabit_chat.py "$HOME/.local/share/tabit/tabit_chat.py"
if is_elf "./tabit-tabs"; then
    install -m 755 "./tabit-tabs" "$HOME/.local/bin/tabit-tabs"
elif [ -x "./rust/target/release/tabit-tabs" ]; then
    install -m 755 "./rust/target/release/tabit-tabs" "$HOME/.local/bin/tabit-tabs"
else
    install -m 755 tabit-tabs "$HOME/.local/bin/tabit-tabs"
fi
install -m 644 tabit.svg tabit-app.svg tabit-remote.svg tabit-remote-app.svg "$HOME/.local/share/tabit/"
install -m 755 sudo_askpass.py "$HOME/.local/share/tabit/sudo_askpass.py"
if [ -x "./sudo_askpass" ]; then
    install -m 755 "./sudo_askpass" "$HOME/.local/share/tabit/sudo_askpass"
elif [ -x "./rust/target/release/sudo_askpass" ]; then
    install -m 755 "./rust/target/release/sudo_askpass" "$HOME/.local/share/tabit/sudo_askpass"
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
