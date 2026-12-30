#!/bin/bash
# screen.sh — wrapper around `screen` for /dev/ttyUSB* with sensible defaults
#
# Auto-names session as ap-ttyUSBN, opens a logfile so other shells (or AI
# agents) can read output via `tail -f`, and if the session already exists
# attaches with `-x` so multiple clients can share the same console.
#
# Usage:
#   screen.sh                 interactive picker (or use sole device)
#   screen.sh 0               /dev/ttyUSB0  @ 115200
#   screen.sh ttyUSB2         /dev/ttyUSB2  @ 115200
#   screen.sh /dev/ttyUSB1 9600
#   screen.sh -l              list devices and exit
#   screen.sh -f 0            force: kill any non-screen holder of ttyUSB0 first
#
# Env:
#   SCREEN_SH_LOG_DIR         logfile dir (default /tmp)
#   SCREEN_SH_BAUD            default baud (default 115200)
#   SCREEN_SH_LOG_KEEP        per-device log retention count (default 5; 0 = unlimited)

BAUD_DEFAULT="${SCREEN_SH_BAUD:-115200}"
LOG_DIR="${SCREEN_SH_LOG_DIR:-/tmp}"
LOG_KEEP="${SCREEN_SH_LOG_KEEP:-5}"

usage() {
    sed -n '2,/^$/p' "$0" | sed 's/^# \?//'
}

list_devs() {
    ls -1 /dev/ttyUSB* 2>/dev/null
}

FORCE=0
case "$1" in
    -h|--help) usage; exit 0 ;;
    -l|--list) list_devs; exit 0 ;;
    -f|--force) FORCE=1; shift ;;
esac

# Resolve device argument
arg="$1"
if [ -z "$arg" ]; then
    mapfile -t devs < <(list_devs)
    if [ "${#devs[@]}" -eq 0 ]; then
        echo "screen.sh: no /dev/ttyUSB* found" >&2
        exit 1
    elif [ "${#devs[@]}" -eq 1 ]; then
        DEV="${devs[0]}"
    else
        echo "Available devices:"
        for i in "${!devs[@]}"; do
            holder=$(fuser "${devs[$i]}" 2>/dev/null | tr -d ' ' | head -c 20)
            [ -n "$holder" ] && holder=" (in use by PID $holder)"
            printf "  [%d] %s%s\n" "$i" "${devs[$i]}" "$holder"
        done
        read -rp "Pick: " idx
        DEV="${devs[$idx]}"
    fi
elif [[ "$arg" == /dev/* ]]; then
    DEV="$arg"
elif [[ "$arg" =~ ^[0-9]+$ ]]; then
    DEV="/dev/ttyUSB$arg"
elif [[ "$arg" == ttyUSB* ]]; then
    DEV="/dev/$arg"
else
    echo "screen.sh: don't recognize device '$arg'" >&2
    exit 1
fi

if [ ! -e "$DEV" ]; then
    echo "screen.sh: $DEV does not exist" >&2
    exit 1
fi

BAUD="${2:-$BAUD_DEFAULT}"
NAME="$(basename "$DEV")"
SESSION="ap-$NAME"
TS=$(date +%Y%m%d-%H%M%S)
LOG="$LOG_DIR/screen-$NAME-$TS.log"

# Detect anything already holding the device. If a screen daemon owns it,
# attach to that session regardless of its name; otherwise tell the user.
holder_pid=$(fuser "$DEV" 2>/dev/null | tr -d ' ' | head -c 20)
if [ -n "$holder_pid" ] && [ "$FORCE" = "0" ]; then
    # Match holder_pid against `screen -ls` (which prints "<pid>.<name>" lines)
    existing_session=$(screen -ls 2>/dev/null | awk -v pid="$holder_pid" '
        $1 ~ "^"pid"\\." { print $1; exit }')
    if [ -n "$existing_session" ]; then
        echo "screen.sh: $DEV already held by screen session '$existing_session' — multi-attaching with -x"
        # a Mac's own screen (2006) hangs when it is joined while it still
        # lets go of the last client, as when tabit restarts
        [ "$(uname)" = Darwin ] && sleep 2
        exec screen -x "$existing_session"
    fi
    holder_cmd=$(ps -p "$holder_pid" -o cmd= 2>/dev/null | head -c 120)
    cat >&2 <<ERR
screen.sh: $DEV is held by PID $holder_pid (not a screen session):
    $holder_cmd

  - If it's picocom or another terminal: kill it first, or use socat mux.
  - To force kill the holder and start a new session: screen.sh -f $arg
ERR
    exit 1
fi

if [ "$FORCE" = "1" ] && [ -n "$holder_pid" ]; then
    echo "screen.sh: --force given, killing PID $holder_pid (was holding $DEV)"
    kill "$holder_pid" 2>/dev/null
    sleep 1
    fuser "$DEV" >/dev/null 2>&1 && {
        echo "screen.sh: $DEV still busy after kill, aborting" >&2
        exit 1
    }
fi

mkdir -p "$LOG_DIR"

# Retention: keep the newest (LOG_KEEP - 1) existing logs for this device;
# the about-to-be-created file becomes the LOG_KEEP-th.
if [ "$LOG_KEEP" -gt 0 ] 2>/dev/null; then
    pruned=$(ls -1t "$LOG_DIR/screen-${NAME}-"*.log 2>/dev/null | tail -n +"$LOG_KEEP")
    if [ -n "$pruned" ]; then
        echo "$pruned" | xargs -r rm -f
        n=$(echo "$pruned" | wc -l)
        echo "screen.sh: pruned $n old log(s) for $NAME (keeping newest $((LOG_KEEP - 1)) + this new one)"
    fi
fi

cat <<INFO
screen.sh: session=$SESSION  device=$DEV @ $BAUD
screen.sh: logfile=$LOG

  Detach:               Ctrl-a d
  Kill session:         Ctrl-a k    (or: screen -S $SESSION -X quit)
  From another shell — inject command:
      screen -S $SESSION -X stuff "<cmd>\$(printf '\\r')"
  From another shell — read output:
      tail -f $LOG

INFO

# Disable the alternate screen so screen's output stays in the terminal's
# real scrollback — then the mouse wheel scrolls back through history. Keep
# the user's own ~/.screenrc, then apply our overrides.
RC="$LOG_DIR/tabit-screenrc"
{
    [ -f "$HOME/.screenrc" ] && echo "source $HOME/.screenrc"
    echo "defscrollback 10000"
    echo "termcapinfo xterm* ti@:te@"
    echo "termcapinfo linux* ti@:te@"
    echo "termcapinfo vte* ti@:te@"
    echo "autodetach on"
    echo "caption splitonly"
    echo "fit"
    # a Mac's own screen is from 2006 and has no -Logfile
    [ "$(uname)" = Darwin ] && echo "logfile $LOG"
} > "$RC" 2>/dev/null

[ "$(uname)" = Darwin ] && exec screen -c "$RC" -A -S "$SESSION" -L "$DEV" "$BAUD"
exec screen -c "$RC" -A -S "$SESSION" -L -Logfile "$LOG" "$DEV" "$BAUD"
