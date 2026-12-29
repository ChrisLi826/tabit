#!/usr/bin/env python3
"""tabit - terminal sessions as vertical tabs on the left.

Each tab is a real terminal (VTE, the same engine xfce4-terminal uses):
a local shell, a serial console (screen.sh / kermit / picocom), an AI
CLI, a GtkSourceView note, or any command. Click a tab to switch,
press its x to close, use the + buttons to add.
 When a session's process ends the tab stays
(greyed) so the scrollback is not lost; only the x really closes it.
The set of tabs is remembered and restored (fresh processes) on the
next start.

Keyboard shortcuts are user-editable (sidebar → Shortcuts…, stored in
~/.config/tabit/keys.json).
"""

import base64
import collections
import datetime
import fcntl
import hashlib
import heapq
import glob
import html as html_module
import json
import os
import platform
import pty
import select
import stat
import random
import re
import shlex
import signal
import struct
import queue
import subprocess
import secrets
import sys

import shutil
import socketserver
import gzip
import hmac
import http.cookies
import http.server
import tarfile
import termios
import threading
import time
import urllib.parse
import urllib.request
import zlib
import uuid

import gi
gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
gi.require_version("GdkPixbuf", "2.0")
gi.require_version("GtkSource", "4")
gi.require_version("Vte", "2.91")
from gi.repository import (Gdk, GdkPixbuf, Gio, GLib, Gtk, GtkSource, Pango,
                           Vte)

# WebKit2 4.0 (libsoup2, older Ubuntu) or 4.1 (libsoup3, 24.04+); same API
# for what we use. Optional: without it the note Markdown preview is off.
WebKit2 = None
HAS_WEBKIT = False
for _wk in ("4.0", "4.1"):
    try:
        gi.require_version("WebKit2", _wk)
        from gi.repository import WebKit2
        HAS_WEBKIT = True
        break
    except (ValueError, ImportError):
        continue

# libnotify: a desktop popup when an agent finishes or asks for something.
# Optional: without it the AI tabs still show their status in the sidebar.
Notify = None
HAS_NOTIFY = False
try:
    gi.require_version("Notify", "0.7")
    from gi.repository import Notify
    HAS_NOTIFY = True
except (ValueError, ImportError):
    pass

# X11 only, and only for one thing: the server's clock, which is the
# timestamp a window manager will accept for a raise it did not see the
# user ask for. Wayland has no equivalent and needs none.
GdkX11 = None
try:
    gi.require_version("GdkX11", "3.0")
    from gi.repository import GdkX11
except (ValueError, ImportError):
    pass

try:
    import markdown as markdown_lib
    HAS_MARKDOWN = True
except ImportError:
    markdown_lib = None
    HAS_MARKDOWN = False


# Pipe-backed GLib main-loop dispatcher replacing per-call GLib.idle_add /
# GLib.timeout_add closures. PyGObject 3.42 leaks an ~80-byte RWX libffi
# closure trampoline on every idle_add/timeout_add call (~14 MB/hr in long runs);
# registering one persistent io_add_watch and scheduling Python tasks over a
# pipe + timer heap eliminates the leak completely.
_DISPATCH_ID_BASE = 1_000_000_000


class _GlibDispatcher:
    """Single-watch pipe + min-heap dispatcher for GLib idle/timeout callbacks."""

    def __init__(self, glib_mod=None):
        self._glib = glib_mod or GLib
        if hasattr(os, "pipe2"):
            self._rfd, self._wfd = os.pipe2(os.O_NONBLOCK | os.O_CLOEXEC)
        else:
            self._rfd, self._wfd = os.pipe()
            os.set_blocking(self._rfd, False)
            os.set_blocking(self._wfd, False)
        self._lock = threading.Lock()
        self._cond = threading.Condition(self._lock)
        self._next_id = _DISPATCH_ID_BASE
        self._tasks = {}
        self._ready = collections.deque()
        self._timers = []
        self._signaled = False
        self._stopped = False
        self._orig_idle_add = None
        self._orig_timeout_add = None
        self._orig_timeout_add_seconds = None
        self._orig_source_remove = None
        self._watch_id = self._glib.io_add_watch(
            self._rfd, self._glib.PRIORITY_DEFAULT, self._glib.IO_IN,
            self._drain)
        self._thread = threading.Thread(
            target=self._timer_loop, name="tabit-glib-timer", daemon=True)
        self._thread.start()

    def _wake_locked(self):
        if not self._signaled and not self._stopped:
            self._signaled = True
            try:
                os.write(self._wfd, b"\x01")
            except OSError:
                pass

    def _timer_loop(self):
        with self._cond:
            while not self._stopped:
                while self._timers and self._timers[0][1] not in self._tasks:
                    heapq.heappop(self._timers)
                if not self._timers:
                    self._cond.wait()
                    continue
                wait = self._timers[0][0] - time.monotonic()
                if wait > 0:
                    self._cond.wait(timeout=wait)
                    continue
                now = time.monotonic()
                due = False
                while self._timers and self._timers[0][0] <= now:
                    _deadline, sid = heapq.heappop(self._timers)
                    if sid in self._tasks:
                        self._ready.append(sid)
                        due = True
                if due:
                    self._wake_locked()

    def idle_add(self, fn, *args, **_kwargs):
        """Schedule fn(*args) on the GLib main loop without allocating a closure."""
        with self._lock:
            if self._stopped:
                return 0
            sid = self._next_id
            self._next_id += 1
            self._tasks[sid] = [fn, args, None]
            self._ready.append(sid)
            self._wake_locked()
            return sid

    def timeout_add(self, interval_ms, fn, *args, **_kwargs):
        """Schedule fn(*args) after interval_ms milliseconds."""
        interval_s = max(0.0, float(interval_ms) / 1000.0)
        with self._cond:
            if self._stopped:
                return 0
            sid = self._next_id
            self._next_id += 1
            self._tasks[sid] = [fn, args, interval_s]
            heapq.heappush(self._timers, (time.monotonic() + interval_s, sid))
            self._cond.notify()
            return sid

    def timeout_add_seconds(self, interval_s, fn, *args, **_kwargs):
        """Schedule fn(*args) after interval_s seconds."""
        interval = max(0.0, float(interval_s))
        with self._cond:
            if self._stopped:
                return 0
            sid = self._next_id
            self._next_id += 1
            self._tasks[sid] = [fn, args, interval]
            heapq.heappush(self._timers, (time.monotonic() + interval, sid))
            self._cond.notify()
            return sid

    def source_remove(self, sid):
        """Cancel a dispatched task ID or delegate native GLib source IDs."""
        if isinstance(sid, int) and sid >= _DISPATCH_ID_BASE:
            with self._lock:
                return self._tasks.pop(sid, None) is not None
        if self._orig_source_remove is not None:
            return self._orig_source_remove(sid)
        return self._glib.source_remove(sid)

    def _drain(self, _fd, _cond):
        with self._lock:
            while True:
                try:
                    data = os.read(self._rfd, 4096)
                except BlockingIOError:
                    break
                except OSError:
                    break
                if not data:
                    break
            self._signaled = False
            batch = list(self._ready)
            self._ready.clear()
        for sid in batch:
            with self._lock:
                task = self._tasks.get(sid)
                if task is None or self._stopped:
                    continue
                fn, args, interval_s = task
            try:
                keep = fn(*args)
            except Exception:
                sys.excepthook(*sys.exc_info())
                keep = False
            with self._cond:
                if keep and sid in self._tasks and not self._stopped:
                    if interval_s is None:
                        self._ready.append(sid)
                        self._wake_locked()
                    else:
                        heapq.heappush(
                            self._timers, (time.monotonic() + interval_s, sid))
                        self._cond.notify()
                else:
                    self._tasks.pop(sid, None)
        return not self._stopped

    def install(self):
        """Patch GLib.idle_add / timeout_add / timeout_add_seconds / source_remove."""
        self._orig_idle_add = self._glib.idle_add
        self._orig_timeout_add = self._glib.timeout_add
        self._orig_timeout_add_seconds = self._glib.timeout_add_seconds
        self._orig_source_remove = self._glib.source_remove
        self._glib.idle_add = self.idle_add
        self._glib.timeout_add = self.timeout_add
        self._glib.timeout_add_seconds = self.timeout_add_seconds
        self._glib.source_remove = self.source_remove

    def shutdown(self):
        """Restore GLib methods, stop the timer thread, and close the pipe."""
        if self._orig_idle_add is not None:
            self._glib.idle_add = self._orig_idle_add
            self._glib.timeout_add = self._orig_timeout_add
            self._glib.timeout_add_seconds = self._orig_timeout_add_seconds
            self._glib.source_remove = self._orig_source_remove
        with self._cond:
            self._stopped = True
            self._tasks.clear()
            self._ready.clear()
            self._timers.clear()
            self._cond.notify_all()
        if self._watch_id is not None:
            remover = self._orig_source_remove or self._glib.source_remove
            try:
                remover(self._watch_id)
            except Exception:
                pass
            self._watch_id = None
        for attr in ("_rfd", "_wfd"):
            fd = getattr(self, attr, None)
            if fd is not None:
                setattr(self, attr, None)
                try:
                    os.close(fd)
                except OSError:
                    pass


_GLIB_DISPATCHER = None


def install_glib_dispatcher():
    """Install the process-wide pipe-backed GLib dispatcher if not active."""
    global _GLIB_DISPATCHER
    if _GLIB_DISPATCHER is None:
        disp = _GlibDispatcher()
        disp.install()
        _GLIB_DISPATCHER = disp
    return _GLIB_DISPATCHER


def uninstall_glib_dispatcher():
    """Shut down the pipe-backed GLib dispatcher and restore GLib hooks."""
    global _GLIB_DISPATCHER
    disp = _GLIB_DISPATCHER
    _GLIB_DISPATCHER = None
    if disp is not None:
        disp.shutdown()


def _vte_text_range(term, start_row, start_col, end_row, end_col):
    """Read a row/col range from a Vte.Terminal as plain text, or None.

    Prefer get_text_range_format (VTE >= 0.72): deprecated get_text_range
    returns (None, []) on VTE 0.76+ (Ubuntu 24.04) because PyGObject passes a
    non-NULL attributes GArray.
    """
    if hasattr(term, "get_text_range_format") and hasattr(Vte, "Format"):
        try:
            got = term.get_text_range_format(
                Vte.Format.TEXT, start_row, start_col, end_row, end_col)
            text = got[0] if isinstance(got, tuple) else got
            if isinstance(text, str):
                return text
        except Exception:
            pass
    try:
        got = term.get_text_range(start_row, start_col, end_row, end_col, None)
        text = got[0] if isinstance(got, tuple) else got
        if isinstance(text, str):
            return text
    except TypeError:
        try:
            got = term.get_text_range(
                start_row, start_col, end_row, end_col, lambda *_a: True)
            text = got[0] if isinstance(got, tuple) else got
            if isinstance(text, str):
                return text
        except Exception:
            pass
    except Exception:
        pass
    return None

SIDEBAR_WIDTH = 200
# A tab counts as "stayed on" once it has been selected this long AND Ctrl is
# no longer held: holding Ctrl through several Ctrl+PageUp/Down presses is one
# gesture, so the tabs it passes over never become the jump-back target.
TAB_DWELL_MS = 800
DEFAULT_BAUD = "115200"
# custom sidebar icon for +AI tabs (stored as icon_name in sessions.json)
ICON_AI = "tabit-ai"
ICON_AI_TMUX = "tabit-ai-tmux"


def _is_ai_icon(name):
    return name in (ICON_AI, ICON_AI_TMUX)
# sessions.json argv[0] for note tabs; argv[1] is path or ""
# Where an admin approves a new computer for the tailnet
TAILSCALE_MACHINES_URL = "https://login.tailscale.com/admin/machines"

# Find in a page preview: every match yellow, the current one cyan, both
# with dark text (WebKit's own is light text on yellow).
# The page adopts it when Find first runs there: a user style sheet's
# colour is not used for a highlight.
PREVIEW_FIND_CSS = (
    "::highlight(tabit-all){background-color:#e0af68;color:#1a1b26}"
    "::highlight(tabit-cur){background-color:#7dcfff;color:#1a1b26}")
PREVIEW_FIND_JS = r"""(function (a) {
  const [q, cs, word, step, all, css] = a;
  if (typeof Highlight === "undefined" || !window.CSS || !CSS.highlights) return "nohl";
  const S = window.__tabitFind || (window.__tabitFind = {});
  if (!S.sheet) {
    S.sheet = new CSSStyleSheet(); S.sheet.replaceSync(css);
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, S.sheet];
    // registered once and only emptied after: WebKit does not repaint
    // when a highlight is taken out of the registry
    S.all = new Highlight(); S.cur = new Highlight(); S.cur.priority = 1;
    CSS.highlights.set("tabit-all", S.all); CSS.highlights.set("tabit-cur", S.cur);
  }
  const key = JSON.stringify([q, cs, word]);
  if (S.key !== key || step === 0) {
    S.key = key; S.ranges = []; S.i = -1;
    if (q) {
      const nq = cs ? q : q.toLowerCase(), isW = c => /[\p{L}\p{N}_]/u.test(c || "");
      const tw = document.createTreeWalker(document.body || document.documentElement, NodeFilter.SHOW_TEXT, {
        acceptNode: n => /^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE)$/.test(n.parentNode.nodeName)
          ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT });
      for (let n; (n = tw.nextNode());) {
        const t = cs ? n.data : n.data.toLowerCase();
        for (let k = t.indexOf(nq); k >= 0; k = t.indexOf(nq, k + nq.length)) {
          if (word && (isW(t[k - 1]) || isW(t[k + nq.length]))) continue;
          const r = document.createRange(); r.setStart(n, k); r.setEnd(n, k + nq.length);
          S.ranges.push(r);
        }
      }
    }
  }
  const n = S.ranges.length;
  S.all.clear(); S.cur.clear();
  if (!n) return "0";
  S.i = step === 0 || S.i < 0 ? (step < 0 ? n - 1 : 0) : (S.i + step + n) % n;
  if (all) for (const r of S.ranges) S.all.add(r);
  S.cur.add(S.ranges[S.i]);
  const b = S.ranges[S.i].getBoundingClientRect();
  if (b.top < 0 || b.bottom > innerHeight) window.scrollBy(0, b.top - innerHeight / 2);
  if (b.left < 0 || b.right > innerWidth) window.scrollBy(b.left - innerWidth / 2, 0);
  return (S.i + 1) + "/" + n;
})"""
NOTE_SENTINEL = "__tabit_note__"
ICON_NOTE = "text-x-generic-symbolic"
ICON_COMMAND = "system-run-symbolic"
ICON_TMUX = "view-grid-symbolic"
ICON_CONNECT = "network-transmit-receive-symbolic"
# Connect running inside tmux: teal connect mark in the purple tmux frame
ICON_CONNECT_TMUX = "tabit-connect-tmux"
# per-type CSS class so each session icon gets its own color (see CSS)
ICON_CLASS = {
    "utilities-terminal-symbolic": "ic-shell",
    "network-wired-symbolic": "ic-serial",
    ICON_NOTE: "ic-note",
    ICON_COMMAND: "ic-command",
    ICON_TMUX: "ic-tmux",
    ICON_CONNECT: "ic-connect",
}
# note performance: long lines / huge buffers can freeze GtkSourceView
NOTE_BIG_CHARS = 200_000   # total characters
NOTE_LONG_LINE = 8_000     # any single line
# a single very long line (or a huge file) freezes GtkSourceView on open;
# past these limits, offer to open it in a terminal editor instead
NOTE_MAX_OPEN_SIZE = 5_000_000   # bytes
NOTE_MAX_OPEN_LINE = 20_000      # any single line (chars)
# 16×16 badge with path-drawn "AI" (no font dependency in SVG loaders)
AI_ICON_SVG = b"""<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
  <rect x="0.5" y="0.5" width="15" height="15" rx="3" ry="3"
        fill="#1a2744" stroke="#7aa2f7" stroke-width="1"/>
  <!-- A -->
  <path fill="#b4ccff"
    d="M2.2 12.2 L4.6 4.2 L5.4 4.2 L7.8 12.2 L6.7 12.2 L6.15 10.3 L3.85 10.3
       L3.3 12.2 Z M4.2 9.2 L5.8 9.2 L5 6.4 Z"/>
  <!-- I -->
  <path fill="#b4ccff"
    d="M9.2 4.2 H13.2 V5.3 H11.85 V11.1 H13.2 V12.2 H9.2 V11.1 H10.55 V5.3 H9.2 Z"/>
</svg>
"""
# Original blue AI mark, wrapped in the purple tmux frame
AI_TMUX_ICON_SVG = b"""<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
  <rect x="0.4" y="0.4" width="15.2" height="15.2" rx="3.6" ry="3.6"
        fill="#161022" stroke="#bb9af7" stroke-width="1.6"/>
  <g transform="translate(8,8) scale(0.74) translate(-8,-8)">
    <rect x="0.5" y="0.5" width="15" height="15" rx="3" ry="3"
          fill="#1a2744" stroke="#7aa2f7" stroke-width="1"/>
    <path fill="#b4ccff"
      d="M2.2 12.2 L4.6 4.2 L5.4 4.2 L7.8 12.2 L6.7 12.2 L6.15 10.3 L3.85 10.3
         L3.3 12.2 Z M4.2 9.2 L5.8 9.2 L5 6.4 Z"/>
    <path fill="#b4ccff"
      d="M9.2 4.2 H13.2 V5.3 H11.85 V11.1 H13.2 V12.2 H9.2 V11.1 H10.55 V5.3 H9.2 Z"/>
  </g>
</svg>
"""
# Teal transmit/receive arrows (the ic-connect color) in the purple tmux frame
CONNECT_TMUX_ICON_SVG = b"""<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
  <rect x="0.4" y="0.4" width="15.2" height="15.2" rx="3.6" ry="3.6"
        fill="#161022" stroke="#bb9af7" stroke-width="1.6"/>
  <g transform="translate(8,8) scale(0.74) translate(-8,-8)">
    <!-- transmit: arrow up -->
    <path fill="#73daca"
      d="M5.5 3.2 L8.0 6.6 L6.4 6.6 L6.4 12.8 L4.6 12.8 L4.6 6.6 L3.0 6.6 Z"/>
    <!-- receive: arrow down -->
    <path fill="#73daca"
      d="M10.5 12.8 L13.0 9.4 L11.4 9.4 L11.4 3.2 L9.6 3.2 L9.6 9.4 L8.0 9.4 Z"/>
  </g>
</svg>
"""
# serial backends shown in the +Serial dialog (first = default).
# "screen" runs the bundled screen.sh script (written out at startup).
SERIAL_BACKENDS = ("screen", "kermit", "picocom", "ssh", "telnet")
SERIAL_NET_BACKENDS = ("ssh", "telnet")  # target a host, not a /dev device
CONNECT_DEVICE_TYPES = ("auto", "ap", "gateway", "camera")

# Bundled screen.sh: a `screen` wrapper for /dev/ttyUSB* with logfile,
# multi-attach and log retention. Kept verbatim so tabit needs nothing in
# ~/.local/bin; written to SCREEN_SH_PATH on startup and run from there.
SCREEN_SH = r'''#!/bin/bash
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
} > "$RC" 2>/dev/null

exec screen -c "$RC" -A -S "$SESSION" -L -Logfile "$LOG" "$DEV" "$BAUD"
'''
# default AI CLI list for +AI (user-editable → ~/.config/tabit/ai_clis.json)
# Each entry: {"cli": name, "try": ["args after cli", ...]} then plain cli.
DEFAULT_AI_CLIS = [
    {"cli": "claude", "try": ["--continue"]},
    {"cli": "codex", "try": ["resume --last"]},
    {"cli": "grok", "try": ["--continue"]},
    {"cli": "agy", "try": ["-c", "--continue"]},
]
# used when user types a CLI not in the list
APP_VERSION = "v3.1.2"
# Taiwan main dish of the major version + a fresh snack or drink, picked at
# release time (no public future pool). Display: v2.0.2 · Danzai Noodles + Mango Shaved Ice
APP_CODENAME = "Mutton Hot Pot + Small Sausage in Large Sausage"
_VERSION_CODENAME_SEP = " · "
UPDATE_CHANNELS = ("stable", "develop", "python")
_TRUSTED_RELEASE_PREFIX = "https://github.com/ChrisLi826/tabit/"
PLAIN_SCROLLBACK_LINES = 10000
TMUX_SCROLLBACK_LINES = 1000


def _normalize_update_channel(val):
    """Return 'develop' or 'python' when selected, otherwise 'stable'."""
    v = str(val or "").strip().lower()
    return v if v in ("develop", "python") else "stable"


def _parse_release_version(tag):
    """Parse a release tag into a comparable tuple supporting pre-releases.

    Ensures v2.4.3 < v2.4.4-dev.1 < v2.4.4-dev.2 < v2.4.4-dev.10 < v2.4.4.
    Git-describe suffixes (-N-gHASH) are treated as patch metadata after core.
    """
    raw = str(tag or "").strip().lstrip("v")
    raw = re.sub(r"-\d+-g[0-9a-fA-F]+(?:-dirty)?$", "", raw)
    if not raw:
        return ((0, 0, 0, 0), 1, ())
    core_str, _sep, pre_str = raw.partition("-")
    nums = [int(x) for x in core_str.split(".") if x.isdigit()]
    if not nums:
        return ((0, 0, 0, 0), 1, ())
    while len(nums) < 4:
        nums.append(0)
    core = tuple(nums[:4])
    if not pre_str:
        return (core, 1, ())
    tokens = []
    for tok in re.split(r"[.-]", pre_str):
        if not tok:
            continue
        if tok.isdigit():
            tokens.append((0, int(tok), ""))
        else:
            tokens.append((1, 0, tok.lower()))
    return (core, 0, tuple(tokens))


def _select_channel_releases(releases, channel="stable"):
    """Filter non-draft GitHub releases for `channel` sorted newest first.

    python is tabit 2: the non-prerelease v2.* releases."""
    ch = _normalize_update_channel(channel)
    kept = []
    for rel in releases or ():
        if not isinstance(rel, dict) or rel.get("draft"):
            continue
        tag = str(rel.get("tag_name") or "").strip()
        if not tag:
            continue
        if ch in ("stable", "python") and rel.get("prerelease"):
            continue
        if ch == "python" and _parse_release_version(tag)[0][0] != 2:
            continue
        kept.append(rel)
    kept.sort(key=lambda r: _parse_release_version(r.get("tag_name")), reverse=True)
    return kept


def _pick_release_asset(release, machine=None):
    """Return trusted Linux tarball URL matching host arch, or ''."""
    if not isinstance(release, dict):
        return ""
    arch = str(machine or platform.machine() or "").strip().lower()
    if arch in ("x86_64", "amd64"):
        tokens = ("x86_64", "amd64")
    elif arch in ("aarch64", "arm64"):
        tokens = ("aarch64", "arm64")
    else:
        tokens = (arch,) if arch else ()
    if not tokens:
        return ""
    for asset in release.get("assets") or ():
        if not isinstance(asset, dict):
            continue
        name = str(asset.get("name") or "").strip().lower()
        url = str(asset.get("browser_download_url") or "").strip()
        if (
            "linux" in name
            and any(t in name for t in tokens)
            and (name.endswith(".tar.gz") or name.endswith(".tgz"))
            and url.startswith(_TRUSTED_RELEASE_PREFIX)
        ):
            return url
    return ""


def _format_version_label(version=None, codename=None):
    """Human-facing release label: 'v1.7.12 · Codename'."""
    ver = APP_VERSION if version is None else version
    code = APP_CODENAME if codename is None else codename
    ver = (ver or "").strip()
    code = (code or "").strip()
    if ver and code:
        return f"{ver}{_VERSION_CODENAME_SEP}{code}"
    return ver or code


def _get_version_display():
    """Label for About / Settings: running version + local cuisine codename."""
    return _format_version_label(_get_current_version(), APP_CODENAME)


def _codename_for_tag(tag):
    """Cuisine codename for a release tag (APP_CODENAME, then shipped history).

    Used when a GitHub release title is still a plain version so Release Notes
    can match About / Check / Update without waiting for a GH title edit.
    """
    tag = (tag or "").strip()
    if not tag:
        return ""
    if tag == APP_VERSION and (APP_CODENAME or "").strip():
        return APP_CODENAME.strip()
    try:
        path = os.path.join(
            os.path.dirname(os.path.abspath(__file__)), "release-codenames.json")
        with open(path, encoding="utf-8") as f:
            data = json.load(f)
        for item in data.get("shipped") or []:
            if item.get("version") == tag:
                return (item.get("english") or "").strip()
    except Exception:
        pass
    return ""


def _release_display_name(tag, name=None):
    """Prefer GitHub release title when it already includes the codename.

    If GH name/tag_name lacks '· Codename', fall back to APP_CODENAME /
    release-codenames.json so Notes match About even for older GH titles.
    """
    tag = (tag or "").strip()
    name = (name or "").strip()
    if name and _VERSION_CODENAME_SEP in name:
        return name
    if name and tag and name != tag and not name.lstrip().startswith("v"):
        return _format_version_label(tag, name)
    code = _codename_for_tag(tag)
    if code:
        return _format_version_label(tag, code)
    return tag or name


# install.sh writes the folder it installed from here
SOURCE_DIR_FILE = os.path.expanduser("~/.local/share/tabit/source-dir")


def _get_tabit_repo_dir(running=None):
    """Return the git checkout this tabit was installed from, or None.

    install.sh copies tabit into ~/.local/bin with no .git next to it, and
    records the folder it ran from. A release download is no checkout:
    Update Now then installs the release again. An install from before
    that record existed is guessed to come from ~/tabit.
    """
    def checkout(d):
        return bool(d) and os.path.exists(os.path.join(d, ".git"))

    here = os.path.dirname(os.path.realpath(os.path.abspath(running or __file__)))
    if checkout(here):
        return here                     # run straight from a checkout
    try:
        with open(SOURCE_DIR_FILE) as f:
            src = f.read().strip()
    except OSError:
        src = None
    if src is not None:
        return src if checkout(src) else None
    guess = os.path.expanduser("~/tabit")
    return guess if checkout(guess) else None

class _LeaveCheckout(RuntimeError):
    """The checkout is someone's work in progress: Update does not touch it."""


def _update_source_dir(repo, ver, log, step, fetch, allow_pull=True):
    """The folder to install from: the checkout brought up to origin/main,
    or the release from GitHub when there is no checkout, one that is
    someone's work in progress, or switching channels / prebuilt assets."""
    if repo and allow_pull:
        step("Pulling latest changes from GitHub…", "update the checkout")
        log(f">>> update {repo} from origin/main")
        try:
            _update_pull(repo, log)
            return repo
        except _LeaveCheckout as e:
            log(str(e))
            log("The folder stays as it is; installing the release from "
                "GitHub instead.")
    elif repo:
        log(f">>> skipping {repo} git pull for release install ({ver or 'release'})")
    step(f"Downloading {ver or 'release'}…", "download release")
    log(">>> fetching release source from GitHub")
    return fetch(ver, log)


def _update_pull(repo, log):
    """Bring a tabit checkout up to origin/main, keeping the user's own work.

    A plain `git pull` stops at a branch with commits of its own
    ("divergent branches"). So: fast-forward when that is all it takes;
    put commits that exist only here on top of the new main; merge when
    some are already pushed somewhere, since a rebase would rewrite them.
    Uncommitted changes are stashed and put back. On a clash the folder is
    left as it was and the error says what to run. Only on main: another
    branch, or no branch, is someone's own work, and is left alone.
    """
    def git(*args, quiet=False):
        p = subprocess.run(["git", *args], cwd=repo, text=True,
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        if not quiet:
            log("$ git " + " ".join(args))
            for line in p.stdout.splitlines():
                if line.strip():
                    log(line.rstrip())
        return p.returncode, p.stdout.split()

    # a rebase, merge or cherry-pick left half done: aborting ours would
    # throw away what was resolved so far
    for name in ("rebase-merge", "rebase-apply", "MERGE_HEAD",
                 "CHERRY_PICK_HEAD", "REVERT_HEAD"):
        rc, path = git("rev-parse", "--git-path", name, quiet=True)
        if not rc and path and os.path.exists(os.path.join(repo, " ".join(path))):
            raise _LeaveCheckout(
                f"{repo} is in the middle of a git operation ({name}).")
    rc, branch = git("symbolic-ref", "--short", "-q", "HEAD", quiet=True)
    if rc or branch != ["main"]:
        where = f"on branch {branch[0]}" if not rc and branch else "on no branch"
        raise _LeaveCheckout(f"{repo} is {where}, not main.")
    # all of origin, so --remotes below knows every branch pushed there
    rc, _out = git("fetch", "origin")
    if rc:
        raise RuntimeError(f"git fetch failed (exit {rc}): is the network up?")
    orig = git("rev-parse", "HEAD", quiet=True)[1]
    if git("merge", "--ff-only", "origin/main")[0] == 0:
        return
    mine = git("rev-list", "origin/main..HEAD", quiet=True)[1]
    local = git("rev-list", "origin/main..HEAD", "--not", "--remotes",
                quiet=True)[1]
    # another remote may hold these commits without this clone knowing
    only_origin = git("remote", quiet=True)[1] == ["origin"]
    if mine and mine == local and only_origin:
        log("Your own commits go on top of the new version.")
        rc, _out = git("rebase", "--autostash", "origin/main")
        undo, by_hand = ("rebase", "--abort"), "--rebase"
    else:
        rc, _out = git("merge", "--no-edit", "--autostash", "origin/main")
        undo, by_hand = ("merge", "--abort"), "--no-rebase"
    if rc == 0 and not git("diff", "--name-only", "--diff-filter=U",
                           quiet=True)[1]:
        return
    if rc == 0:
        # the update went in, but the stashed changes clashed with it when
        # they were put back: git says so and still exits 0. Go back to
        # where it was, changes and all (the stash was made right there).
        git("reset", "--hard", *orig)
        git("stash", "pop")
    else:
        git(*undo)
    raise RuntimeError(
        f"your own changes in {repo} clash with the new version, so "
        f"nothing was changed. To update by hand: cd {repo} && "
        f"git pull {by_hand} origin main")


def _get_current_version():
    """Version of the *running* binary.

    Use git describe only when this script lives inside a git checkout
    (dev). The installed copy under ~/.local/bin has no .git next to it —
    return APP_VERSION so update-check can see a newer GitHub release
    without reinstalling.
    """
    try:
        real_file = os.path.realpath(os.path.abspath(__file__))
        script_dir = os.path.dirname(real_file)
        if os.path.isdir(os.path.join(script_dir, ".git")):
            out = subprocess.check_output(
                ["git", "describe", "--tags", "--always"],
                cwd=script_dir,
                stderr=subprocess.DEVNULL
            ).decode("utf-8").strip()
            if out:
                return out
    except Exception:
        pass
    return APP_VERSION

DEFAULT_AI_TRY = ["--continue", "resume --last", "--resume latest"]
# +AI "Session ID": argument template tried first when the user names an exact
# session. {id} is substituted. Per-CLI override: add "resume_id" to an entry
# in ~/.config/tabit/ai_clis.json.
DEFAULT_AI_RESUME_ID = "--resume {id}"
AI_RESUME_ID_ARGS = {"codex": "resume {id}", "agy": "--conversation {id}"}
# +AI new session (Resume session unticked): start with an id tabit chose, so "Resume when
# tabit reopens" can resume this tab's own session and not just the newest
# one in the folder. Only for CLIs that take an id for a new session, and
# only once `--help` shows the flag: the `grok` on PATH may be a different
# program that has none.
AI_NEW_ID_ARGS = {"claude": "--session-id {id}", "grok": "--session-id {id}"}
# CLIs that pick their own id. The running agent holds its session file
# open, and the file name is the id, so tabit reads it out of /proc. The
# file only appears with the first message.
_UUID_RE = r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"
AI_SESSION_FILES = {
    "codex": re.compile(
        r"/\.codex/(?:sessions/.*-|thread-writer-locks/)(%s)\.(?:jsonl|lock)$" % _UUID_RE),
    "agy": re.compile(
        r"/antigravity-cli/conversations/(%s)\.db$" % _UUID_RE),
}
GROK_SESSIONS_DIR = os.path.expanduser("~/.grok/sessions")   # <folder, quoted>/<id>/updates.jsonl
# what a chat reads of an agy conversation (Antigravity CLI 1.5)
AGY_TRANSCRIPT = os.path.expanduser(
    "~/.gemini/antigravity-cli/brain/%s/.system_generated/logs/transcript.jsonl")
AGY_LOOK_SEC = 5        # an agy tab's open conversation is looked up this often
_AGY_MEDIA_PATH = re.compile(
    r"^(?:/|~/)\S+\.(?:jpe?g|png|gif|webp|heic|heif|bmp|avif|tiff?|mp3|wav|m4a|ogg|flac|mp4|mov|webm|mkv)\Z",
    re.IGNORECASE,
)
_AGY_MEDIA_CAPTION = "See attached."


def _agy_media_paths_only(text):
    """True when `text` consists only of local media file paths.
    agy 1.5 moves pasted media paths into its attachment tray and ignores
    Enter while its prompt box is empty."""
    tokens = (text or "").split()
    return bool(tokens) and all(_AGY_MEDIA_PATH.match(tok) for tok in tokens)
# +AI "Run inside tmux": per-session options that keep the AI status icons
# working. Measured, not guessed — without the first two tabit sees an empty
# window title (the braille spinner rules in agent-detection/*.toml go blind)
# and the tmux status bar takes the last screen line the idle-prompt rule
# reads. Set per session, so the user's other tmux sessions are untouched.
AI_TMUX_OPTS = (
    ("set-titles", "on"),
    ("set-titles-string", "#{pane_title}"),
    ("status", "off"),
    # Claude Code binds Ctrl+B ("run in background"), tmux's default prefix
    ("prefix", "C-a"),
)
USER_TMUX_CONF = os.path.expanduser("~/.tmux.conf")
# AI tabs run on a tmux server of their own, so `tmux kill-server` on the
# user's server does not take every agent with it. An ai-* session an older
# tabit started stays on the default socket and is still found there.
TMUX_AI_SOCKET = ("-L", "tabit")
TMUX_OLD_SOCKET = ("-L", "default")
TMUX_AI_SERVER_UNIT = "tabit-tmux-tabit.scope"   # tabit-tmux.scope holds the old server


def _tty_shim_cmd():
    """Command prefix for the filter dropping tmux's terminal-id query.

    Prefers a compiled native `tty_shim` binary next to this file (much
    smaller memory footprint than per-tab Python), falling back to tty_shim.py.
    """
    here = os.path.dirname(os.path.abspath(__file__))
    native = os.path.join(here, "tty_shim")
    if os.path.isfile(native) and os.access(native, os.X_OK):
        return [native]
    py = os.path.join(here, "tty_shim.py")
    if os.path.isfile(py):
        return [sys.executable, py]
    return []


def _tty_shim_path():
    """Filter path that drops tmux's terminal-id question. Next to this file."""
    cmd = _tty_shim_cmd()
    return cmd[-1] if cmd else ""


def _guard_tmux_client(argv):
    """Run a tmux client behind the filter.

    Only an attaching client asks the terminal who it is. has-session and
    set-option do not, so they stay as they are. A missing filter changes
    nothing: the tab starts the way it did before.
    """
    cmd = _tty_shim_cmd()
    if not cmd or not argv:
        return argv
    if os.path.basename(argv[0]) == "tmux":
        return [*cmd, *argv]
    if (len(argv) == 3 and argv[0] == "/bin/sh" and argv[1] == "-c"
            and isinstance(argv[2], str)):
        script = argv[2]
        # the attach is the last command; a quoted program text can contain
        # the same words, so take the rightmost one ($S: the AI wrapper)
        at, needle = max((script.rfind(n), n) for n in (
            "exec tmux attach-session ", "exec tmux $S attach-session "))
        if at == -1:
            return argv
        if any(c in script for c in cmd if os.path.basename(c).startswith("tty_shim")):
            return argv
        prefix = " ".join(shlex.quote(c) for c in cmd)
        wrapped = f"exec {prefix} " + needle[len("exec "):]
        return ["/bin/sh", "-c", script[:at] + wrapped + script[at + len(needle):]]
    return argv


def _tmux_apply_user_conf():
    """Load ~/.tmux.conf on the running server (mouse, history, binds).

    The server may have been started with another HOME, so it never read
    this file. source-file applies it without killing sessions.
    Missing file: do nothing; tmux keeps its built-in defaults.
    """
    if not os.path.isfile(USER_TMUX_CONF):
        return
    for sock in ((), TMUX_AI_SOCKET):
        try:
            subprocess.run(
                ["tmux", *sock, "source-file", USER_TMUX_CONF],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=2,
            )
        except (OSError, subprocess.SubprocessError):
            pass


# Clickable terminal links. VTE matches with PCRE2, not Python `re`, and
# PyGObject does not export the PCRE2 constants.
PCRE2_MULTILINE = 0x00000400
# Deliberately narrow: terminals here show JSON dumps, serial logs and argv,
# where a greedy pattern underlines noise. Brackets and quotes stay out so a
# URL inside them ends at the bracket, and the last character cannot be
# sentence punctuation, so VTE's hover underline ends where the URL does.
TERM_URL_PATTERN = (
    r"(?:https?|ftp)://"
    r"(?:\[[^\]\s]+\])?"               # IPv6 host, zone ID and all
    r"[^\s'\"<>()\[\]{}|\\^`]*"       # body
    r"[^\s'\"<>()\[\]{}|\\^`.,;:!?]"  # last char is never sentence punctuation
)
TERM_URL_TRAILING = ".,;:!?"
# Shown rendered rather than as text: WebKit paints all of these.
RENDER_SUFFIXES = (".html", ".htm", ".xhtml", ".svg", ".pdf",
                   ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".ico")
# The ones that are also source you may want to read and edit.
HTML_SUFFIXES = (".html", ".htm", ".xhtml", ".svg")
# Markdown is written to be read as a document, so it opens as one.
MARKDOWN_SUFFIXES = (".md", ".markdown", ".mdown", ".mkd")
# Absolute (or ~-relative) file paths in terminal output, with an optional
# `:line` suffix as compilers and `grep -n` print it. The lookbehind keeps it
# out of the "//" inside a URL and off the tail of a longer word; `3/4` needs
# two components to match, so it does not.
TERM_PATH_PATTERN = (
    # Not inside a word or a URL. A colon only counts as "inside" after an
    # ASCII word character: `https:/`, `host:/`, `C:/`. After anything
    # else -- `文件:/home/...`, as an agent writes in Chinese -- the path
    # starts right after it. ASCII spelled out, because \w in VTE's PCRE2
    # is not the same set as \w in Python's re, which the tests use.
    r"(?<![\w/~.-])(?<![A-Za-z0-9_.~-]:)"
    r"~?/"
    r"(?:[A-Za-z0-9._+@~-]+/)*"
    r"[A-Za-z0-9._+@~-]+"
    r"(?::\d+)?"
)
# Read this much to decide text vs binary. A NUL byte settles it either way
# long before this, so it only has to be big enough to be representative.
PATH_TEXT_PROBE = 8192


def _build_term_path_regex():
    """Compile the path matcher once. None when VTE rejects the pattern."""
    try:
        return Vte.Regex.new_for_match(TERM_PATH_PATTERN, -1, PCRE2_MULTILINE)
    except (GLib.Error, TypeError):
        return None


TERM_PATH_REGEX = _build_term_path_regex()


def _split_path_line(raw):
    """`/a/b.c:42` -> ('/a/b.c', 42). A real file wins over the split."""
    if os.path.exists(os.path.expanduser(raw)):
        return raw, 0
    m = re.search(r":(\d{1,9})$", raw)
    if not m:
        return raw, 0
    base = raw[:m.start()]
    # A `:number` tail is a line number only when what is left is a file we
    # would open as a note. `/dev/ttyUSB0:115200` is a baud rate, and handing
    # a live serial port to the desktop would disturb the port.
    head = os.path.expanduser(base)
    if not (os.path.isfile(head) and _is_text_file(head)):
        return raw, 0
    return base, int(m.group(1))


# What a fold leaves behind. The match ends where it does because the next
# character is a slash or the line ended, so at most one slash stays behind
# -- more than that and this is a different, longer path on screen, not the
# one that was cut. Then tmux's padding out to the right edge, the newline,
# the indent the app aligns its wrap to, and the start of the next line.
_PATH_TAIL = re.compile(
    r"(/?)[ \t]*\n[ \t]*([/A-Za-z0-9._+@~-]+)")
# How many folds to follow: enough for a path several times the width.
PATH_REJOIN_LINES = 3


def _mnemonic_label(text, key):
    """Button text with its shortcut key marked, the way a menu marks one.

    The key is bracketed where the text already has that letter, so the
    reminder costs no width at all: `+ Serial` with S is `+ (S)erial`. A
    key the text does not contain goes on the end instead, `+ tmux` with
    K would be `+ tmux(K)`, and so does a key that is not one letter.
    """
    if not key:
        return text
    if len(key) == 1:
        at = text.lower().find(key.lower())
        if at != -1:
            return "%s(%s)%s" % (text[:at], key.upper(), text[at + 1:])
    return "%s(%s)" % (text, key)


def _rejoin_wrapped_n(screen, raw, exists):
    """_rejoin_wrapped, plus how many line breaks it had to cross.

    The count is what tells a click on the third row of a fold from a
    click on a blank line below it.
    """
    at = screen.find(raw)
    while at != -1:
        joined, tail = raw, screen[at + len(raw):]
        for step in range(1, PATH_REJOIN_LINES + 1):
            m = _PATH_TAIL.match(tail)
            if not m:
                break
            joined += m.group(1) + m.group(2)
            tail = tail[m.end():]
            if exists(joined):
                return joined, step
        at = screen.find(raw, at + 1)
    return raw, 0


def _rejoin_wrapped(screen, raw, exists):
    """Put back a path that an app split across lines, or return it as it was.

    A terminal folds a long line itself and VTE matches straight through the
    fold. An app that wraps its own output writes a real newline instead,
    which ends the match early. Rejoining is only tried on a path that does
    not resolve, and only kept if the result does, so `ERROR in /etc/hosts`
    followed by `retry` keeps meaning /etc/hosts.
    """
    return _rejoin_wrapped_n(screen, raw, exists)[0]


def _is_text_file(path, probe=PATH_TEXT_PROBE):
    """Whether this opens sensibly in a note tab, by looking, not by suffix.

    Extensions miss the files that matter here — Makefile, snweb.cc.init —
    so read the head instead: a NUL byte means binary, and anything that
    decodes as UTF-8 is text.
    """
    try:
        with open(path, "rb") as f:
            chunk = f.read(probe)
    except OSError:
        return False
    if b"\0" in chunk:
        return False
    try:
        chunk.decode("utf-8")
    except UnicodeDecodeError as exc:
        # The probe can cut a multi-byte character in half, but only when it
        # filled up. UTF-8 runs to at most 4 bytes, so in a full probe a break
        # that late is the cut; a short file has no cut, so it is binary.
        if len(chunk) < probe or exc.start < len(chunk) - 4:
            return False
    return True



def _build_term_url_regex():
    """Compile the URL matcher once. None when VTE rejects the pattern."""
    try:
        return Vte.Regex.new_for_match(TERM_URL_PATTERN, -1, PCRE2_MULTILINE)
    except (GLib.Error, TypeError):
        return None


TERM_URL_REGEX = _build_term_url_regex()


def _strip_url_tail(url):
    """Drop punctuation a sentence left on the end of a URL."""
    if not url:
        return None
    return url.rstrip(TERM_URL_TRAILING) or url


def _keep_days_ok(v):
    """A number of days to keep uploads: a whole number, 1..3650."""
    return type(v) is int and 1 <= v <= 3650


def _keep_days(settings):
    v = settings.get("uploads_keep_days")
    return v if _keep_days_ok(v) else 30


UPLOAD_DAY = re.compile(r"\d{4}-\d{2}-\d{2}")


def _upload_days(root):
    """The day folders in the uploads folder: (name, path). Only real
    folders named like a day; a link or anything else is left alone."""
    try:
        names = sorted(os.listdir(root))
    except OSError:
        return []
    out = []
    for name in names:
        path = os.path.join(root, name)
        if UPLOAD_DAY.fullmatch(name) and not os.path.islink(path) and os.path.isdir(path):
            out.append((name, path))
    return out


def _folder_size(path):
    """(bytes, files) under a folder, not following links."""
    total = files = 0
    for d, _subs, names in os.walk(path):
        for n in names:
            try:
                total += os.lstat(os.path.join(d, n)).st_size
            except OSError:
                continue
            files += 1
    return total, files


def _size_label(b):
    """1536 -> "1.5 KB"."""
    for unit, n in (("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10)):
        if b >= n:
            return f"{b / n:.1f} {unit}"
    return f"{b} B"


def uploads_usage(root=None):
    """What the uploads folder holds: {"bytes", "files", "days"}. Files the
    pages upload and Nearby receives, one folder per day."""
    days = _upload_days(root or REMOTE_UPLOAD_DIR)
    total = files = 0
    for _name, path in days:
        b, n = _folder_size(path)
        total, files = total + b, files + n
    return {"bytes": total, "files": files, "days": len(days)}


def uploads_clean(days, root=None, today=None):
    """Delete the day folders more than `days` days old (30: today's folder
    and the 30 before it stay). What went: {"files", "bytes", "days"}."""
    cut = ((today or datetime.date.today()) - datetime.timedelta(days=days)).isoformat()
    gone = {"files": 0, "bytes": 0, "days": 0}
    for name, path in _upload_days(root or REMOTE_UPLOAD_DIR):
        if name >= cut:
            continue
        b, n = _folder_size(path)
        shutil.rmtree(path, ignore_errors=True)
        left_b, left_n = _folder_size(path) if os.path.exists(path) else (0, 0)
        gone["bytes"] += b - left_b
        gone["files"] += n - left_n
        gone["days"] += not os.path.exists(path)
    return gone


def _ai_scopes_on():
    """Whether AI tabs can each start in a systemd scope: systemd-run is
    there and so is a user systemd to ask."""
    run = os.environ.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}"
    return bool(shutil.which("systemd-run")
                and os.path.exists(os.path.join(run, "systemd", "private")))


# Memory pressure (PSI "full avg10": % of time every task waited for memory)
# at which an idle AI tab is put to sleep. systemd-oomd kills a whole scope
# at 50% for 20 s: this acts at a lower mark held for two looks in a row,
# then waits before sleeping the next one (much shorter at urgent pressure
# near 50% so old idle tabs clear out before systemd-oomd fires).
AI_SLEEP_PRESSURE = 20.0
AI_SLEEP_URGENT_PRESSURE = 35.0
AI_SLEEP_POLL_SEC = 5
AI_SLEEP_WAIT_SEC = 30
AI_SLEEP_URGENT_WAIT_SEC = 10


def _mem_pressure():
    """The memory pressure systemd-oomd watches, in %: this user's systemd,
    else the whole machine. None when neither can be read."""
    uid = os.getuid()
    for path in (f"/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/memory.pressure",
                 "/proc/pressure/memory"):
        try:
            with open(path) as f:
                for line in f:
                    if line.startswith("full "):
                        return float(line.split("avg10=")[1].split()[0])
        except (OSError, IndexError, ValueError):
            continue
    return None


def _ai_scope_unit(session):
    """The scope of an AI tab's tmux session, named as ai-scopes names it."""
    return "tabit-%s.scope" % re.sub(r"[^A-Za-z0-9:_.-]", "_", session)


def _tmux_exact(name):
    """A -t target that names exactly this session.

    A bare -t NAME falls back to a prefix match: with "work" gone,
    "-t work" hits "work2". "=NAME:" matches the whole name only, and
    the ":" makes it a valid pane target too.
    """
    return f"={name}:"


def _tmux_sock(name):
    """Socket args for the tmux session `name`.

    ai-*: the tabit socket, or the default one while an older tabit's
    session still runs there; a new one goes on the tabit socket. Any
    other name is the user's own: no args, as before.
    """
    if not (name or "").startswith("ai-"):
        return []
    for sock in (TMUX_AI_SOCKET, TMUX_OLD_SOCKET):
        try:
            if subprocess.run(["tmux", *sock, "has-session", "-t", _tmux_exact(name)],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                              timeout=2).returncode == 0:
                return list(sock)
        except (OSError, subprocess.SubprocessError):
            pass
    return list(TMUX_AI_SOCKET)


def _tmux_lines(args, timeout=2):
    """stdout lines of `tmux ARGS`; [] with no server or on any error."""
    try:
        out = subprocess.run(["tmux", *args], capture_output=True, text=True,
                             timeout=timeout)
    except (OSError, subprocess.SubprocessError):
        return []
    return out.stdout.splitlines() if out.returncode == 0 else []


def _tmux_kill_session(name):
    """Drop one tmux session now; missing session is not an error."""
    try:
        subprocess.run(
            ["tmux", *_tmux_sock(name), "kill-session", "-t", _tmux_exact(name)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=2,
        )
    except (OSError, subprocess.SubprocessError):
        pass


KERMRC = os.path.expanduser("~/senaoenv/kermrc")
CONFIG_DIR = os.path.join(GLib.get_user_config_dir(), "tabit")
SCREEN_SH_PATH = os.path.join(CONFIG_DIR, "screen.sh")
SESSIONS_FILE = os.path.join(CONFIG_DIR, "sessions.json")
KEYS_FILE = os.path.join(CONFIG_DIR, "keys.json")
SETTINGS_FILE = os.path.join(CONFIG_DIR, "settings.json")
# Bot token and chat id live apart from settings.json: that one is
# rewritten on every settings save and is the file someone pastes
# into a bug report. This one is written 0600 and never logged.
TELEGRAM_FILE = os.path.join(CONFIG_DIR, "telegram.json")
# Not a secret: which update we have read, and what we have already
# said. Kept out of the 0600 file so it can be looked at.
TELEGRAM_STATE_FILE = os.path.join(CONFIG_DIR, "telegram-state.json")
# Where an agent writes the answer to a task that came from a phone.
# A file, because the last lines of a terminal are the last lines of
# a redraw, not the answer to anything.
TELEGRAM_REPLY_DIR = os.path.join(CONFIG_DIR, "tg-replies")
AI_LAST_FILE = os.path.join(CONFIG_DIR, "ai_last.json")
AI_CLIS_FILE = os.path.join(CONFIG_DIR, "ai_clis.json")
COMMANDS_FILE = os.path.join(CONFIG_DIR, "commands.json")
CONNECT_LAST_FILE = os.path.join(CONFIG_DIR, "connect_last.json")
# Remote: tabit serves a status page + API on a unix socket, and Tailscale
# Serve publishes it to this user's own devices only (tailnet, HTTPS).
REMOTE_SOCK = os.path.join(GLib.get_user_runtime_dir(), "tabit-remote.sock")
REMOTE_LOCAL_PORT = 47810           # Remote for a browser on this computer, 127.0.0.1 only
LOCAL_COOKIE = "tabit_key"
REMOTE_PAGE = "remote.html"
# Claude and Grok AI tabs report their status through hooks: each event
# writes the state to a file named after the tab, and tabit reads it there
# instead of guessing from the screen. Grok has no per-launch settings
# flag, so its file lives where Grok loads user hooks.
AGENT_HOOK_DIR = os.path.join(GLib.get_user_runtime_dir(), "tabit-agent")
CLAUDE_HOOKS_FILE = os.path.expanduser("~/.local/share/tabit/claude-hooks.json")
# Codex runs this at the end of each turn with a JSON that names its session
# ("thread-id"). Codex 0.166 keeps every session file open in one shared
# daemon, so the tab's own processes no longer show which session is its.
CODEX_NOTIFY_FILE = os.path.expanduser("~/.local/share/tabit/codex-notify.sh")
CODEX_NOTIFY_ARG = 'notify=["%s"]' % CODEX_NOTIFY_FILE
# Claude hands its status line program the account's usage (rate_limits).
# tabit's settings name this one: it keeps the usage per tab, then runs the
# status line the user set in their own settings.json.
CLAUDE_STATUSLINE_FILE = os.path.expanduser("~/.local/share/tabit/claude-statusline.py")
GROK_HOOK_SCRIPT = os.path.expanduser("~/.local/share/tabit/grok_status_hook.py")
# what an unsaved note held when it was closed from the phone without saving
CLOSED_NOTES_DIR = os.path.expanduser("~/.local/share/tabit/closed-notes")
GROK_HOOKS_FILE = os.path.expanduser("~/.grok/hooks/tabit-status.json")
# Claude keeps each folder's sessions here, one <id>.jsonl per session
CLAUDE_PROJECTS_DIR = os.path.join(
    os.path.expanduser(os.environ.get("CLAUDE_CONFIG_DIR") or "~/.claude"),
    "projects")
CLAUDE_DEFAULT_DIR = os.path.dirname(CLAUDE_PROJECTS_DIR)
CLAUDE_DEFAULT_JSON = (os.path.join(CLAUDE_DEFAULT_DIR, ".claude.json")
                       if os.environ.get("CLAUDE_CONFIG_DIR")
                       else os.path.expanduser("~/.claude.json"))
# Extra Claude accounts, one folder each: <name>/config is that account's
# CLAUDE_CONFIG_DIR and <name>/bin/claude runs claude with it. The account
# rides in the CLI path, so a tab keeps it through restarts and tmux.
CLAUDE_ACCOUNTS_DIR = os.path.expanduser("~/.local/share/tabit/claude-accounts")
# What every account shares with the default one: settings, instructions,
# add-ons, and the sessions themselves, so one list shows them all and a
# session can go on under another account. The login, .claude.json and the
# running-session records stay per account.
CLAUDE_SHARED = ("settings.json", "settings.local.json", "CLAUDE.md", "agents",
                 "commands", "skills", "plugins", "hooks", "output-styles",
                 "keybindings.json", ".mcp.json", "projects", "file-history",
                 "plans", "todos", "history.jsonl")
# first-run answers a new account takes over; never the login
CLAUDE_SEED_KEYS = ("hasCompletedOnboarding", "lastOnboardingVersion", "theme",
                    "bypassPermissionsModeAccepted")
# Extra Codex accounts, laid out the same way: <name>/home is that account's
# CODEX_HOME and <name>/bin/codex runs codex with it.
CODEX_DEFAULT_DIR = os.path.expanduser(os.environ.get("CODEX_HOME") or "~/.codex")
CODEX_ACCOUNTS_DIR = os.path.expanduser("~/.local/share/tabit/codex-accounts")
# What a Codex account shares with the default home: settings, instructions,
# add-ons, the program Codex installs for itself (over 400 MB) and the
# sessions, which a tab's chat reads and another account resumes. The login
# and Codex's own databases stay per account.
CODEX_SHARED = ("config.toml", "AGENTS.md", "sessions", "skills", "plugins",
                "packages", "prompts", "rules", "memories", "history.jsonl")
# the page's icons: tab favicon (SVG, and a PNG for Safari), iPhone home
# screen, and the installed app (Chrome, Edge, Android)
# The phone's tabit wears a chat bubble on the corner, so its icon is told
# apart from the desk's.
REMOTE_ICONS = {"/icon.svg": ("tabit-remote.svg", None), "/favicon.png": ("tabit-remote.svg", 32),
                "/apple-touch-icon.png": ("tabit-remote-app.svg", 180),
                "/icon-192.png": ("tabit-remote.svg", 192),       # no backdrop: the
                "/icon-512.png": ("tabit-remote.svg", 512),       # logo is the tile
                "/icon-maskable.png": ("tabit-remote-app.svg", 512)}  # macOS, Android
# lets a browser install the page as an app in its own window
REMOTE_MANIFEST = json.dumps({
    "name": "tabit", "short_name": "tabit", "start_url": "terminal", "scope": "./",
    "display": "standalone", "background_color": "#1a1b26",
    "theme_color": "#1a1b26",
    "icons": [{"src": f"icon-{n}.png", "sizes": f"{n}x{n}", "type": "image/png"}
              for n in (192, 512)]
             # edge to edge: the system rounds it, not a grey tile around it
             + [{"src": "icon-maskable.png", "sizes": "512x512",
                 "type": "image/png", "purpose": "maskable"}]}).encode()
# Tabit Chat: the chat page, the one the address opens, and its own manifest
# so it installs as its own app. The terminal view is at /terminal.
REMOTE_CHAT_PAGE = "chat.html"
REMOTE_SETTINGS_JS = "settings.js"             # the Settings sheet of both pages
REMOTE_CHAT_MANIFEST = json.dumps({
    "name": "tabit chat", "short_name": "chat", "start_url": "./", "scope": "./",
    "display": "standalone", "background_color": "#1a1b26",
    "theme_color": "#1a1b26",
    "icons": [{"src": f"icon-{n}.png", "sizes": f"{n}x{n}", "type": "image/png"}
              for n in (192, 512)]}).encode()
REMOTE_PUSH_EVERY = 10       # /api/events checks for a change this often (s)
# A phone that drops off the network (airplane mode, out of range) leaves
# its stream open on our side until TCP gives up, which can take many
# minutes. Keep the newest few and close the oldest instead of piling up.
REMOTE_MAX_STREAMS = 8
# Files the page may open (Settings > Remote > Allow opening files): under
# home or /tmp, a known document/image type, small, and never a secret.
REMOTE_FILE_MAX = 8 * 1024 * 1024
# Uploads from the page (for an agent to read by path): one folder, per day.
REMOTE_UPLOAD_DIR = os.path.expanduser("~/.local/share/tabit/uploads")
REMOTE_UPLOAD_MAX = 25 * 1024 * 1024
REMOTE_FILE_TEXT = {
    ".md", ".markdown", ".txt", ".log", ".json", ".yaml", ".yml", ".toml",
    ".ini", ".cfg", ".conf", ".csv", ".xml", ".diff", ".patch", ".sql",
    ".py", ".sh", ".c", ".h", ".cc", ".cpp", ".hpp", ".js", ".ts", ".go",
    ".rs", ".java", ".lua", ".mk", ".cmake", ".html", ".htm"}
REMOTE_FILE_IMAGE = {".png": "image/png", ".jpg": "image/jpeg",
                     ".jpeg": "image/jpeg", ".gif": "image/gif",
                     ".webp": "image/webp",
                     # may hold a script: safe only under _file_send's sandbox CSP
                     ".svg": "image/svg+xml"}
REMOTE_FILE_DENY_DIRS = {".ssh", ".gnupg", ".password-store", ".aws", ".codex",
                         ".kube", ".docker", ".mozilla", ".thunderbird",
                         "keyrings", ".pki"}
# app folders under ~/.config that hold tokens (gh, rclone, gcloud ...)
REMOTE_FILE_DENY_CONFIG = {"gh", "rclone", "gcloud", "hub", "op", "doctl",
                           "github-copilot", "Bitwarden CLI"}
REMOTE_FILE_DENY_NAMES = re.compile(
    r"(^\.env(\..*)?$|^id_(rsa|dsa|ecdsa|ed25519)|\.(key|pem|p12|pfx|kdbx|"
    r"keystore|jks)$|^\.netrc$|^\.git-credentials$|^\.pgpass$|^telegram\.json$|"
    r"credentials|secret|passw|tokens?\b|\bauth\b)", re.IGNORECASE)
SSH_TOOL_DIR = os.path.expanduser("~/senao-tools/ssh_tool")
SSH_TOOL_CONNECT_SH = os.path.join(SSH_TOOL_DIR, "connect.sh")
SSH_TOOL_CONNECT_PY = os.path.join(SSH_TOOL_DIR, "connect.py")
HAS_SSH_TOOL = os.path.isdir(SSH_TOOL_DIR) and (os.path.isfile(SSH_TOOL_CONNECT_SH) or os.path.isfile(SSH_TOOL_CONNECT_PY))
# quick commands shown in the terminal bottom bar (user-editable; empty
# by default — add your own from the bar's edit button)
DEFAULT_COMMANDS = []
# tab-group colors (names match the .group-bar.grp-* CSS classes):
# 13 classic named colors kept for compatibility, plus 64 6-bit RGB colors
# (2 bits per channel, lifted for readability on dark sidebars) = 77 groups.
GROUP_BASE_COLORS = {
    "red": "#f7768e",
    "orange": "#ff9e64",
    "yellow": "#e0af68",
    "green": "#9ece6a",
    "teal": "#1abc9c",
    "cyan": "#7dcfff",
    "blue": "#7aa2f7",
    "indigo": "#c0caf5",
    "purple": "#9d7cd8",
    "pink": "#f38ba8",
    "gray": "#a9b1d6",
    "white": "#ffffff",
    "brown": "#d19a66",
}
_GROUP_RGB_LEVELS = (0x68, 0x98, 0xC8, 0xF8)
GROUP_RGB_COLORS = {
    f"rgb{r}{g}{b}": (
        f"#{_GROUP_RGB_LEVELS[r]:02x}"
        f"{_GROUP_RGB_LEVELS[g]:02x}"
        f"{_GROUP_RGB_LEVELS[b]:02x}"
    )
    for r in range(4) for g in range(4) for b in range(4)
}
GROUP_COLOR_HEX = {**GROUP_BASE_COLORS, **GROUP_RGB_COLORS}
GROUP_COLORS = list(GROUP_COLOR_HEX.keys())


def _group_color_is_light(color):
    """Return True when a light group color needs dark foreground text."""
    hx = GROUP_COLOR_HEX.get(color, "")
    if len(hx) != 7 or not hx.startswith("#"):
        return False
    r, g, b = int(hx[1:3], 16), int(hx[3:5], 16), int(hx[5:7], 16)
    return (0.299 * r + 0.587 * g + 0.114 * b) >= 200


def _group_color_label(color):
    """Human-readable label for a group colour key."""
    if color in GROUP_RGB_COLORS:
        return GROUP_RGB_COLORS[color].upper()
    return color.capitalize() if color else ""


def _group_label(color, names=None):
    """Display name for a group colour: its custom name, or a readable label."""
    if not color:
        return ""
    return (names.get(color) if names else None) or _group_color_label(color)


def _build_group_color_css():
    """Generate CSS rules for all classic and 6-bit RGB group colors."""
    bars, headers, dots, menus = [], [], [], []
    for name, hx in GROUP_COLOR_HEX.items():
        r, g, b = int(hx[1:3], 16), int(hx[3:5], 16), int(hx[5:7], 16)
        lum = 0.299 * r + 0.587 * g + 0.114 * b
        if lum < 130:
            tr, tg, tb = (min(255, int(v + (255 - v) * 0.35)) for v in (r, g, b))
            text_hx = f"#{tr:02x}{tg:02x}{tb:02x}"
        else:
            text_hx = hx
        bars.append(f".group-bar.grp-{name} {{ background-color: {hx}; }}")
        headers.append(
            f".sidebar row.group-header.grp-{name} {{ background: rgba({r}, {g}, {b}, 0.08); }}\n"
            f".sidebar row.group-header.grp-{name}:hover {{ background: rgba({r}, {g}, {b}, 0.15); }}\n"
            f".sidebar row.group-header.grp-{name} .group-name,\n"
            f".sidebar row.group-header.grp-{name} .group-chevron,\n"
            f".sidebar row.group-header.grp-{name} .group-count {{ color: {text_hx}; }}"
        )
        dots.append(f".group-dot.grp-{name} {{ background-color: {hx}; }}")
        menus.append(
            f"menuitem.grp-menu-item.grp-{name} "
            f"{{ background-color: rgba({r}, {g}, {b}, 0.08); color: {text_hx}; }}"
        )
    return "\n".join(bars), "\n".join(headers), "\n".join(dots), "\n".join(menus)
COLOR_SCHEMES = {
    "tokyo-night": {
        "name": "Tokyo Night",
        "bg": "#101016",
        "fg": "#c0c5d0",
        "sidebar_bg": "#15151c",
        "border": "#2c2c38",
        "accent": "#7aa2f7",
        "selection": "rgba(122,162,247,0.18)",
        "hover": "rgba(255,255,255,0.11)",
        "text": "#d5d5df",
        "subtext": "#7a7a88",
        "slider_bg": "#565f89",
        "slider_hover": "#7aa2f7",
        "slider_active": "#89b4ff",
        "adder_bg": "#0e0e14",
        "palette": (
            "#15151c", "#f7768e", "#9ece6a", "#e0af68",
            "#89dceb", "#bb9af7", "#7dcfff", "#c0caf5",
            "#565f89", "#f7768e", "#9ece6a", "#e0af68",
            "#89dceb", "#bb9af7", "#7dcfff", "#c0caf5",
        ),
    },
    "catppuccin-mocha": {
        "name": "Catppuccin Mocha",
        "bg": "#1e1e2e",
        "fg": "#cdd6f4",
        "sidebar_bg": "#181825",
        "border": "#313244",
        "accent": "#89b4fa",
        "selection": "rgba(137,180,250,0.18)",
        "hover": "rgba(255,255,255,0.11)",
        "text": "#cdd6f4",
        "subtext": "#a6adc8",
        "slider_bg": "#45475a",
        "slider_hover": "#89b4fa",
        "slider_active": "#b4befe",
        "adder_bg": "#11111b",
        "palette": (
            "#45475a", "#f38ba8", "#a6e3a1", "#f9e2af",
            "#89b4fa", "#cba6f7", "#94e2d5", "#bac2de",
            "#585b70", "#f38ba8", "#a6e3a1", "#f9e2af",
            "#89b4fa", "#cba6f7", "#94e2d5", "#a6adc8",
        ),
    },
    "gruvbox-dark": {
        "name": "Gruvbox Dark",
        "bg": "#282828",
        "fg": "#ebdbb2",
        "sidebar_bg": "#1d2021",
        "border": "#3c3836",
        "accent": "#fe8019",
        "selection": "rgba(254,128,25,0.18)",
        "hover": "rgba(255,255,255,0.11)",
        "text": "#ebdbb2",
        "subtext": "#a89984",
        "slider_bg": "#504945",
        "slider_hover": "#fe8019",
        "slider_active": "#fabd2f",
        "adder_bg": "#141617",
        "palette": (
            "#282828", "#cc241d", "#98971a", "#d79921",
            "#458588", "#b16286", "#689d6a", "#a89984",
            "#928374", "#fb4934", "#b8bb26", "#fabd2f",
            "#83a598", "#d3869b", "#8ec07c", "#ebdbb2",
        ),
    },
    "nord": {
        "name": "Nord",
        "bg": "#2e3440",
        "fg": "#eceff4",
        "sidebar_bg": "#242933",
        "border": "#3b4252",
        "accent": "#88c0d0",
        "selection": "rgba(136,192,208,0.18)",
        "hover": "rgba(255,255,255,0.11)",
        "text": "#eceff4",
        "subtext": "#d8dee9",
        "slider_bg": "#4c566a",
        "slider_hover": "#88c0d0",
        "slider_active": "#81a1c1",
        "adder_bg": "#1d212a",
        "palette": (
            "#3b4252", "#bf616a", "#a3be8c", "#ebcb8b",
            "#81a1c1", "#b48ead", "#88c0d0", "#e5e9f0",
            "#4c566a", "#bf616a", "#a3be8c", "#ebcb8b",
            "#81a1c1", "#b48ead", "#8fbcbb", "#eceff4",
        ),
    },
    "one-dark": {
        "name": "One Dark",
        "bg": "#21252b",
        "fg": "#abb2bf",
        "sidebar_bg": "#1e2227",
        "border": "#181a1f",
        "accent": "#61afef",
        "selection": "rgba(97,175,239,0.18)",
        "hover": "rgba(255,255,255,0.11)",
        "text": "#abb2bf",
        "subtext": "#5c6370",
        "slider_bg": "#3e4451",
        "slider_hover": "#61afef",
        "slider_active": "#528bff",
        "adder_bg": "#181a1f",
        "palette": (
            "#1e2227", "#e06c75", "#98c379", "#d19a66",
            "#61afef", "#c678dd", "#56b6c2", "#abb2bf",
            "#5c6370", "#e06c75", "#98c379", "#d19a66",
            "#61afef", "#c678dd", "#56b6c2", "#ffffff",
        ),
    },
    "solarized-dark": {
        "name": "Solarized Dark",
        "bg": "#002b36",
        "fg": "#839496",
        "sidebar_bg": "#00212b",
        "border": "#073642",
        "accent": "#268bd2",
        "selection": "rgba(38,139,210,0.18)",
        "hover": "rgba(255,255,255,0.11)",
        "text": "#839496",
        "subtext": "#586e75",
        "slider_bg": "#073642",
        "slider_hover": "#268bd2",
        "slider_active": "#2aa198",
        "adder_bg": "#001b22",
        "palette": (
            "#073642", "#dc322f", "#859900", "#b58900",
            "#268bd2", "#d33682", "#2aa198", "#eee8d5",
            "#002b36", "#cb4b16", "#586e75", "#657b83",
            "#839496", "#6c71c4", "#93a1a1", "#fdf6e3",
        ),
    },
}

def get_theme_colors(theme_key):
    return COLOR_SCHEMES.get(theme_key, COLOR_SCHEMES["tokyo-night"])

def get_theme_css(theme_key):
    s = get_theme_colors(theme_key)
    settings = Tabit._load_settings()
    ui_sz = min(24, max(6, int(settings.get("ui_font_size", 10))))
    sz_sub = max(6, ui_sz - 2)
    sz_btn = max(7, ui_sz - 1)
    grp_bar_css, grp_hdr_css, grp_dot_css, grp_menu_css = _build_group_color_css()
    css_text = f"""
.sidebar {{ background-color: {s['sidebar_bg']}; border-right: 1px solid {s['border']}; }}
.sidebar.sidebar-on-right {{
    border-right: none;
    border-left: 1px solid {s['border']};
}}
.sidebar.sidebar-on-center {{
    border-left: 1px solid {s['border']};
    border-right: 1px solid {s['border']};
}}
.sidebar list {{ background: transparent; }}
/* kill GTK/Yaru focus ring (often orange) on click; keep :selected style */
.sidebar list:focus,
.sidebar list:focus-within,
.sidebar row:focus,
.sidebar row:focus-within,
.sidebar row:selected:focus,
.sidebar eventbox:focus {{
    outline: none;
    outline-width: 0;
    outline-offset: 0;
    -gtk-outline-radius: 0;
    box-shadow: none;
}}
.sidebar row {{ border-radius: 6px; border-left: 3px solid transparent;
               padding: 4px 6px 4px 4px; color: {s['text']};
               outline: none; outline-width: 0; }}
.sidebar row label {{ font-size: {ui_sz}pt; }}
.sidebar row:hover {{ background: {s['hover']}; }}
.sidebar row:selected {{ background: {s['selection']};
                        border-left-color: {s['accent']}; color: #ffffff;
                        outline: none; box-shadow: none; }}
.sidebar row.dead label {{ color: {s['subtext']}; }}
.sidebar row.dragging {{ opacity: 0.35; }}
.sidebar row.drop-into {{ box-shadow: inset 0 0 0 2px {s['accent']}; }}
.sidebar row.drop-above {{ box-shadow: inset 0 3px 0 0 {s['accent']}; }}
.sidebar row.drop-below {{ box-shadow: inset 0 -3px 0 0 {s['accent']}; }}
.sidebar row.marked {{ box-shadow: inset 0 0 0 2px {s['accent']}; }}
.drag-ghost {{
    background-color: {s['sidebar_bg']};
    border: 1px solid {s['accent']};
    border-radius: 6px;
    padding: 4px 10px 4px 4px;
    opacity: 0.92;
}}
.drag-ghost label {{ font-size: {ui_sz}pt; color: {s['text']}; }}
.group-bar {{ background-color: transparent; border-radius: 2px; }}
{grp_bar_css}
.sidebar row.group-header {{ border-radius: 6px; padding: 4px 6px 4px 4px; margin-bottom: 2px; }}
/* Only name/chevron/count use group tint — never AI status glyphs/numbers */
.sidebar row.group-header .group-name,
.sidebar row.group-header .group-chevron,
.sidebar row.group-header .group-count {{ font-size: {sz_sub}pt; font-weight: 600; }}

{grp_hdr_css}

/* Selected row: title chrome → white; agent status keeps status colors below */
.sidebar row:selected label,
.sidebar row:selected .group-chevron,
.sidebar row:selected .group-count,
.sidebar row:selected.group-header .group-name,
.sidebar row:selected.group-header .group-chevron,
.sidebar row:selected.group-header .group-count {{
    color: #ffffff;
}}
.group-dot {{ border-radius: 50%; }}
{grp_dot_css}
.sidebar row .close {{ opacity: 0; }}
.sidebar row:hover .close, .sidebar row:selected .close {{ opacity: 1; }}
.sidebar button {{ background: transparent; border: none; border-radius: 6px;
                  padding: 3px 6px; color: {s['subtext']}; }}
.sidebar button:hover {{ color: #ffffff; background: {s['hover']}; }}
.ic-shell   {{ color: #9ece6a; }}
.ic-serial  {{ color: #7dcfff; }}
.ic-note    {{ color: #e0af68; }}
.ic-command {{ color: #f7768e; }}
.ic-tmux    {{ color: #bb9af7; }}
.ic-connect {{ color: #73daca; }}
.session-sub {{ color: {s['subtext']}; font-size: {sz_sub}pt; }}
.activity {{ color: {s['accent']}; font-size: {sz_sub}pt; }}
/* herdr-like agent state icons on AI tabs (screen-heuristic) */
.agent-status {{ margin-left: 2px; -gtk-icon-style: symbolic; }}
/* bold glyphs for ? / check / cross — match play/pause visual weight */
.agent-status-glyph {{
    margin-left: 2px;
    font-size: 12pt;
    font-weight: 800;
    min-width: 1.1em;
}}
/* Status palette — same on tab rows, peeks, and group-header aggregates.
   High specificity so group tint / :selected white do not override. */
.agent-status.working, .agent-status-glyph.working,
.sidebar row .agent-status.working, .sidebar row .agent-status-glyph.working,
.sidebar row:selected .agent-status.working,
.sidebar row:selected .agent-status-glyph.working,
.sidebar row.group-header .agent-status.working,
.sidebar row.group-header .agent-status-glyph.working,
.sidebar row:selected.group-header .agent-status.working,
.sidebar row:selected.group-header .agent-status-glyph.working,
.ai-peek .agent-status.working, .ai-peek .agent-status-glyph.working {{
    color: #7aa2f7;
}}
.agent-status.blocked, .agent-status-glyph.blocked,
.sidebar row .agent-status.blocked, .sidebar row .agent-status-glyph.blocked,
.sidebar row:selected .agent-status.blocked,
.sidebar row:selected .agent-status-glyph.blocked,
.sidebar row.group-header .agent-status.blocked,
.sidebar row.group-header .agent-status-glyph.blocked,
.sidebar row:selected.group-header .agent-status.blocked,
.sidebar row:selected.group-header .agent-status-glyph.blocked,
.ai-peek .agent-status.blocked, .ai-peek .agent-status-glyph.blocked {{
    color: #f7768e;
}}
.agent-status.idle, .agent-status-glyph.idle,
.sidebar row .agent-status.idle, .sidebar row .agent-status-glyph.idle,
.sidebar row:selected .agent-status.idle,
.sidebar row:selected .agent-status-glyph.idle,
.sidebar row.group-header .agent-status.idle,
.sidebar row.group-header .agent-status-glyph.idle,
.sidebar row:selected.group-header .agent-status.idle,
.sidebar row:selected.group-header .agent-status-glyph.idle,
.ai-peek .agent-status.idle, .ai-peek .agent-status-glyph.idle {{
    color: #9ece6a;
}}
.agent-status.ready, .agent-status-glyph.ready,
.sidebar row .agent-status.ready, .sidebar row .agent-status-glyph.ready,
.sidebar row:selected .agent-status.ready,
.sidebar row:selected .agent-status-glyph.ready,
.sidebar row.group-header .agent-status.ready,
.sidebar row.group-header .agent-status-glyph.ready,
.sidebar row:selected.group-header .agent-status.ready,
.sidebar row:selected.group-header .agent-status-glyph.ready,
.ai-peek .agent-status.ready, .ai-peek .agent-status-glyph.ready {{
    color: #e0af68;
}}
.agent-status.subagents, .agent-status-glyph.subagents,
.sidebar row .agent-status.subagents, .sidebar row .agent-status-glyph.subagents,
.sidebar row:selected .agent-status.subagents,
.sidebar row:selected .agent-status-glyph.subagents,
.sidebar row.group-header .agent-status.subagents,
.sidebar row.group-header .agent-status-glyph.subagents,
.sidebar row:selected.group-header .agent-status.subagents,
.sidebar row:selected.group-header .agent-status-glyph.subagents,
.ai-peek .agent-status.subagents, .ai-peek .agent-status-glyph.subagents {{
    color: #bb9af7;
}}
.agent-status.done, .agent-status-glyph.done,
.agent-status.exited, .agent-status-glyph.exited,
.sidebar row .agent-status.done, .sidebar row .agent-status-glyph.done,
.sidebar row .agent-status.exited, .sidebar row .agent-status-glyph.exited {{
    color: #a9b1d6;
}}
.agent-status.unknown, .agent-status-glyph.unknown {{ color: {s['subtext']}; }}
/* off-viewport AI peeks (overlay) + collapsed group header aggregates.
   Right-aligned like per-tab agent status icons. */
/* In-app notification popups, stacked at the foot of the tab list. Shaped like the
   tab row they are about -- the group's own colour bar, the same status
   glyph -- so one reads as the tab list leaning out over the terminal
   rather than as a second widget with a vocabulary of its own. The surface
   is the sidebar's for the same reason; the shadow is what lifts it off a
   terminal whose background is nearly the same tone. */
.ai-toast {{
    background-color: {s['sidebar_bg']};
    border: 1px solid {s['border']};
    border-radius: 6px;
    padding: 6px;
    min-width: 260px;
    box-shadow: 0 8px 28px rgba(0, 0, 0, 0.72);
}}
/* The tinted hover goes on the button inside, which is painted over the
   card's own opaque surface -- on the card itself an rgba() tint would
   let the terminal text underneath show through. */
.ai-toast-open {{
    padding: 0;
    min-width: 0;
    min-height: 0;
    background-image: none;
    background-color: transparent;
    border: none;
    box-shadow: none;
    text-shadow: none;
    border-radius: 4px;
}}
.ai-toast-open:hover {{ background-color: {s['hover']}; }}
.ai-toast .ai-toast-title {{ color: {s['text']}; }}
.ai-toast .ai-toast-group,
.ai-toast .ai-toast-state {{
    font-size: {sz_sub}pt;
    font-weight: 600;
    color: {s['subtext']};
}}
/* The same colours the glyph beside them already uses, from the
   .agent-status-glyph rules above: amber for ready, red for blocked,
   purple for background.
   Not the green -- that one is idle, a different thing entirely. */
.ai-toast-ready .ai-toast-state {{ color: #e0af68; }}
.ai-toast-blocked .ai-toast-state {{ color: #f7768e; }}
.ai-toast-background .ai-toast-state {{ color: #bb9af7; }}
.ai-toast .ai-toast-time {{
    font-size: {sz_sub}pt;
    color: {s['subtext']};
}}
.ai-toast-close {{
    padding: 2px;
    min-width: 0;
    min-height: 0;
    color: {s['subtext']};
}}
.ai-toast-close:hover {{ color: {s['text']}; }}
/* Sits above the stack, so it reads as a control over them rather than
   as one more popup. Quiet until pointed at: it is never the thing the
   notification is for. */
.ai-toast-clear {{
    font-size: {sz_sub}pt;
    padding: 1px 8px;
    min-width: 0;
    min-height: 0;
    color: {s['subtext']};
    background-color: {s['sidebar_bg']};
    border: 1px solid {s['border']};
    border-radius: 10px;
    box-shadow: 0 4px 14px rgba(0, 0, 0, 0.6);
}}
.ai-toast-clear:hover {{
    color: {s['text']};
    background-color: {s['border']};
}}
.ai-peek {{
    background-color: {s['sidebar_bg']};
    padding: 2px 6px 2px 8px;
    min-height: 20px;
    border-radius: 4px;
    margin: 2px 4px;
}}
.ai-peek-top {{
    border: 1px solid {s['border']};
}}
.ai-peek-bottom {{
    border: 1px solid {s['border']};
}}
.ai-peek-arrow {{
    color: {s['subtext']};
    font-size: {sz_sub}pt;
    margin-right: 2px;
}}
.ai-peek-slot {{
    margin-left: 2px;
    font-size: 11pt;
    font-weight: 800;
}}
.ai-peek-slot:hover {{ opacity: 0.85; }}
/* docked summary of every AI tab, at the foot of the sidebar */
.ai-statusbar {{
    border-top: 1px solid {s['border']};
    padding: 3px 6px;
}}
.ai-statusbar-clock {{
    color: {s['subtext']};
    font-size: {sz_sub}pt;
}}
.group-ai-summary {{
    margin-left: 4px;
    margin-right: 2px;
}}
.group-ai-summary .agent-status-glyph {{
    margin-left: 2px;
    font-size: 11pt;
    font-weight: 800;
}}
.group-ai-summary .agent-status {{
    margin-left: 2px;
}}
.adder {{ background-color: {s['adder_bg']}; border-top: 1px solid {s['border']};
         padding-top: 4px; }}
.adder button {{ padding: 4px 8px; font-size: {sz_btn}pt; color: {s['subtext']}; }}
.adder button:hover {{ color: #ffffff; background: {s['hover']}; }}
.section {{ color: {s['subtext']}; font-size: {sz_sub}pt; font-weight: 600;
           padding: 12px 8px 3px 8px; }}
.sidebar eventbox {{ background-color: transparent; }}
.note-tools {{ background-color: {s['sidebar_bg']}; border-top: 1px solid {s['border']};
              padding: 4px 6px; }}
.note-tools button {{ padding: 2px 8px; font-size: {sz_btn}pt; }}
.cmd-bar {{ background-color: {s['sidebar_bg']}; border-top: 1px solid {s['border']};
           padding: 4px 6px; }}
.cmd-bar button {{ padding: 2px 10px; font-size: {sz_btn}pt; }}
/* scrollers that let the two button bars shrink below their natural width */
.cmd-bar-scroll, .cmd-bar-scroll viewport,
.note-tools-scroll, .note-tools-scroll viewport {{
    background-color: {s['sidebar_bg']}; }}
paned > separator {{
    min-width: 2px;
    padding: 0;
    margin: 0;
    background-image: none;
    background-color: transparent;
}}
/* content L|R split: drag handle between panes */
paned.content-split > separator {{
    min-width: 6px;
    background-color: {s['border']};
}}
paned.content-split > separator:hover {{
    background-color: {s['accent']};
}}
/* Inset ring so focus chrome does not steal allocation from VTE */
.pane-frame {{
    border: none;
    box-shadow: inset 0 0 0 1px transparent;
}}
/* When split is on, both panes show a dim edge; focused is bright accent */
.pane-frame.pane-split {{
    box-shadow: inset 0 0 0 1px {s['border']};
}}
.pane-frame.pane-focused {{
    box-shadow: inset 0 0 0 3px {s['accent']};
}}
.pane-header {{
    background-color: {s['sidebar_bg']};
    border-bottom: 1px solid {s['border']};
    padding: 0 4px 0 6px;
    min-height: 16px;
}}
.pane-header label {{
    font-size: 8pt;
    font-weight: 600;
    color: {s['subtext']};
}}
.pane-header.pane-header-focused {{
    background-color: {s['selection']};
    border-bottom-color: {s['accent']};
}}
.pane-header.pane-header-focused label {{
    color: #ffffff;
}}
.pane-close {{
    padding: 0 1px;
    min-width: 16px;
    min-height: 16px;
}}
/* Compact L/R after the tab icon when content split is on */
.pin-badge {{
    font-size: 7pt;
    font-weight: 700;
    margin: 0 1px 0 0;
    padding: 0;
    min-width: 0.85em;
    opacity: 0.95;
}}
.pin-badge.pin-L {{ color: {s['subtext']}; }}
.pin-badge.pin-R {{ color: {s['accent']}; }}
scrollbar.term-scroll {{
    background-color: {s['bg']};
    border-left: 1px solid {s['border']};
}}
scrollbar.term-scroll trough {{ background-color: transparent; border: none; }}
scrollbar.term-scroll slider {{
    background-color: {s['slider_bg']};
    border-radius: 7px;
    min-width: 9px;
    min-height: 40px;
    margin: 2px;
}}
scrollbar.term-scroll slider:hover {{ background-color: {s['slider_hover']}; }}
scrollbar.term-scroll slider:active {{ background-color: {s['slider_active']}; }}
.color-swatch,
.color-swatch:focus,
.color-swatch:focus:active {{
    background: transparent;
    border: none;
    border-radius: 50%;
    padding: 0;
    margin: 2px 4px;
    outline: none;
    outline-width: 0;
    box-shadow: none;
}}
.color-swatch:hover {{
    opacity: 0.8;
}}
.in-use-badge {{
    background-color: #ffffff;
    border: 1px solid #101016;
    border-radius: 50%;
    margin-top: -1px;
    margin-right: -1px;
}}
.swatch-check {{
    font-size: 10pt;
    font-weight: 900;
    color: #ffffff;
    text-shadow: 0px 1px 2px rgba(0, 0, 0, 0.7);
    margin: 0;
    padding: 0;
}}
.swatch-check.dark-text {{
    color: #111111;
    text-shadow: none;
}}
{grp_menu_css}
menuitem.grp-menu-item:hover {{ background-color: {s['selection']}; color: #ffffff; }}
.group-dot.grp-none {{ background-color: rgba(255, 255, 255, 0.12); border: 1px dashed rgba(255, 255, 255, 0.4); }}
"""
    return css_text.encode("utf-8")

CSS_PROVIDER = Gtk.CssProvider()

# (action_id, label, default GTK accelerator string, group)
# The group is the section header in the Shortcuts dialog and fixes the order
# there. Entries of one group stay adjacent; _key_action_groups relies on it.
KEY_ACTIONS = (
    ("new_shell", "New terminal", "<Primary><Shift>t", "New session"),
    ("new_serial", "New serial", "<Primary><Shift>s", "New session"),
    ("new_ai", "New AI session", "<Primary><Shift>a", "New session"),
    ("new_note", "New note", "<Primary><Shift>n", "New session"),
    ("new_connect", "New connect", "<Primary><Shift>e", "New session"),
    ("new_command", "New command", "<Primary><Shift>d", "New session"),
    ("new_tmux", "New tmux", "<Primary><Shift>m", "New session"),

    ("close_session", "Close session", "<Primary><Shift>w", "Session"),
    ("rename_session", "Rename session", "F2", "Session"),
    ("prev_session", "Previous session", "<Primary>Page_Up", "Session"),
    ("next_session", "Next session", "<Primary>Page_Down", "Session"),

    ("move_tab_up", "Move tab up", "<Primary><Shift>Page_Up", "Order & groups"),
    ("move_tab_down", "Move tab down", "<Primary><Shift>Page_Down",
     "Order & groups"),
    ("move_group_up", "Move group up", "<Primary><Alt><Shift>Page_Up",
     "Order & groups"),
    ("move_group_down", "Move group down", "<Primary><Alt><Shift>Page_Down",
     "Order & groups"),
    # Ctrl+Alt+G: fold/unfold the group of the focused tab or header
    ("toggle_group_collapse", "Toggle group collapse", "<Primary><Alt>g",
     "Order & groups"),
    ("group_session", "Group session", "<Primary>g", "Order & groups"),
    ("ungroup_session", "Ungroup session", "<Primary><Shift>g",
     "Order & groups"),

    # Left|right content split (primary list selection | pinned right)
    ("toggle_split", "Toggle right pane", "<Primary><Alt>r", "Split panes"),
    # Ctrl+Tab: free in tabit; not a desktop-wide Linux shortcut (Alt+Tab is).
    # Browsers use it only when focused; VTE does not reserve it.
    ("focus_other_pane", "Focus other pane / last tab",
     "<Primary>Tab", "Split panes"),
    # Swap left/right content. Avoid Ctrl+Shift+Tab (Claude Code and many IDEs).
    ("swap_panes", "Swap left/right panes", "<Primary><Alt>w", "Split panes"),
    ("pin_right_pane", "Pin session to right pane", "<Primary><Alt>p",
     "Split panes"),

    ("save_note", "Save note", "<Primary>s", "Note"),
    ("note_b64_enc", "Note: Base64 encode", "<Primary><Alt>b", "Note"),
    ("note_b64_dec", "Note: Base64 decode", "<Primary><Alt><Shift>b", "Note"),
    ("note_json_fmt", "Note: JSON format", "<Primary><Alt>j", "Note"),
    ("note_preview", "Note: Markdown preview", "<Primary><Alt>m", "Note"),
    ("note_yaml_browser", "Note: YAML browser", "<Primary><Alt>y", "Note"),

    ("term_find", "Terminal: Find text", "<Primary><Shift>f", "Find"),
    ("note_find", "Note: Find text", "<Primary>f", "Find"),
    ("note_find_next", "Note: Find next", "F3", "Find"),
    ("note_find_prev", "Note: Find previous", "<Shift>F3", "Find"),

    ("copy", "Copy", "<Primary><Shift>c", "Clipboard"),
    ("paste", "Paste", "<Primary><Shift>v", "Clipboard"),
)


def _key_action_groups():
    """KEY_ACTIONS bucketed by group, in declaration order."""
    groups = []
    for action, label, default, group in KEY_ACTIONS:
        if not groups or groups[-1][0] != group:
            groups.append((group, []))
        groups[-1][1].append((action, label, default))
    return groups


def _split_key_groups(groups):
    """Split groups into two dialog columns with the evenest row counts.

    A group costs a header row plus its shortcuts and never straddles the
    columns — keeping it whole is the whole point of grouping them.
    """
    rows = [1 + len(items) for _name, items in groups]
    total = sum(rows)
    best, best_diff = 1, None
    for i in range(1, len(groups)):
        left = sum(rows[:i])
        diff = abs(left - (total - left))
        if best_diff is None or diff < best_diff:
            best, best_diff = i, diff
    return groups[:best], groups[best:]

DEFAULT_KEYS = {a: d for a, _label, d, _group in KEY_ACTIONS}
MOD_MASK = (Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.SHIFT_MASK |
            Gdk.ModifierType.MOD1_MASK | Gdk.ModifierType.SUPER_MASK |
            Gdk.ModifierType.META_MASK)

DEFAULT_SETTINGS = {
    "theme": "tokyo-night",
    "note_wrap": True,
    "shell_inherit_cwd": False,  # new shell opens in the focused tab's path
    "ai_notify": True,           # desktop popup when an agent wants you
    "ai_sleep_on_pressure": True,  # memory low: idle AI tabs sleep, longest idle first
    "ai_notify_urgency": "critical",  # critical | normal | low
    "telegram_enabled": False,   # also send the same news to a Telegram bot
    "telegram_when": "away",     # away | always
    "telegram_reply": False,     # answer /status from the phone
    "telegram_quote": False,     # put the agent's own last lines in it
    "telegram_ask_file": True,   # a task asks the agent to write its answer
    "remote_enabled": False,     # serve the status page to my Tailscale devices
    "remote_send": False,        # ...and let that page type into AI tabs
    "remote_files": False,       # ...and open files under home and /tmp
    "uploads_auto_clean": False,  # delete uploads older than uploads_keep_days
    "uploads_keep_days": 30,      # ...hourly, when on
    "ai_fresh_on_restore": False,  # +AI default: tab starts fresh after restart
    "ai_use_tmux": True,           # +AI dialog: run inside tmux (can uncheck)
    "ai_claude_bypass": False,     # +AI: launch claude with --dangerously-skip-permissions
    "group_names": {},             # tab-group color -> display name
    "collapsed_groups": [],        # group colors whose member tabs are hidden
    # refresh herdr agent-detection TOMLs from herdr.dev (~daily)
    "agent_manifest_check": True,
    # content split: primary (left) + pinned secondary (right)
    "split_enabled": False,
    "split_pos": 0,                # content paned divider; 0 = half
    "split_right_label": "",       # match restored session title_text
    "split_right_sub": "",
    "split_right_icon": "",
    # tab list placement: left | right | center (center only when split on)
    "sidebar_position": "left",
    "ui_font_size": 10,
    "term_font": "Monospace",
    "term_font_size": 12,
    # VTE cell-height multiplier.  A taller cell creates vertical breathing
    # room while keeping glyphs, cursor, selection, and terminal rows aligned.
    "term_line_spacing": 1.20,
    "update_channel": "stable",
}


def _write_json(path, obj, mode=None):
    """Write JSON so a crash halfway never leaves a half file: a new file
    next to it, then one rename over the old one. mode=0o600 for a file
    that holds a password (the new file would get the umask's mode)."""
    path = os.path.realpath(path)   # a link to a dotfiles copy stays a link
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".new"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC,
                 0o666 if mode is None else mode)
    if mode is not None:
        os.fchmod(fd, mode)             # also when an old .new was left
    with os.fdopen(fd, "w") as f:
        json.dump(obj, f, indent=2)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)


def _set_aside(path):
    """A file that does not parse is kept as <path>.broken, so the next
    save cannot write over the only copy (it may be a hand edit).
    False when it could not be moved: the caller must not save over it."""
    path = os.path.realpath(path)
    try:
        os.replace(path, path + ".broken")
        print(f"[tabit] {path} does not parse; kept as {path}.broken",
              file=sys.stderr)
        return True
    except OSError as e:
        print(f"[tabit] {path} does not parse and cannot be moved ({e}); "
              "it will not be saved this run", file=sys.stderr)
        return False


def _claude_hooks_settings(hook_dir):
    """Claude Code settings whose hooks write `state, transcript, size,
    back, who`: a sub-agent's question returns to back once who, the
    sub-agent that asked, goes on.

    The file is named after the tab: its tmux session, or TABIT_AGENT for
    a plain tab. tmux first, since a tmux server keeps the environment of
    whoever started it. Reads stdin first and never fails, so claude never
    shows a hook error.
    """
    d = shlex.quote(hook_dir)

    def put(state):
        return {"type": "command", "command": (
            'p=$(cat); k=$TABIT_AGENT; '
            'if [ -n "$TMUX_PANE" ]; then '
            'k=$(tmux display-message -p -t "$TMUX_PANE" "#S" 2>/dev/null); fi; '
            'if [ -z "$k" ]; then exit 0; fi; b=; w=; ' + state +
            't=$(printf %s "$p" | sed -n \'s/.*"transcript_path":"\\([^"]*\\)".*/\\1/p\'); '
            'n=$(stat -c %s "$t" 2>/dev/null); '
            f'printf "%s\\n%s\\n%s\\n%s\\n%s\\n" "$s" "$t" "$n" "$b" "$w" >{d}/"$k".tmp 2>/dev/null '
            f'&& mv -f {d}/"$k".tmp {d}/"$k" 2>/dev/null; exit 0')}

    # each prompt brings the tab's roster (the other AI tabs it can @), as
    # context: tabit writes <key>.roster ready to print; only emit when changed
    roster_key = (
        'k=$TABIT_AGENT; '
        'if [ -n "$TMUX_PANE" ]; then '
        'k=$(tmux display-message -p -t "$TMUX_PANE" "#S" 2>/dev/null); fi; '
    )
    roster = {"type": "command", "command": (
        'cat >/dev/null; ' + roster_key +
        f'if [ -n "$k" ] && [ -f {d}/"$k".roster ]; then '
        f'if ! cmp -s {d}/"$k".roster {d}/"$k".roster.sent 2>/dev/null; then '
        f'cp -f {d}/"$k".roster {d}/"$k".roster.sent 2>/dev/null; '
        f'cat {d}/"$k".roster; fi; fi; exit 0')}
    compact_roster = {"type": "command", "command": (
        'cat >/dev/null; ' + roster_key +
        f'[ -n "$k" ] && rm -f {d}/"$k".roster.sent 2>/dev/null; exit 0')}

    def ev(state, matcher=None):
        e = {"hooks": [put(state)]}
        if matcher is not None:
            e["matcher"] = matcher
        return [e]
    # every event from a sub-agent carries its agent_id; the state is the
    # main agent's, so a sub-agent only changes it to ask and to go back.
    # who: the sub-agents asking now, back: the state to return to then.
    sub = '*\'"agent_id":"\'*'
    now = (f'cur=; back=; who=; {{ IFS= read -r cur; read -r _; read -r _; '
           f'IFS= read -r back; IFS= read -r who; }} 2>/dev/null <{d}/"$k"; ')
    aid = 'a=$(printf %s "$p" | sed -n \'s/.*"agent_id":"\\([^"]*\\)".*/\\1/p\'); '
    # while a sub-agent asks, the main agent's events change only where
    # to go back to: its question is still on screen
    # (back=blocked: the main agent asks too, after the sub-agents)
    keep = ('if [ "$cur" = blocked ] && [ -n "$who" ]; then '
            'back=$s; s=blocked; b=$back; w=$who; fi; ')
    # a question or a plan waits for the user like a permission does; a
    # sub-agent cannot ask either way
    ask = (now + f'case "$p" in {sub}) exit 0;; esac; '
           's=working; case "$p" in *\'"tool_name":"AskUserQuestion"\'*'
           '|*\'"tool_name":"ExitPlanMode"\'*) s=blocked;; esac; ' + keep)
    # a sub-agent that asked goes on: it no longer asks, and when none
    # does, back to where it was
    done = now + ('s=working; case "$p" in ' + sub + ') ' + aid +
                  'case " $who " in *" $a "*) ;; *) exit 0;; esac; '
                  '[ "$cur" = blocked ] || exit 0; '
                  'w=; for x in $who; do [ "$x" = "$a" ] || w="$w $x"; done; '
                  'w=${w# }; s=blocked; b=$back; '
                  'if [ -z "$w" ]; then s=$back; b=; fi; '
                  'if [ -z "$s" ]; then s=blocked; fi;; '
                  '*) ' + keep + ';; esac; ')
    # asks: a sub-agent joins those asking; the main agent's own question
    # has nothing to go back to
    asks = now + ('s=blocked; case "$p" in ' + sub + ') ' + aid +
                  'if [ "$cur" = blocked ] && [ -n "$who" ]; then b=$back; '
                  'case " $who " in *" $a "*) w=$who;; *) w="$who $a";; esac; '
                  'else b=${cur:-background}; w=$a; fi;; '
                  '*) ' + keep + ';; esac; ')
    # the turn is over, but claude goes on by itself once its background
    # sub-agents, shells or monitors are done
    run = ['*\'"type":"%s","status":"running"\'*' % t for t in ("subagent", "shell", "monitor")]
    # <key>.bg keeps what claude handed over, to tell which work still runs
    stop = now + ('s=idle; case "$p" in ' + "|".join(run) + ') '
                  's=background;; esac; '
                  f'if [ "$s" = background ]; then printf %s "$p" >{d}/"$k".bg.tmp '
                  f'&& mv -f {d}/"$k".bg.tmp {d}/"$k".bg; else rm -f {d}/"$k".bg; fi 2>/dev/null; '
                  + keep)
    return {"hooks": {
        # not "compact": claude compacts in the middle of a turn. These two
        # start afresh: no question can be up when a prompt was typed
        # either way the work a past turn left running is no longer known
        "SessionStart": ev(f'rm -f {d}/"$k".bg {d}/"$k".roster.sent 2>/dev/null; s=idle; ', "startup|resume|clear") + [{"matcher": "compact", "hooks": [compact_roster]}],
        "UserPromptSubmit": [{"hooks": [put(f'rm -f {d}/"$k".bg 2>/dev/null; s=working; '), roster]}],
        "PreToolUse": ev(ask, "*"),
        "PostToolUse": ev(done, "*"),
        "PostToolUseFailure": ev(done, "*"),
        "PermissionRequest": ev(asks, "*"),
        "Stop": ev(stop),
        "StopFailure": ev(stop),
    }, "statusLine": {"type": "command", "command": shlex.quote(CLAUDE_STATUSLINE_FILE)}}


def _claude_statusline_script(hook_dir):
    """The status line program of a Claude tab: it keeps the usage Claude
    hands it in <hook dir>/<tab key>.usage, then runs the user's own status
    line (from that account's settings.json) and passes its lines on."""
    return """#!/usr/bin/env python3
# tabit: written by tabit, which reads the usage it keeps
import json, os, subprocess, sys, time
HOOK_DIR = %r
raw = sys.stdin.read()
try:
    data = json.loads(raw)
except ValueError:
    data = {}
key = os.environ.get("TABIT_AGENT", "")
if os.environ.get("TMUX_PANE"):
    try:
        key = subprocess.run(["tmux", "display-message", "-p", "-t", os.environ["TMUX_PANE"], "#S"],
                             capture_output=True, text=True, timeout=2).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
limits = data.get("rate_limits") if isinstance(data, dict) else None
if key and "/" not in key and isinstance(limits, dict):
    try:
        path = os.path.join(HOOK_DIR, key + ".usage")
        with open(path + ".tmp", "w") as f:
            json.dump({"rate_limits": limits, "ts": time.time()}, f)
        os.replace(path + ".tmp", path)
    except OSError:
        pass
cmd = ""
try:
    with open(os.path.join(os.environ.get("CLAUDE_CONFIG_DIR") or os.path.expanduser("~/.claude"),
                           "settings.json")) as f:
        cmd = (json.load(f).get("statusLine") or {}).get("command") or ""
except (OSError, ValueError, AttributeError):
    pass
if cmd and os.path.basename(__file__) not in cmd:
    sys.stdout.flush()
    subprocess.run(cmd, shell=True, input=raw, text=True)
""" % hook_dir


def _ensure_claude_statusline():
    """Write the status line program a claude AI tab runs, when it changed."""
    want = _claude_statusline_script(AGENT_HOOK_DIR)
    try:
        with open(CLAUDE_STATUSLINE_FILE) as f:
            if f.read() == want:
                return
    except OSError:
        pass
    try:
        os.makedirs(os.path.dirname(CLAUDE_STATUSLINE_FILE), exist_ok=True)
        with open(CLAUDE_STATUSLINE_FILE, "w") as f:
            f.write(want)
        os.chmod(CLAUDE_STATUSLINE_FILE, 0o755)
    except OSError as e:
        print(f"[tabit] cannot write {CLAUDE_STATUSLINE_FILE}: {e}", file=sys.stderr)


def _codex_notify_script(hook_dir):
    """The script Codex runs after a turn: it keeps the session ids the tab's
    codex named, newest last, in <hook dir>/<tab key>.codex."""
    return ("#!/bin/sh\n"
            "# tabit: written by tabit, which reads what it keeps\n"
            'k=$TABIT_AGENT; if [ -n "$TMUX_PANE" ]; then '
            'k=$(tmux display-message -p -t "$TMUX_PANE" "#S" 2>/dev/null); fi\n'
            '[ -n "$k" ] || exit 0\n'
            'id=$(printf %%s "$1" | sed -n \'s/.*"thread-id": *"\\([^"]*\\)".*/\\1/p\')\n'
            '[ -n "$id" ] || exit 0\n'
            'f=%s/"$k".codex\n'
            '{ tail -n 9 "$f" 2>/dev/null; echo "$id"; } >"$f.tmp" && mv -f "$f.tmp" "$f"\n'
            % shlex.quote(hook_dir))


def _ensure_codex_notify():
    """Write the script a codex AI tab runs after each turn, when it changed."""
    want = _codex_notify_script(AGENT_HOOK_DIR)
    try:
        os.makedirs(AGENT_HOOK_DIR, mode=0o700, exist_ok=True)   # gone after a reboot
        with open(CODEX_NOTIFY_FILE) as f:
            if f.read() == want:
                return
    except OSError:
        pass
    try:
        os.makedirs(os.path.dirname(CODEX_NOTIFY_FILE), exist_ok=True)
        with open(CODEX_NOTIFY_FILE, "w") as f:
            f.write(want)
        os.chmod(CODEX_NOTIFY_FILE, 0o755)
    except OSError as e:
        print(f"[tabit] cannot write {CODEX_NOTIFY_FILE}: {e}", file=sys.stderr)


_BG_TASK_ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")
_PROTECTED_BG_COMMS = frozenset(("claude", "tmux", "tabit"))


def _tcp_listen_ports():
    """Map socket inode string -> local TCP listening port from /proc/net/tcp{,6}."""
    ports = {}
    for path in ("/proc/net/tcp", "/proc/net/tcp6"):
        try:
            with open(path) as f:
                for line in f:
                    parts = line.split()
                    if len(parts) < 10 or parts[3] != "0A":
                        continue
                    inode = parts[9]
                    if not inode.isdigit() or inode == "0":
                        continue
                    _ip, _sep, phex = parts[1].rpartition(":")
                    try:
                        port = int(phex, 16)
                    except ValueError:
                        continue
                    if port > 0:
                        ports[inode] = port
        except OSError:
            pass
    return ports


def _proc_ppid(pid):
    """Parent PID of `pid` from /proc/<pid>/stat, or None."""
    try:
        with open(f"/proc/{pid}/stat") as f:
            stat = f.read()
        return int(stat.rsplit(")", 1)[1].split()[1])
    except (OSError, IndexError, ValueError):
        return None


def _claude_bg_scan():
    """Single /proc/<pid>/fd scan returning (pids_by_out, ports_by_out).
    pids_by_out maps live claude task .output paths -> set of holder PIDs.
    ports_by_out maps .output paths -> sorted TCP LISTEN ports held by those
    processes or their direct child processes (e.g. a background server)."""
    pre = f"/tmp/claude-{os.getuid()}/"
    listen = _tcp_listen_ports()
    pids_by_out = {}
    outs_by_pid = {}
    sock_holders = []
    for name in os.listdir("/proc"):
        if not name.isdigit():
            continue
        pid = int(name)
        d = f"/proc/{pid}/fd"
        try:
            fds = os.listdir(d)
        except OSError:
            continue
        for fd in fds:
            try:
                t = os.readlink(f"{d}/{fd}")
            except OSError:
                continue
            if t.startswith(pre) and t.endswith(".output"):
                pids_by_out.setdefault(t, set()).add(pid)
                outs_by_pid.setdefault(pid, set()).add(t)
            elif listen and t.startswith("socket:[") and t.endswith("]"):
                inode = t[8:-1]
                port = listen.get(inode)
                if port:
                    sock_holders.append((pid, port))
    ports_by_out = {}
    for spid, port in sock_holders:
        cur, seen = spid, set()
        for _ in range(5):
            if cur in outs_by_pid:
                for out_path in outs_by_pid[cur]:
                    ports_by_out.setdefault(out_path, set()).add(port)
            seen.add(cur)
            nxt = _proc_ppid(cur)
            if not nxt or nxt <= 1 or nxt in seen:
                break
            cur = nxt
    return pids_by_out, {o: sorted(ps) for o, ps in ports_by_out.items() if ps}


def _claude_live_outputs():
    """The task output files of claude (/tmp/claude-<uid>/.../tasks/<id>.output)
    that a process still holds open: a background shell keeps its own open
    as stdout and stderr until it ends."""
    return set(_claude_bg_scan()[0])


def _claude_serving_outputs():
    """{output_path: [port, ...]} for live claude shell tasks listening on TCP."""
    return _claude_bg_scan()[1]


def _claude_output_writer_pids(out_path):
    """PIDs currently holding `out_path` open for writing, excluding tabit,
    claude, and tmux so stopping a background task can only kill its workers."""
    me = os.getpid()
    pids = set()
    for name in os.listdir("/proc"):
        if not name.isdigit():
            continue
        pid = int(name)
        if pid == me:
            continue
        d = f"/proc/{pid}/fd"
        try:
            fds = os.listdir(d)
        except OSError:
            continue
        matched_fd = None
        for fd in fds:
            try:
                if os.readlink(f"{d}/{fd}") != out_path:
                    continue
            except OSError:
                continue
            is_writer = fd in ("1", "2")
            try:
                with open(f"/proc/{pid}/fdinfo/{fd}") as info:
                    for ln in info:
                        if ln.startswith("flags:"):
                            val = ln.split(":", 1)[1].strip()
                            is_writer = (int(val, 8) & 3) != 0
                            break
            except (OSError, ValueError):
                pass
            if is_writer:
                matched_fd = fd
                break
        if matched_fd is None:
            continue
        try:
            with open(f"/proc/{pid}/comm") as f:
                comm = f.read().strip().split(":", 1)[0]
            if comm in _PROTECTED_BG_COMMS:
                continue
        except OSError:
            pass
        pids.add(pid)
    return pids


_ANSI_DIM_RE = re.compile(r"\x1b\[2m[^\x1b]*\x1b\[(?:0|22)m")
_ANSI_CSI_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]")


def _claude_prompt_empty(ansi_lines):
    """True when Claude's prompt box (❯) is focused and holds no user draft."""
    clean = []
    for ln in ansi_lines or ():
        s = _ANSI_DIM_RE.sub("", ln)
        s = _ANSI_CSI_RE.sub("", s).replace("\xa0", " ")
        clean.append(s)
    end = clean[-20:]
    # Find the prompt box bordered by long horizontal rules (─{10,}).
    sep_idx = [i for i, l in enumerate(end) if re.match(r"^\s*─{10,}", l)]
    if len(sep_idx) < 2:
        return False
    box = end[sep_idx[-2] + 1:sep_idx[-1]]
    if not box or not re.match(r"^\s*❯\s*$", box[0]):
        return False
    return all(not extra.strip() for extra in box[1:])


def _claude_bg_panel_match(lines, needles):
    """Parse Claude Code's captured screen to inspect the Background tasks
    footer pill or opened panel against task `needles`."""
    tail = [l.rstrip() for l in (lines or ())[-40:]]
    clean = [" ".join(s.split()).lower()[:28] for s in (needles or ()) if s and s.strip()]
    sep_idxs = [i for i, l in enumerate(tail) if re.match(r"^\s*─{10,}", l)]
    footer = tail[sep_idxs[-1] + 1:] if sep_idxs else tail
    footer_body = " ".join(" ".join(footer).split()).lower()
    pill_selected = bool(re.search(r"·\s*\d+\s+\w+s?\s*·\s*(?:enter\b|ent(?:er?)?…)", footer_body))
    non_empty = [i for i, l in enumerate(tail) if l.strip()]
    panel_marker_re = re.compile(
        r"(?:(?:^|\s|·)[a-zA-Z]\s+to\s+(?:stop|kill)\b|esc to close|enter/space to close|← to go back|background tasks)",
        re.I,
    )
    min_idx = sep_idxs[-1] + 1 if sep_idxs else 0
    marker_idx = next(
        (i for i in reversed(non_empty[-6:]) if i >= min_idx and panel_marker_re.search(tail[i])),
        None,
    )
    if marker_idx is None:
        return {"open": False, "pill_selected": pill_selected, "kill_key": "",
                "selected_matches": False, "has_match": False, "in_list": False}
    hdr_idxs = [i for i in range(marker_idx + 1)
                if re.match(r"^\s*(?:background tasks\b|status:\s)", tail[i], re.I)]
    anchor = hdr_idxs[-1] if hdr_idxs else marker_idx
    prev_seps = [i for i in sep_idxs if i < anchor]
    panel_start = prev_seps[-1] + 1 if prev_seps else 0
    panel = tail[panel_start:]
    body = " ".join(" ".join(panel).split()).lower()
    m_kill = re.search(r"(?:^|\s|·)([a-zA-Z])\s+to\s+(?:stop|kill)\b", body)
    kill_key = m_kill.group(1) if m_kill else ""
    in_panel = bool(
        kill_key
        or "esc to close" in body
        or "enter/space to close" in body
        or ("← to go back" in body)
        or any("background tasks" in l.lower() for l in panel)
    )
    if not in_panel:
        return {"open": False, "pill_selected": pill_selected, "kill_key": "",
                "selected_matches": False, "has_match": False, "in_list": False}
    is_detail = bool("← to go back" in body or re.search(r"(?:^|\s)status:\s+\S.*\bcommand:\s", body))
    list_rows = [l for l in panel if re.match(r"^\s*(?:❯\s+)?\S", l)
                 and not re.search(r"(?:esc to close|to stop|to kill|to go back)", l, re.I)]
    sel = None if is_detail else next((l for l in panel if re.match(r"^\s*❯\s+\S", l)), None)
    in_list = sel is not None
    if in_list:
        sel_norm = " ".join(sel.split()).lower()
        row_norms = [" ".join(r.split()).lower() for r in list_rows]
        selected_matches = bool(clean and any(n in sel_norm for n in clean))
        has_match = bool(clean and any(any(n in rn for n in clean) for rn in row_norms))
    else:
        selected_matches = bool(clean and any(n in body for n in clean))
        has_match = selected_matches
    return {"open": True, "pill_selected": pill_selected, "kill_key": kill_key,
            "selected_matches": selected_matches, "has_match": has_match, "in_list": in_list}


def _stop_claude_bg_via_ui(tmux_sess, task, out_path):
    """Attempt to stop a background shell through Claude Code's own UI panel
    so Claude does not wake up on SIGTERM. True only when writer PIDs exited."""
    if not tmux_sess or not out_path or not isinstance(task, dict):
        return False
    needles = [task.get("description"), task.get("command"), task.get("id")]
    target = f"={tmux_sess}:"
    sock = _tmux_sock(tmux_sess)

    def _cap(ansi=False):
        cmd = ["tmux", *sock, "capture-pane"] + (["-e"] if ansi else []) + ["-t", target, "-p", "-S", "-40"]
        try:
            r = subprocess.run(cmd, capture_output=True, text=True, timeout=2)
            return r.stdout.splitlines() if r.returncode == 0 else []
        except (OSError, subprocess.SubprocessError):
            return []

    def _key(*keys):
        for k in keys:
            subprocess.run(["tmux", *sock, "send-keys", "-t", target, k],
                           capture_output=True, timeout=2)

    if not _claude_prompt_empty(_cap(ansi=True)):
        return False
    _key("Down")
    time.sleep(0.35)
    st = _claude_bg_panel_match(_cap(), needles)
    if not st["open"] and st["pill_selected"]:
        _key("Enter")
        time.sleep(0.35)
        st = _claude_bg_panel_match(_cap(), needles)
    if not st["open"]:
        if st["pill_selected"]:
            _key("Escape")
        return False
    try:
        for _ in range(12):
            if st["selected_matches"] or not st["has_match"] or not st["in_list"]:
                break
            _key("Down")
            time.sleep(0.15)
            st = _claude_bg_panel_match(_cap(), needles)
        if st["selected_matches"] and not st["kill_key"]:
            _key("Enter")
            time.sleep(0.35)
            st = _claude_bg_panel_match(_cap(), needles)
        if not st["selected_matches"] or not st["kill_key"]:
            return False
        _key(st["kill_key"])
        for _ in range(15):
            time.sleep(0.2)
            if not _claude_output_writer_pids(out_path):
                return True
        after = _claude_bg_panel_match(_cap(), needles)
        if not after["open"] or not after["has_match"]:
            sess_id = os.path.basename(os.path.dirname(os.path.dirname(out_path)))
            code, _ = _stop_bg_task(sess_id, task.get("id") or "", note_output=False)
            return code == 200
        return False
    finally:
        if _claude_bg_panel_match(_cap(), needles)["open"]:
            _key("Escape")


def _stop_bg_task(session, task_id, note_output=True):
    """Stop a Claude background shell task by signaling processes writing its
    .output file (SIGTERM, then SIGKILL after 1.5s if still holding it)."""
    if not session or "/" in session or not _BG_TASK_ID_RE.match(task_id or ""):
        return 400, {"error": "invalid task id"}
    hit = glob.glob(f"/tmp/claude-{os.getuid()}/*/{session}/tasks/{task_id}.output")
    if not hit:
        return 404, {"error": "background task not found or already ended"}
    out_path = hit[0]
    pids = _claude_output_writer_pids(out_path)
    if not pids:
        return 200, {"ok": True, "stopped": [], "already_ended": True}
    if note_output:
        try:
            with open(out_path, "a") as f:
                f.write("\n[tabit] Stopped by user.\n")
        except OSError:
            pass
    sent = set()
    for pid in pids:
        try:
            os.kill(pid, signal.SIGTERM)
            sent.add(pid)
        except (ProcessLookupError, PermissionError):
            pass
    if sent:
        def _finish_kill():
            time.sleep(1.5)
            try:
                survivors = sent & _claude_output_writer_pids(out_path)
            except OSError:
                survivors = set()
            for pid in survivors:
                try:
                    os.kill(pid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError):
                    pass

        threading.Thread(target=_finish_kill, daemon=True).start()
    return 200, {"ok": True, "stopped": sorted(sent)}


# Claude Code 2.1.330 names its artifact comment watch
# "live updates for artifact <url> (...)"
_CLAUDE_ARTIFACT_WATCH = "live updates for artifact "


def _bg_task_output_files(tasks, session):
    """{id(task): .output path} for running shell tasks whose output file exists."""
    files = {}
    if session and "/" not in session:
        for t in tasks:
            tid = str(t.get("id") or "")
            if t.get("type") == "shell" and tid and "/" not in tid:
                hit = glob.glob(f"/tmp/claude-{os.getuid()}/*/{session}/tasks/{tid}.output")
                if hit:
                    files[id(t)] = hit[0]
    return files


def _bg_tasks_alive(tasks, session, include_servers=False):
    """The running tasks claude listed at Stop, less the shells that
    have ended (and, unless `include_servers` is true, background servers
    listening on a TCP port). Claude Code can keep a task it lost as
    running for good (seen on 2.1.329: a shell killed while the box ran
    out of memory); then the tab would say "background" forever. A task
    whose output file is gone, or another kind, is kept: a monitor writes
    to claude through a socket and claude writes its file (2.1.330), and a
    sub-agent runs inside claude.
    Nor does the watch claude keeps on an artifact it published count: it
    only waits for comments, for as long as the session lasts, and comes
    back after a resume."""
    run = [t for t in tasks if isinstance(t, dict) and t.get("status") == "running"
           and not str(t.get("description") or "").startswith(_CLAUDE_ARTIFACT_WATCH)] \
        if isinstance(tasks, list) else []
    files = _bg_task_output_files(run, session)
    if not files:
        return run
    live = _claude_live_outputs()
    alive = [t for t in run if id(t) not in files or files[id(t)] in live]
    if not include_servers and any(id(t) in files for t in alive):
        serving = _claude_serving_outputs()
        alive = [t for t in alive if files.get(id(t)) not in serving]
    return alive


def _bg_task_line(t):
    """One formatted summary line for a single background task dict."""
    kind = str(t.get("type") or "task")
    what = " ".join(str(t.get("description") or t.get("command") or "").split())
    if len(what) > 80:
        what = what[:79] + "…"
    if what and t.get("agent_type"):
        what = f"{what} [{t['agent_type']}]"
    tid = t.get("id") or "?"
    return f"{kind}: {what} ({tid})" if what else f"{kind} ({tid})"


def _bg_task_lines(tasks):
    """One line per task claude's Stop hook says still runs, as
    "shell: <what> (<id>)"."""
    return [_bg_task_line(t) for t in (tasks if isinstance(tasks, list) else [])
            if isinstance(t, dict) and t.get("status") == "running"]


def _bg_task_items(tasks, session):
    """Structured list of live background tasks and servers for UI / API."""
    alive = _bg_tasks_alive(tasks, session, include_servers=True)
    files = _bg_task_output_files(alive, session)
    serving = _claude_serving_outputs() if files else {}
    out = []
    for t in alive:
        tid = str(t.get("id") or "")
        kind = str(t.get("type") or "task")
        desc = " ".join(str(t.get("description") or "").split())
        cmd = " ".join(str(t.get("command") or "").split())
        out_path = files.get(id(t))
        ports = list(serving.get(out_path) or []) if out_path else []
        out.append({
            "id": tid,
            "type": kind,
            "description": desc,
            "command": cmd,
            "label": _bg_task_line(t),
            "server": bool(ports),
            "ports": ports,
            "stoppable": kind == "shell" and bool(out_path),
        })
    return out


def _ensure_claude_hooks():
    """Write the hooks file a claude AI tab needs: without it claude does
    not start. Only when it changed. A running claude read it once, at its
    start (Claude Code 2.1.329: neither a rename nor an in-place write nor
    /hooks reloads it), so a change reaches the claudes started after it."""
    want = _claude_hooks_settings(AGENT_HOOK_DIR)
    try:
        os.makedirs(AGENT_HOOK_DIR, mode=0o700, exist_ok=True)
        with open(CLAUDE_HOOKS_FILE) as f:
            if json.load(f) == want:
                return
    except (OSError, ValueError):
        pass
    try:
        _write_json(CLAUDE_HOOKS_FILE, want)
    except OSError as e:
        print(f"[tabit] cannot write {CLAUDE_HOOKS_FILE}: {e}", file=sys.stderr)


def _grok_hook_script():
    """Prefer native Rust grok_status_hook when installed beside the script."""
    default = os.path.expanduser("~/.local/share/tabit/grok_status_hook.py")
    if GROK_HOOK_SCRIPT == default:
        native = os.path.join(os.path.dirname(GROK_HOOK_SCRIPT), "grok_status_hook")
        if os.path.isfile(native) and os.access(native, os.X_OK):
            return native
    return GROK_HOOK_SCRIPT


def _grok_hook_command(hook_dir, script):
    """One shell command for every Grok status event. Exit 0 if it cannot
    run: a Stop hook that exits 2 keeps the agent working."""
    if script.endswith(".py"):
        return "python3 %s %s || exit 0" % (shlex.quote(script), shlex.quote(hook_dir))
    return "%s %s || exit 0" % (shlex.quote(script), shlex.quote(hook_dir))


def _grok_hooks_settings(hook_dir, script):
    """Hooks Grok loads from ~/.grok/hooks. They write the same state file
    Claude's hooks write. SessionStart's matcher is new|load: Grok does
    not use Claude's startup|resume|clear. Stop stays fast and exits 0."""
    cmd = _grok_hook_command(hook_dir, script)

    def ev(timeout, matcher=None):
        hook = {"type": "command", "command": cmd, "timeout": timeout}
        entry = {"hooks": [hook]}
        if matcher is not None:
            entry["matcher"] = matcher
        return [entry]

    return {"hooks": {
        "SessionStart": ev(5, "new|load"),
        "UserPromptSubmit": ev(5),
        "PreToolUse": ev(5),
        "PostToolUse": ev(5),
        "PostToolUseFailure": ev(5),
        "Stop": ev(10),
        "StopFailure": ev(5),
        "StopCancelled": ev(5),
        "Notification": ev(5, "idle_prompt") + ev(5, "permission_prompt"),
    }}


def _ensure_grok_hooks():
    """Write the hooks file Grok reads the next time it starts. A Grok
    that is already running keeps the copy it loaded. Only rewrite when
    the text changed, so a running Grok is not told the file moved."""
    want = _grok_hooks_settings(AGENT_HOOK_DIR, _grok_hook_script())
    try:
        os.makedirs(AGENT_HOOK_DIR, mode=0o700, exist_ok=True)
        with open(GROK_HOOKS_FILE) as f:
            if json.load(f) == want:
                return
    except (OSError, ValueError):
        pass
    try:
        _write_json(GROK_HOOKS_FILE, want)
    except OSError as e:
        print(f"[tabit] cannot write {GROK_HOOKS_FILE}: {e}", file=sys.stderr)


def _hook_esc_ends_turn(row):
    """Esc ends a Claude turn and runs no hook. It does not end a Grok
    turn: Grok reports that cancel itself. A row whose command we cannot
    parse keeps the Claude rule."""
    argv = getattr(row, "argv", None) or []
    found = Tabit._ai_cli_path_of(argv)
    cli = found[0] if found else (str(argv[0]) if argv else "")
    return os.path.basename(cli.rstrip("/")) != "grok"


class _RemoteServer(socketserver.ThreadingUnixStreamServer):
    daemon_threads = True


class _GzipStream:
    """A response body gzipped as it is written. Each write is flushed
    whole, so a stream's event reaches the page at once; a phone behind a
    Tailscale relay gets about a third of the bytes."""

    def __init__(self, raw):
        self.raw = raw
        self.zip = zlib.compressobj(6, zlib.DEFLATED, 31)     # 31: gzip framing

    @property
    def closed(self):
        return self.raw.closed

    def write(self, data):
        self.raw.write(self.zip.compress(data) + self.zip.flush(zlib.Z_SYNC_FLUSH))
        return len(data)

    def flush(self):
        self.raw.flush()

    def close(self):
        try:
            if not self.raw.closed:
                self.raw.write(self.zip.flush())
        except (OSError, ValueError):
            pass
        self.raw.close()


def _wants_gzip(accept):
    """Whether an Accept-Encoding header takes gzip."""
    for part in (accept or "").split(","):
        name, _, q = part.strip().partition(";")
        if name.strip().lower() == "gzip":
            q = q.strip().removeprefix("q=").strip()
            try:
                return float(q or 1) > 0
            except ValueError:
                return False
    return False


GZIP_TYPES = ("text/", "application/json", "application/manifest+json",
              "image/svg+xml")


class _LocalServer(socketserver.ThreadingTCPServer):
    """The same pages on 127.0.0.1 for a browser on this computer, so Remote
    works without Tailscale too. Its handler has local_key set."""
    daemon_threads = True
    allow_reuse_address = True


class _RemoteHandler(http.server.BaseHTTPRequestHandler):
    """GET / (page), /api/status (snapshot), /api/events (SSE on change).

    Reached only through Tailscale Serve: the unix socket is the user's own
    and lives in the runtime dir.
    """
    app = None                      # the Tabit window
    stop = None                     # threading.Event, set when serving ends
    owner = None                    # Tailscale login allowed in; None = nobody
    local_key = None                # the 127.0.0.1 door: the secret its link carries
    timeout = 30                    # an idle peer cannot hold a thread forever

    def log_message(self, *_a):     # a unix peer has no address to print
        pass

    def _send(self, code, ctype, body):
        self.send_response(code)
        if (len(body) > 1024 and ctype.startswith(GZIP_TYPES)
                and _wants_gzip(self.headers.get("Accept-Encoding"))):
            body = gzip.compress(body, 6)
            self.send_header("Content-Encoding", "gzip")
            self.send_header("Vary", "Accept-Encoding")
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        # no other page may show this one in a frame and trick a tap
        self.send_header("X-Frame-Options", "DENY")
        self.send_header("Content-Security-Policy", "frame-ancestors 'none'")
        self.end_headers()
        self.wfile.write(body)

    def _origin(self):
        """The page's own origin: https://<host>.ts.net, or http://127.0.0.1:<port>."""
        if self.local_key:
            return "http://" + (self.headers.get("Host") or "")
        return self.app._remote_url.rstrip("/")

    def _local_allowed(self):
        """The 127.0.0.1 door. Any program or web page on this computer can
        reach the port, so a viewer needs the secret: once in the link from
        Settings (?key=...), which turns into a cookie, then the cookie. The
        Host must be this port's own name, so a site that points its own
        name at 127.0.0.1 (DNS rebinding) is refused."""
        port = self.server.server_address[1]
        if self.headers.get("Host") not in (f"127.0.0.1:{port}", f"localhost:{port}"):
            self._send(403, "text/plain", b"not your tabit")
            return False
        jar = http.cookies.SimpleCookie()
        try:
            jar.load(self.headers.get("Cookie") or "")
        except http.cookies.CookieError:
            pass
        got = jar.get(LOCAL_COOKIE)
        if got and hmac.compare_digest(got.value.encode(), self.local_key.encode()):
            return True
        path, _, query = self.path.partition("?")
        if self.command == "GET" and (path in REMOTE_ICONS or path.endswith(".webmanifest")):
            return True                     # fetched without the cookie; nothing private

        q = urllib.parse.parse_qs(query)
        key = (q.pop("key", None) or [""])[0]
        if self.command == "GET" and hmac.compare_digest(key.encode(), self.local_key.encode()):
            rest = urllib.parse.urlencode(q, doseq=True)
            self.send_response(303)         # the key leaves the address bar
            self.send_header("Location", path + ("?" + rest if rest else ""))
            self.send_header("Set-Cookie", f"{LOCAL_COOKIE}={self.local_key}; Path=/; "
                             "Max-Age=31536000; HttpOnly; SameSite=Strict")
            self.send_header("Content-Length", "0")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            return False
        self._send(403, "text/plain", b"open the link in tabit's Settings, Remote")
        return False

    def _allowed(self):
        if self.local_key:
            return self._local_allowed()
        # Serve puts the viewer's login here; only tailscaled reaches the
        # socket, so it can be trusted. Tagged devices send none: refused.
        if not self.owner or self.headers.get("Tailscale-User-Login") != self.owner:
            self._send(403, "text/plain", b"not your tabit")
            return False
        return True

    def _gzip_stream(self):
        """End a stream's headers; gzip what follows when the page takes it."""
        zipped = _wants_gzip(self.headers.get("Accept-Encoding"))
        if zipped:
            self.send_header("Content-Encoding", "gzip")
        self.end_headers()
        if zipped:
            self.wfile = _GzipStream(self.wfile)

    def _json(self, code, obj):
        self._send(code, "application/json", json.dumps(obj).encode())

    def do_POST(self):
        """POST /api/tabs/<id>/send {"text"} or /key {"key"}.

        Tailscale vouches for the network, not for the page: any web page
        open on the phone could send a request here. A custom header and a
        JSON body make the browser ask first (CORS preflight), which this
        server never grants, so only this page's own requests get through.
        """
        if not self._allowed():
            return
        origin = self.headers.get("Origin")
        ours = self._origin()
        upload = self.path.split("?", 1)[0] == "/api/upload"
        ctype = self.headers.get("Content-Type") or ""
        if (self.headers.get("X-Tabit") != "1"
                or ("application/octet-stream" if upload else "application/json") not in ctype
                or (origin is not None and (not ours or origin != ours))):
            self._json(403, {"error": "not from the tabit page"})
            return
        if upload:
            self._upload()
            return
        parts = self.path.split("?", 1)[0].strip("/").split("/")
        manage = None                       # (op, target) for tabs and groups
        admin = None                        # the Settings sheet: /api/admin/<op>
        chat = parts[:2] in (["api", "chats"], ["api", "chat-groups"], ["api", "planner"])
        if chat:
            pass                            # Tabit Chat: tabit_chat.py owns the routes
        elif parts == ["api", "dirs", "new"]:
            pass                            # a folder, made below
        elif parts == ["api", "new"]:
            manage = ("new", None)
        elif len(parts) == 3 and parts[:2] == ["api", "admin"] and parts[2] != "state":
            admin = parts[2]
        elif len(parts) == 3 and parts[:2] == ["api", "groups"]:
            manage = ("groupop", parts[2])
        elif len(parts) == 4 and parts[:2] == ["api", "tabs"] and parts[3] in ("close", "group", "move", "rename", "account"):
            manage = (parts[3], parts[2])
        elif len(parts) == 4 and parts[:2] == ["api", "tabs"] and parts[3] == "ack":
            # a state change, so behind the same checks as typing
            self._json(*self._result(self.app._remote_call(
                lambda: self.app._remote_ack_id(parts[2]))))
            return
        elif len(parts) != 4 or parts[:2] != ["api", "tabs"] or parts[3] not in ("send", "key", "type"):
            self._json(404, {"error": "not found"})
            return
        try:
            size = int(self.headers.get("Content-Length") or 0)
            body = json.loads(self.rfile.read(size) if 0 < size <= 65536 else b"x")
            if not isinstance(body, dict):
                raise ValueError
        except ValueError:
            self._json(400, {"error": "body must be a JSON object"})
            return
        if chat:
            self._json(*self._chat("POST", parts, body))
            return
        if parts == ["api", "dirs", "new"]:
            self._json(*self._mkdir(body))
            return
        if admin:
            self._json(*self.app._remote_admin(admin, body))
            return
        if manage:
            op, target = manage
            self._json(*self._result(self.app._remote_call(
                lambda: self.app._remote_manage(op, target, body))))
            return
        self._json(*self._result(self.app._remote_call(
            lambda: self.app._remote_act(parts[2], parts[3], body))))

    @staticmethod
    def _result(res):
        """(code, body) from a GTK-thread call: busy, crashed, or its own."""
        if res is None:
            return 503, {"error": "tabit busy"}
        if isinstance(res, tuple):
            return res
        return 500, res                     # the exception text

    def do_GET(self):
        if not self._allowed():
            return
        path = self.path.split("?", 1)[0]
        parts = path.strip("/").split("/")
        if len(parts) == 4 and parts[:2] == ["api", "tabs"] and parts[3] == "screen":
            q = urllib.parse.parse_qs(self.path.partition("?")[2])
            color = (q.get("color") or [""])[0] == "1"
            try:
                back = min(max(int((q.get("back") or ["0"])[0]), 0), 3000)
            except ValueError:
                back = 0
            # fitting a pane to the phone changes it: only where the phone
            # may type, like everything else that changes a tab
            want = self.app._remote_wanted_room(
                (q.get("cols") or [None])[0], (q.get("rows") or [None])[0]) \
                if self.app._remote_send_on else None
            res = self.app._remote_call(
                lambda: self.app._remote_screen(parts[2], color, back, want))
            if isinstance(res, tuple):
                code, out, name = res
                pane = name and self.app._tmux_pane_ansi(name, back)    # this thread
                if pane:
                    out.pop("lines", None)
                    out.update(pane)
                res = (code, out)
            self._json(*self._result(res))
            return
        if parts[:2] in (["api", "chats"], ["api", "chat-groups"], ["api", "planner"]):
            self._chat_get(parts)
        elif path in ("/", "/index.html", "/chat"):        # /chat: links from before
            page = self.app._remote_page(REMOTE_CHAT_PAGE)
            if page is None:
                self._send(404, "text/plain", b"chat.html not installed")
            else:
                self._send(200, "text/html; charset=utf-8", page)
        elif path == "/chat.webmanifest":
            self._send(200, "application/manifest+json", REMOTE_CHAT_MANIFEST)
        elif path == "/settings.js":                       # the Settings sheet both pages share
            page = self.app._remote_page(REMOTE_SETTINGS_JS)
            if page is None:
                self._send(404, "text/plain", b"settings.js not installed")
            else:
                self._send(200, "text/javascript; charset=utf-8", page)
        elif path == "/terminal":
            page = self.app._remote_page()
            if page is None:
                self._send(404, "text/plain", b"remote.html not installed")
            else:
                self._send(200, "text/html; charset=utf-8", page)
        elif path == "/api/status":
            snap = self.app._remote_call(self.app._remote_snapshot)
            ok = isinstance(snap, dict) and "tabs" in snap
            self._send(200 if ok else (500 if snap else 503), "application/json",
                       json.dumps(snap or {"error": "tabit busy"}).encode())
        elif path == "/manifest.webmanifest":
            self._send(200, "application/manifest+json", REMOTE_MANIFEST)
        elif path in REMOTE_ICONS:
            icon = self.app._remote_icon(path)
            if icon is None:
                self._send(404, "text/plain", b"icon not installed")
            else:
                self._send(200, *icon)
        elif path == "/api/events":
            self._events()
        elif path == "/api/admin/state":
            self._json(*self.app._remote_admin("state", {}))
        elif path == "/api/file":
            self._file()
        elif path == "/api/dirs":
            self._dirs()
        elif path == "/api/new-options":
            self._new_options()
        else:
            self._send(404, "text/plain", b"not found")

    def _chat(self, method, parts, body):
        """(status, object) for /api/chats, /api/chat-groups and /api/planner,
        off until the phone may type: a chat can run commands on this machine."""
        if not getattr(self.app, "_remote_send_on", False):
            return 403, {"error": "chat is off (Settings > Remote > Allow typing into tabs)"}
        mgr = self.app._chat_mgr()
        if mgr is None:
            return 404, {"error": "tabit_chat.py is not installed"}
        mod = sys.modules["tabit_chat"]
        fn = {"chat-groups": mod.group_api, "planner": mod.planner_api}.get(parts[1], mod.api)
        return fn(mgr, method, parts[2:], body)

    _chat_streams = []              # stop events of open chat streams, oldest first

    def _chat_get(self, parts):
        """GET /api/chats[/<id>[/events|/history]] and the same for /api/chat-groups."""
        q = urllib.parse.parse_qs(self.path.partition("?")[2])
        op = parts[3] if len(parts) == 4 else ""
        if op not in ("events", "history"):
            self._json(*self._chat("GET", parts, {}))
            return
        code, out = self._chat("GET", parts[:3], {})
        if code != 200:
            self._json(code, out)
            return
        mgr = self.app._chat_mgr()
        obj = (mgr.chats if parts[1] == "chats" else mgr.groups).get(parts[2])

        def num(raw, default):
            try:
                return max(0, int(raw))
            except (TypeError, ValueError):
                return default
        if op == "history":
            self._json(200, {"events": obj.before(num((q.get("before") or [""])[0], 0))})
            return
        since = num(self.headers.get("Last-Event-ID") or (q.get("since") or [""])[0], 0)
        tail = num((q.get("tail") or [""])[0], 0) or None
        mine = threading.Event()
        with self._streams_lock:
            self._chat_streams.append(mine)
            while len(self._chat_streams) > REMOTE_MAX_STREAMS:
                self._chat_streams.pop(0).set()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-store")
        self._gzip_stream()

        def write(data):
            self.wfile.write(data)
            self.wfile.flush()
        try:
            sys.modules["tabit_chat"].stream(
                obj, since, write, self.stop, mine, tail=None if since else tail)
        except OSError:
            pass
        finally:
            with self._streams_lock:
                if mine in self._chat_streams:
                    self._chat_streams.remove(mine)

    @staticmethod
    def _upload_name(raw):
        """A safe file name: no folders, no leading dot, letters (any script),
        digits and . _ - only, at most 100 characters. No spaces either: the
        path goes into a prompt, where a space would split it in two."""
        name = os.path.basename((raw or "").replace("\\", "/")).strip()
        name = re.sub(r"[^\w.\-]", "_", name).lstrip("._")[:100]
        return name or "upload"

    def _upload(self):
        """POST /api/upload?name=<file name>, raw bytes: save under
        ~/.local/share/tabit/uploads/<date>/ and answer its path. Never
        overwrites: a taken name gets -1, -2 ... added."""
        if not getattr(self.app, "_remote_send_on", False):
            self._json(403, {"error": "uploads come with typing (Settings > Remote)"})
            return
        try:
            size = int(self.headers.get("Content-Length") or -1)
        except ValueError:
            size = -1
        if size <= 0:
            self._json(400, {"error": "empty upload"})
            return
        if size > REMOTE_UPLOAD_MAX:
            self._json(413, {"error": "bigger than 25 MB"})
            return
        q = urllib.parse.parse_qs(self.path.partition("?")[2])
        name = self._upload_name((q.get("name") or [""])[0])
        folder = os.path.join(REMOTE_UPLOAD_DIR, time.strftime("%Y-%m-%d"))
        os.makedirs(folder, mode=0o700, exist_ok=True)
        stem, ext = os.path.splitext(name)
        for n in range(1000):
            path = os.path.join(folder, f"{stem}-{n}{ext}" if n else name)
            try:
                fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                break
            except FileExistsError:
                continue
        else:
            self._json(409, {"error": "too many files with that name"})
            return
        left = size
        try:
            with os.fdopen(fd, "wb") as f:
                while left > 0:
                    chunk = self.rfile.read(min(left, 1 << 16))
                    if not chunk:
                        raise OSError("upload cut short")
                    f.write(chunk)
                    left -= len(chunk)
        except OSError as e:
            try:
                os.unlink(path)
            except OSError:
                pass
            print(f"[remote] upload failed ({name}, {size - left}/{size} bytes): {e}",
                  file=sys.stderr)
            try:
                self._json(400, {"error": str(e)})
            except OSError:
                pass
            return
        print(f"[remote] upload -> {path} ({size} bytes)", file=sys.stderr)
        self._json(200, {"path": path, "size": size})

    @staticmethod
    def _file_problem(real):
        """Why the page may not open this (resolved) path, or None."""
        home = os.path.realpath(os.path.expanduser("~"))
        roots = [home, os.path.realpath("/tmp")]
        if not any(os.path.commonpath([real, r]) == r for r in roots):
            return "only files under your home or /tmp"
        conf = os.path.realpath(CONFIG_DIR)
        if os.path.commonpath([real, conf]) == conf:
            # tabit's own state: connect_last.json and the argv in
            # sessions.json can hold passwords
            return "that folder holds keys or passwords"
        parts = real.split(os.sep)
        if any(p in REMOTE_FILE_DENY_DIRS for p in parts) or any(
                a == ".config" and b in REMOTE_FILE_DENY_CONFIG
                for a, b in zip(parts, parts[1:])):
            return "that folder holds keys or passwords"
        if REMOTE_FILE_DENY_NAMES.search(os.path.basename(real)):
            return "that file looks like a key or a password"
        ext = os.path.splitext(real)[1].lower()
        if ext not in REMOTE_FILE_TEXT and ext not in REMOTE_FILE_IMAGE:
            return f"{ext or 'that'} files are not opened from the phone"
        return None

    def _dirs(self):
        """GET /api/dirs?path=: folders on this machine, for the new-tab picker.

        Names only, never file contents. The same switch as opening a tab.
        """
        if not getattr(self.app, "_remote_send_on", False):
            self._json(403, {"error": "managing tabs from the phone is off (Settings > Remote)"})
            return
        q = urllib.parse.parse_qs(self.path.partition("?")[2])
        raw = ((q.get("path") or ["~"])[0] or "~").strip() or "~"
        show_hidden = (q.get("hidden") or [""])[0] == "1"
        real = os.path.realpath(os.path.expanduser(raw))
        if not os.path.isdir(real):
            self._json(400, {"error": f"no such folder: {raw}"})
            return
        try:
            names = sorted(os.listdir(real), key=str.lower)
        except OSError as e:
            self._json(403, {"error": e.strerror or "cannot read it"})
            return
        dirs, more = [], False
        for name in names:
            if name in (".", "..") or (name.startswith(".") and not show_hidden):
                continue
            full = os.path.join(real, name)
            try:
                if not os.path.isdir(full):
                    continue
            except OSError:
                continue
            if len(dirs) >= 400:
                more = True
                break
            dirs.append({"name": name, "path": full})
        parent = os.path.dirname(real)
        home = os.path.realpath(os.path.expanduser("~"))
        if real == home:
            show = "~"
        elif real.startswith(home + os.sep):
            show = "~" + real[len(home):]
        else:
            show = real
        self._json(200, {
            "path": real,
            "show": show,
            "parent": None if parent == real else parent,
            "dirs": dirs,
            "more": more,
        })

    def _mkdir(self, body):
        """POST /api/dirs/new {"parent", "name"}: one new folder, for the picker.
        The name is one plain name: it cannot walk out of its parent."""
        if not getattr(self.app, "_remote_send_on", False):
            return 403, {"error": "managing tabs from the phone is off (Settings > Remote)"}
        parent = os.path.realpath(os.path.expanduser(str(body.get("parent") or "~")))
        name = str(body.get("name") or "").strip()
        if not name or len(name) > 200 or name in (".", "..") or "/" in name or "\0" in name:
            return 400, {"error": "a folder name of one plain word or phrase, no /"}
        if not os.path.isdir(parent):
            return 400, {"error": "no such folder: %s" % parent}
        path = os.path.join(parent, name)
        try:
            os.mkdir(path)
        except FileExistsError:
            return 409, {"error": "%s is already there" % name}
        except OSError as e:
            return 403, {"error": e.strerror or "cannot make it"}
        print(f"[remote] new folder {path}", file=sys.stderr)
        return 200, {"path": path}

    def _new_options(self):
        """GET /api/new-options: serial devices and connect defaults.

        Passwords, passcodes and gateway passwords stay on this machine.
        """
        if not getattr(self.app, "_remote_send_on", False):
            self._json(403, {"error": "managing tabs from the phone is off (Settings > Remote)"})
            return
        self._json(200, Tabit._remote_new_options())

    def _file(self):
        """GET /api/file?path=<abs or ~/...>[&render=1]: one file, read-only.

        Everything goes out with a sandbox CSP: an HTML file or a Markdown
        page with raw HTML in it can show, but cannot run a script in this
        origin (where /api/tabs/*/send lives).
        """
        q = urllib.parse.parse_qs(self.path.partition("?")[2])
        raw = (q.get("path") or [""])[0]
        render = (q.get("render") or [""])[0] == "1"
        if not getattr(self.app, "_remote_files_on", False):
            return self._file_err(403, "opening files from the phone is off (Settings > Remote)")
        if not raw.startswith(("/", "~/")):
            return self._file_err(400, "give a full path")
        real = os.path.realpath(os.path.expanduser(raw))     # symlinks resolved first
        why = self._file_problem(real)
        if why:
            return self._file_err(403, why)
        try:
            # O_NONBLOCK: a FIFO or device would wait forever for a writer
            fd = os.open(real, os.O_RDONLY | os.O_NONBLOCK)
            with os.fdopen(fd, "rb") as f:
                st = os.fstat(f.fileno())
                if not stat.S_ISREG(st.st_mode):
                    return self._file_err(403, "only plain files")
                if st.st_size > REMOTE_FILE_MAX:
                    return self._file_err(
                        413, "bigger than %d MB" % (REMOTE_FILE_MAX // (1024 * 1024)))
                data = f.read(REMOTE_FILE_MAX + 1)
        except OSError as e:
            return self._file_err(404, e.strerror or "cannot read it")
        ext = os.path.splitext(real)[1].lower()
        if ext in REMOTE_FILE_IMAGE and (render or ext != ".svg"):
            return self._file_send(REMOTE_FILE_IMAGE[ext], data)    # txt: an svg's source
        text = data.decode("utf-8", "replace")
        if render and ext in (".md", ".markdown") and HAS_MARKDOWN:
            # YAML front matter reads better as the block it is
            front = ""
            m = re.match(r"---\n(.*?)\n---\n", text, re.S)
            if m:
                front = "<pre>" + html_module.escape(m.group(1)) + "</pre>"
                text = text[m.end():]
            body = front + markdown_lib.markdown(
                text, extensions=["fenced_code", "tables", "nl2br", "sane_lists"])
            return self._file_send("text/html; charset=utf-8", self._doc_page(body))
        if render and ext in (".html", ".htm"):
            return self._file_send("text/html; charset=utf-8", data)
        if render:
            return self._file_send("text/html; charset=utf-8", self._doc_page(
                "<pre>" + html_module.escape(text) + "</pre>"))
        return self._file_send("text/plain; charset=utf-8", data)

    _DOC_CSS = (
        ":root{color-scheme:dark}body{background:#1a1b26;color:#c0caf5;font:15px/1.55 -apple-system,"
        "BlinkMacSystemFont,sans-serif;margin:0;padding:14px 16px 40px;"
        "word-wrap:break-word}a{color:#7aa2f7}h1,h2,h3{line-height:1.25}"
        "h1{font-size:22px}h2{font-size:19px}h3{font-size:16px}"
        "code,pre{font:12.5px/1.45 ui-monospace,Menlo,monospace;"
        "background:#24283b;border-radius:6px}code{padding:1px 4px}"
        "pre{padding:10px;overflow:auto;white-space:pre}"
        "pre code{padding:0;background:none}table{border-collapse:collapse;"
        "display:block;overflow:auto}td,th{border:1px solid #2f3549;"
        "padding:4px 8px}blockquote{border-left:3px solid #414868;margin:0;"
        "padding-left:12px;color:#a9b1d6}img{max-width:100%}")

    @classmethod
    def _doc_page(cls, body_html):
        return ("<!doctype html><meta charset=utf-8><meta name=viewport "
                "content='width=device-width,initial-scale=1'><style>"
                + cls._DOC_CSS + "</style>" + body_html).encode()

    def _file_send(self, ctype, data):
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        # no scripts, no forms, its own opaque origin; images inline only
        # frame-ancestors: shown in tabit's own viewer only, no other site's frame
        self.send_header("Content-Security-Policy",
                         "sandbox; default-src 'none'; img-src data:; style-src 'unsafe-inline'; "
                         "frame-ancestors 'self'")
        self.end_headers()
        self.wfile.write(data)

    def _file_err(self, code, msg):
        self._file_send_code(code, self._doc_page(
            "<p style='color:#f7768e'>" + html_module.escape(msg) + "</p>"))

    def _file_send_code(self, code, data):
        self.send_response(code)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Content-Security-Policy", "sandbox; default-src 'none'; style-src 'unsafe-inline'")
        self.end_headers()
        self.wfile.write(data)

    _streams = []                   # stop events of open /api/events, oldest first
    _streams_lock = threading.Lock()

    def _events(self):
        mine = threading.Event()
        with self._streams_lock:
            self._streams.append(mine)
            while len(self._streams) > REMOTE_MAX_STREAMS:
                self._streams.pop(0).set()      # the oldest gives way
        try:
            self._stream(mine)
        finally:
            with self._streams_lock:
                if mine in self._streams:
                    self._streams.remove(mine)

    def _stream(self, mine):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-store")
        self._gzip_stream()
        last = None
        try:
            while True:
                snap = self.app._remote_call(self.app._remote_snapshot)
                key = snap and json.dumps(
                    {k: v for k, v in snap.items() if k != "time"},
                    sort_keys=True)
                if not (isinstance(snap, dict) and "tabs" in snap):
                    key = last                  # busy or an error: not a status
                if key != last:
                    last = key
                    self.wfile.write(b"event: status\ndata: "
                                     + json.dumps(snap).encode() + b"\n\n")
                else:
                    # a named event, so the page sees the link is alive and
                    # can say when it last checked; also shows us
                    # (BrokenPipe) when the page has gone away
                    self.wfile.write(b"event: alive\ndata: {}\n\n")
                self.wfile.flush()
                end = time.monotonic() + REMOTE_PUSH_EVERY
                while time.monotonic() < end:   # a kicked stream ends within 1 s
                    if self.stop.wait(min(1, max(0.01, end - time.monotonic()))):
                        return
                    if mine.is_set():
                        # pushed out by a newer page: come back later, not
                        # at once to push out another one in turn
                        self.wfile.write(b"retry: 30000\n\n")
                        self.wfile.flush()
                        return
        except (BrokenPipeError, ConnectionResetError, OSError):
            return


class Tabit(Gtk.Window):
    def __init__(self):
        super().__init__(title="tabit")
        self.set_default_size(1100, 700)
        self._set_app_icon()
        self.connect("delete-event", self._on_delete_event)
        self.connect("destroy", Gtk.main_quit)
        self.connect("key-press-event", self._on_window_key)
        self.connect("key-release-event", self._on_window_key_release)
        self.connect("focus-out-event", self._on_window_focus_out)
        self._dwelt_row = None       # tab the user is settled on
        self._prev_dwelt_row = None  # the one before it — Ctrl+Tab's target
        self._dwell_row = None       # candidate waiting out TAB_DWELL_MS
        self._dwell_mods = 0         # modifiers held when it was selected
        self._dwell_src = None
        self._dwell_elapsed = False
        # Full app quit must leave tmux sessions alive for painless resume/
        # Attach after restart. Only intentional single-tab close kills them;
        # a tab becoming exited leaves the session for the user to inspect.
        self._shutting_down = False
        self._counter = 0
        self._order_seq = 0
        self._open_dialogs = set()
        self._single_dialogs = {}  # key -> the one open dialog of that kind
        self._save_src = None  # debounced sessions.json write
        self._keys = self._load_keys()  # action -> (keyval, mods)
        self.theme = self._load_settings().get("theme", "tokyo-night")
        CSS_PROVIDER.load_from_data(get_theme_css(self.theme))

        # Content panes hold at most one page each (direct child of frame).
        # Inactive pages stay unparented and alive via row.page — avoids
        # Gtk.Stack+VTE preferred-width clipping (left half of pane empty).
        self._right_row = None          # session pinned to right pane
        self._split_on = False
        self._focus_pane = "left"       # "left" | "right"
        self._clamping = False          # re-entry guard for _clamp_center_split
        self._grip_drag = None          # live middle-column drag, see _slide_middle
        # Legacy alias: some code still says self.stack; unused for display.
        self.stack = None
        self.stack_left = None
        self.stack_right = None
        self.listbox = Gtk.ListBox()
        # sort by row._order so reorder is a swap, not remove/insert
        self.listbox.set_sort_func(lambda a, b, _d: a._order - b._order, None)
        # click selects without grabbing keyboard focus (avoids theme focus ring flash)
        self.listbox.set_focus_on_click(False)
        self.listbox.connect("row-selected", self._on_row_selected)
        self._marked = set()  # rows Ctrl+clicked for a group action
        settings = self._load_settings()
        gn = settings.get("group_names", {})
        self._group_names = ({k: v for k, v in gn.items()
                              if isinstance(v, str)}
                             if isinstance(gn, dict) else {})
        cg = settings.get("collapsed_groups", [])
        self._collapsed_groups = ({c for c in cg if isinstance(c, str)}
                                  if isinstance(cg, list) else set())

        self.sidebar = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
        self.sidebar.get_style_context().add_class("sidebar")
        self.sidebar.set_size_request(175, -1)  # min width; actual set by paned
        self.sidebar.pack_start(self._make_list_header("SESSIONS"),
                                False, False, 0)
        self.sidebar_scroll = Gtk.ScrolledWindow()
        self.sidebar_scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        self.sidebar_scroll.add(self.listbox)
        # Overlay peeks: AI attention status for tabs outside the viewport
        # (float over list edges — no layout reflow when shown/hidden).
        self._sidebar_overlay = Gtk.Overlay()
        self._sidebar_overlay.add(self.sidebar_scroll)
        self.ai_peek_top = self._make_ai_peek_bar("top")
        self.ai_peek_bottom = self._make_ai_peek_bar("bottom")
        self._sidebar_overlay.add_overlay(self.ai_peek_top)
        self._sidebar_overlay.add_overlay(self.ai_peek_bottom)
        self.sidebar.pack_start(self._sidebar_overlay, True, True, 0)
        self._ai_summary_src = None
        self._ai_peek_targets = {"above": {}, "below": {}}
        self._ai_peek_cycle = {}
        adj = self.sidebar_scroll.get_vadjustment()
        adj.connect("value-changed",
                    lambda *_: self._schedule_ai_summary_refresh(from_scroll=True))
        adj.connect("changed",
                    lambda *_: self._schedule_ai_summary_refresh(from_scroll=True))
        self.listbox.connect(
            "size-allocate",
            lambda *_a: self._schedule_ai_summary_refresh())
        adders = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
        adders.get_style_context().add_class("adder")
        for side in ("start", "end", "bottom"):
            getattr(adders, f"set_margin_{side}")(4)

        action_grid = Gtk.Grid(row_spacing=2, column_spacing=4)
        button_items = [
            ("+ Serial", "network-wired-symbolic", self._on_add_serial,
             "new_serial"),
            ("+ Terminal", "utilities-terminal-symbolic",
             self._on_add_shell,
             "new_shell"),
            ("+ AI", ICON_AI, self._on_add_ai, "new_ai"),
        ]
        if HAS_SSH_TOOL:
            button_items.append(("+ Connect", ICON_CONNECT,
                                 self._on_add_connect, "new_connect"))
        button_items.extend([
            ("+ Open", ICON_NOTE, self._on_add_note, "new_note"),
            ("+ Command", ICON_COMMAND, self._on_add_command, "new_command"),
            ("+ tmux", ICON_TMUX, self._on_add_tmux, "new_tmux"),
        ])

        # action -> the label showing its key, so Shortcuts… can refresh them.
        self._accel_labels = {}
        for i, (text, icon, handler, action) in enumerate(button_items):
            btn = Gtk.Button()
            btn.add(self._adder_button_box(text, icon, action))
            btn.connect("clicked", handler)
            btn.set_hexpand(True)
            col = i % 2
            row_idx = i // 2
            action_grid.attach(btn, col, row_idx, 1, 1)

        adders.pack_start(action_grid, False, False, 0)
        self._refresh_accel_labels()

        system_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
        system_box.set_margin_top(6)
        for text, icon, handler in (
                ("Settings…", "preferences-system-symbolic",
                 self._on_edit_settings),
                ("Shortcuts…", "input-keyboard-symbolic",
                 self._on_edit_keys)):
            btn = Gtk.Button(label=text)
            btn.set_image(Gtk.Image.new_from_icon_name(
                icon, Gtk.IconSize.MENU))
            btn.set_always_show_image(True)
            btn.set_image_position(Gtk.PositionType.LEFT)
            btn.connect("clicked", handler)
            btn.set_hexpand(True)
            system_box.pack_start(btn, True, True, 0)

        adders.pack_start(system_box, False, False, 0)
        self._remote_srv = None
        self._remote_url = ""
        self._local_srv = None
        self._local_url = ""
        self._chat_manager = None
        self._chat_lock = threading.Lock()
        self._remote_send_on = False
        self._remote_files_on = False
        self._remote_update = None          # the phone's update job
        self._remote_login = None           # the phone's claude login
        self._remote_label = Gtk.Label(xalign=0)
        self._remote_label.set_margin_top(4)
        self._remote_label.set_ellipsize(Pango.EllipsizeMode.END)
        self._remote_label.set_no_show_all(True)
        self._remote_label.connect(
            "activate-link", lambda _l, uri: (self._open_uri(uri), True)[1])
        self._remote_pending = None
        adders.pack_start(self._remote_label, False, False, 0)
        GLib.idle_add(lambda: (self._remote_sync(), False)[1])
        self.sidebar.pack_start(adders, False, False, 0)
        self.ai_status_bar = self._make_ai_status_bar()
        self.sidebar.pack_start(self.ai_status_bar, False, False, 0)

        # Content area: optional left|right split. Each frame packs a header
        # (when split) + exactly one session page. Drag the paned handle.
        self._left_frame = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        self._left_frame.set_hexpand(True)
        self._left_frame.set_vexpand(True)
        self._left_frame.set_halign(Gtk.Align.FILL)
        self._left_frame.set_valign(Gtk.Align.FILL)
        self._left_frame.get_style_context().add_class("pane-frame")
        self._left_frame.get_style_context().add_class("pane-focused")
        self._left_pane_header, self._left_pane_label = self._make_pane_header(
            "L", "Left pane")
        self._left_frame.pack_start(self._left_pane_header, False, False, 0)
        self._right_frame = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        self._right_frame.set_hexpand(True)
        self._right_frame.set_vexpand(True)
        self._right_frame.set_halign(Gtk.Align.FILL)
        self._right_frame.set_valign(Gtk.Align.FILL)
        self._right_frame.get_style_context().add_class("pane-frame")
        self._right_pane_header, self._right_pane_label = self._make_pane_header(
            "R", "Right pane")
        self._right_frame.pack_start(self._right_pane_header, False, False, 0)
        self._right_frame.set_no_show_all(True)
        self._right_frame.hide()
        self._left_row = None  # session shown in left pane (may differ from list sel)
        # Nested paneds: outer = self._paned; content L|R = split_paned;
        # when tab list is centered: center_paned = L | sidebar
        self.split_paned = Gtk.Paned(orientation=Gtk.Orientation.HORIZONTAL)
        self.split_paned.get_style_context().add_class("content-split")
        self.split_paned.set_wide_handle(True)
        self.split_paned.connect(
            "button-release-event", self._on_split_paned_released)
        self.split_paned.connect(
            "notify::position", lambda *_a: self._schedule_term_resize())
        self._center_paned = Gtk.Paned(orientation=Gtk.Orientation.HORIZONTAL)
        self._center_paned.get_style_context().add_class("content-split")
        self._center_paned.set_wide_handle(True)
        self._center_paned.connect(
            "button-release-event", self._on_sidebar_paned_released)
        self._center_paned.connect(
            "notify::position", lambda *_a: self._schedule_term_resize())
        self._term_resize_src = None
        self.connect("set-focus", self._on_window_set_focus)

        self._paned = Gtk.Paned(orientation=Gtk.Orientation.HORIZONTAL)
        self._paned.connect(
            "button-release-event", self._on_sidebar_paned_released)
        self._paned.connect("notify::position", self._on_outer_position)
        # In-app popups float over the whole window, so they can be lined
        # up on the tab list's edge whichever way the panes are arranged.
        # Nothing ever unparents _paned, so the overlay is a one-off
        # wrapper.
        self._toast_overlay = Gtk.Overlay()
        self._toast_overlay.add(self._paned)
        # The control row sits over the popups rather than among them, so
        # it stays out of the list the popups are counted in.
        self._toast_stack = Gtk.Box(orientation=Gtk.Orientation.VERTICAL,
                                    spacing=4)
        self._toast_stack.get_style_context().add_class("ai-toast-stack")
        for side in ("top", "bottom", "start", "end"):
            getattr(self._toast_stack, "set_margin_" + side)(10)
        ctrl = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        ctrl.set_halign(Gtk.Align.END)
        # Two targets, not one row that does both: Clear all next to an
        # expander that covers the whole row is a button you cannot hit.
        self._toast_more = Gtk.Button()
        self._toast_more.set_relief(Gtk.ReliefStyle.NONE)
        self._toast_more.get_style_context().add_class("ai-toast-clear")
        self._toast_more.set_no_show_all(True)
        self._toast_more.connect("clicked", self._on_toast_more)
        ctrl.pack_start(self._toast_more, False, False, 0)
        self._toast_clear = Gtk.Button(label="Clear all")
        self._toast_clear.set_relief(Gtk.ReliefStyle.NONE)
        self._toast_clear.get_style_context().add_class("ai-toast-clear")
        self._toast_clear.set_no_show_all(True)
        self._toast_clear.connect("clicked", lambda *_a: self._clear_toasts())
        ctrl.pack_start(self._toast_clear, False, False, 0)
        self._toast_stack.pack_start(ctrl, False, False, 0)
        self._toast_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL,
                                  spacing=4)
        self._toast_stack.pack_start(self._toast_box, False, False, 0)
        self._toast_stack.set_no_show_all(True)
        self._toast_stack.hide()
        self._toast_overlay.add_overlay(self._toast_stack)
        # Notifications are one ordered list, oldest first; the stack is
        # drawn from it. Nothing is ever dropped to make room.
        self._toast_notes = []
        self._toast_expanded = False
        self._toast_tick_src = None
        self._toast_room_seen = -1
        self.connect("size-allocate", self._on_toast_resize)
        self.add(self._toast_overlay)
        self._sidebar_position = self._load_settings().get(
            "sidebar_position", "left") or "left"
        self._apply_sidebar_layout()

        # One-time move from the old global switch: tabs saved before each
        # tab kept its own choice still carry the tries, and a user with
        # the switch on expects them to start fresh once more.
        st = self._load_settings()
        ai_migrate = (st.get("ai_fresh_on_restore", False)
                      and not st.get("ai_resume_per_tab", False))
        # claude AI tabs load this file; without it they would not start.
        # grok loads its file from ~/.grok/hooks the next time it starts
        _ensure_claude_hooks()
        _ensure_claude_statusline()
        _ensure_grok_hooks()
        _ensure_codex_notify()
        # Keep collapsed_groups from settings; do not expand while replaying sessions.
        self._restoring_sessions = True
        last_row = None
        self._unrestored = []
        for s in self._load_sessions():
            r = None
            try:
                argv = s.get("argv") or []
                if argv and argv[0] == NOTE_SENTINEL:
                    path = argv[1] if len(argv) > 1 and argv[1] else None
                    lab = s.get("label") or None
                    if lab and lab.endswith(" *"):
                        lab = lab[:-2]
                    r = self._add_note_session(path=path, label=lab,
                                               sub=s.get("sub"))
                    if (r is not None and s.get("preview")
                            and not getattr(r, "note_unloaded", None)):
                        # A file reopens showing what it was showing.
                        self._note_set_preview(r, True)
                else:
                    # Each AI tab stored its own "resume when tabit reopens"
                    # choice in its argv; run it as saved.
                    argv = s["argv"]
                    if ai_migrate and _is_ai_icon(s.get("icon")):
                        argv = self._ai_argv_plain(argv)
                    inner, sess = self._ai_tmux_unwrap(argv)
                    if sess is not None:
                        # a wrapper saved by an older tabit: exact targets
                        argv = self._ai_tmux_argv(inner, sess)
                    sub = s.get("sub")
                    if _is_ai_icon(s.get("icon")):
                        sub = self._ai_account_sub(argv, sub)
                    r = self._add_session(s["label"], argv, s["icon"],
                                          sub, s.get("cwd"),
                                          s.get("track_cwd", False),
                                          asleep=bool(s.get("asleep"))
                                          and _is_ai_icon(s.get("icon")),
                                          exited=bool(s.get("exited"))
                                          and _is_ai_icon(s.get("icon")))
                if r is not None and s.get("tg"):
                    r.tg_id = s["tg"]
                if r is not None and s.get("hunt"):
                    r.ai_hunt = True
                if r is not None and isinstance(s.get("ai_sessions"), dict):
                    r.ai_sessions = {k: v for k, v in s["ai_sessions"].items()
                                     if isinstance(k, str) and isinstance(v, str)
                                     and re.fullmatch(_UUID_RE, v)}
                # A short name is an address. The dialog will not hand
                # out a duplicate, but a hand-edited or hand-copied
                # sessions.json can, and then a task typed on a phone
                # goes to whichever tab was restored first.
                if (r is not None and s.get("tgname")
                        and self._tg_name_free(s["tgname"], keep=r)):
                    r.tg_name = s["tgname"]
                color = s.get("color")
                if color and r is not None:  # restore the tab-group stripe on the new row
                    self._apply_group(r, color)
                if r is not None:
                    last_row = r
                    r._restored = True
            except Exception as e:
                # a hand edit, or a field from a newer tabit: skip it here,
                # but keep it in the file rather than drop it on next save
                print(f"[tabit] tab not restored ({e!r}): {s!r}"[:300],
                      file=sys.stderr)
                if r is None:
                    self._unrestored.append(s)
        self._restoring_sessions = False
        if not st.get("ai_resume_per_tab", False):
            self._save_settings({"ai_resume_per_tab": True})
        self._relayout()  # build group headers + cluster + apply collapse
        # Prefer a visible (non-collapsed-member) row so we do not auto-expand
        if last_row is not None:
            pick = last_row
            if (getattr(pick, "group_color", None) in self._collapsed_groups
                    and getattr(pick, "kind", None) != "group_header"):
                hdr = self._group_header_row(pick.group_color)
                if hdr is not None:
                    pick = hdr
            self.listbox.select_row(pick)
        if not self.listbox.get_children():
            self._on_add_shell(None)
        # Restore L|R pin after sessions exist (deferred so allocation is ready)
        GLib.idle_add(self._restore_split_from_settings)
        # AI status: load manifests after first paint (avoid startup freeze)
        self._agent_store = None
        GLib.idle_add(self._deferred_init_agent_store)
        # a hook that just wrote a state shows at once, not at the next poll
        try:
            self._agent_hook_mon = Gio.File.new_for_path(
                AGENT_HOOK_DIR).monitor_directory(Gio.FileMonitorFlags.NONE, None)
            self._agent_hook_mon.connect("changed", self._on_agent_hook_changed)
        except GLib.Error:
            self._agent_hook_mon = None
        GLib.timeout_add_seconds(self._AGENT_POLL_SEC, self._poll_ai_agent_statuses)
        GLib.timeout_add_seconds(self._AI_HUNT_SEC, self._ai_hunt_session_ids)
        # what the tabit before a restart spawned exits later: wait for it
        GLib.idle_add(_reap_tick, False)
        GLib.timeout_add_seconds(60, _reap_tick, True)
        _tmux_apply_user_conf()
        GLib.idle_add(self._check_weekly_auto_update)
        # old uploads go, when Settings > Remote says so: now, then hourly
        self._uploads_cleaning = False
        GLib.timeout_add_seconds(20, lambda: self._uploads_tick() and False)
        GLib.timeout_add_seconds(3600, self._uploads_tick)
        # memory low: idle AI tabs sleep before systemd-oomd kills something
        self._mem_high = 0
        self._mem_wait = 0.0
        GLib.timeout_add_seconds(AI_SLEEP_POLL_SEC, self._ai_sleep_tick)
        # Tabit Chat runs from the start, not from the first /chat: it carries
        # @name messages between AI tabs. Off the GTK thread: it asks tabit.
        GLib.timeout_add_seconds(5, lambda: threading.Thread(
            target=self._chat_mgr, daemon=True).start() and False)
        self._tg_start_listening()
        self._tg_watch_replies()
        # Second launcher click writes tabit.raise — present this window
        GLib.timeout_add(400, self._poll_raise_request)

    def _poll_raise_request(self):
        """Respond to a second app launch: bring this window to the front."""
        path = _raise_request_path()
        if os.path.isfile(path):
            try:
                os.remove(path)
            except OSError:
                pass
            try:
                self.present()
                self.set_keep_above(True)

                def _drop_above():
                    try:
                        self.set_keep_above(False)
                    except Exception:
                        pass
                    return False

                GLib.timeout_add(300, _drop_above)
            except Exception:
                pass
        return True  # keep polling

    # --- sessions ---------------------------------------------------------

    @staticmethod
    def _load_sessions():
        try:
            with open(SESSIONS_FILE) as f:
                data = json.load(f)
            if isinstance(data, list):
                return data
            if not _set_aside(SESSIONS_FILE):   # JSON, but not a tab list
                Tabit._sessions_unreadable = True
            return []
        except ValueError:
            if not _set_aside(SESSIONS_FILE):
                Tabit._sessions_unreadable = True
            return []
        except FileNotFoundError:
            return []
        except OSError as e:
            # there but not readable (owned by root after a sudo run...):
            # a save now would replace every tab with what is open now
            Tabit._sessions_unreadable = True
            print(f"[tabit] cannot read {SESSIONS_FILE} ({e}); "
                  "tabs will not be saved this run", file=sys.stderr)
            return []

    def _on_term_spawned(self, _term, pid, _error, row):
        # keep the child pid so we can read its cwd on save
        row.pid = pid if pid and pid > 0 else None
        row._spawned_at = time.monotonic()
        # the session this run really holds: the rename dialog may change
        # argv for the next start, which must not change what a close kills
        row._live_tmux = self._row_tmux_session(row)
        self._refresh_term_cwd(row)

    def _refresh_term_cwd(self, row):
        if row.dead or not getattr(row, "track_cwd", False):
            return
        cwd = self._term_cwd(row)
        if not cwd:
            return
        home = GLib.get_home_dir()
        if cwd == home:
            shown = "~"
        elif cwd.startswith(home + "/"):
            shown = "~" + cwd[len(home):]
        else:
            shown = cwd
        # long path: keep first level + "..." + last level
        parts = shown.split("/")
        if len(parts) > 3:
            shown = "/".join(parts[:2] + ["..."] + parts[-1:])
        if shown == row.sub_text:
            return
        row.sub_text = shown
        row.subtitle.set_text(shown)
        row.subtitle.set_no_show_all(False)
        row.subtitle.show()
        row.session_label = f"{row.title_text} {shown}"
        # persist the new cwd soon, so a restart (even an abrupt kill) keeps it
        self._save_sessions_soon()

    @staticmethod
    def _term_cwd(row):
        pid = getattr(row, "pid", None)
        if not pid:
            return None
        try:
            return os.readlink("/proc/%d/cwd" % pid)
        except OSError:
            return None

    def _save_sessions(self):
        if getattr(self, "_sessions_unreadable", False):
            return
        data = []
        for r in self._session_rows():  # skip group-header rows
            is_dead = getattr(r, "dead", False)
            is_asleep = getattr(r, "_asleep", False)
            is_died_young = getattr(r, "_died_young", False)
            keep_exited_ai = (is_dead and not is_asleep and not is_died_young
                              and _is_ai_icon(getattr(r, "icon_name", None)))
            if is_dead and not is_died_young and not is_asleep and not keep_exited_ai:
                # Exited non-AI tabs must not resurrect as live processes on restart
                continue
            entry = {"label": r.title_text, "sub": r.sub_text,
                     "argv": r.argv, "icon": r.icon_name}
            if getattr(r, "track_cwd", False):
                entry["track_cwd"] = True
                entry["sub"] = ""  # sub is the live cwd; recompute on reload
            cwd = self._term_cwd(r)
            if cwd is None and getattr(r, "dead", False):
                cwd = getattr(r, "_cwd_saved", None)    # no /proc for it now
            wanted = getattr(r, "_cwd_wanted", None)
            if wanted and cwd in (None, GLib.get_home_dir()):
                cwd = wanted
            elif cwd:
                r._cwd_wanted = None        # it moved on: that is its folder now
            if cwd:
                entry["cwd"] = cwd
            if getattr(r, "group_color", None):
                entry["color"] = r.group_color
            if getattr(r, "preview_on", False):
                entry["preview"] = True
            # Telegram addresses a tab by an id that outlives its name,
            # and only tabs with a short name take tasks at all.
            if getattr(r, "tg_id", None):
                entry["tg"] = r.tg_id
            if getattr(r, "tg_name", None):
                entry["tgname"] = r.tg_name
            if getattr(r, "ai_hunt", False):
                entry["hunt"] = True
            if getattr(r, "ai_sessions", None):
                entry["ai_sessions"] = dict(r.ai_sessions)   # each AI's conversation, for a switch back
            if is_asleep:
                entry["asleep"] = True      # restored asleep: it wakes when opened
            elif keep_exited_ai:
                entry["exited"] = True      # restored exited: Resume tab brings it back
            data.append(entry)
        # entries the restore could not open stay as they were
        data += getattr(self, "_unrestored", [])
        # private: a + Connect tab's command line holds its password
        _write_json(SESSIONS_FILE, data, mode=0o600)

    def _save_sessions_soon(self):
        # key-repeat can fire many moves; coalesce disk writes
        if self._save_src is not None:
            GLib.source_remove(self._save_src)
        self._save_src = GLib.timeout_add(150, self._save_sessions_now)

    def _save_sessions_now(self):
        self._save_src = None
        self._save_sessions()
        return False

    @staticmethod
    def _session_icon(icon_name):
        if _is_ai_icon(icon_name):
            svg = AI_TMUX_ICON_SVG if icon_name == ICON_AI_TMUX else AI_ICON_SVG
            try:
                loader = GdkPixbuf.PixbufLoader.new_with_type("svg")
                loader.set_size(16, 16)
                loader.write(svg)
                loader.close()
                return Gtk.Image.new_from_pixbuf(loader.get_pixbuf())
            except GLib.Error:
                pass
            return Gtk.Image.new_from_icon_name("applications-science-symbolic",
                                                Gtk.IconSize.MENU)
        if icon_name == ICON_CONNECT_TMUX:
            try:
                loader = GdkPixbuf.PixbufLoader.new_with_type("svg")
                loader.set_size(16, 16)
                loader.write(CONNECT_TMUX_ICON_SVG)
                loader.close()
                return Gtk.Image.new_from_pixbuf(loader.get_pixbuf())
            except GLib.Error:
                pass
            icon_name = ICON_CONNECT  # fall back to the plain teal mark
        img = Gtk.Image.new_from_icon_name(icon_name, Gtk.IconSize.MENU)
        # per-type color for symbolic icons (recolored via CSS `color`)
        cls = ICON_CLASS.get(icon_name)
        if cls:
            img.get_style_context().add_class(cls)
        return img

    def _set_row_icon(self, row, icon_name):
        """Swap the sidebar icon in place (AI ↔ AI+tmux)."""
        if getattr(row, "icon_name", None) == icon_name and getattr(row, "icon_img", None):
            return
        new = self._session_icon(icon_name)
        old = getattr(row, "icon_img", None)
        if old is not None:
            parent = old.get_parent()
            if parent is not None:
                parent.remove(old)
                parent.pack_start(new, False, False, 0)
                parent.reorder_child(new, 1)
                new.show()
        row.icon_img = new
        row.icon_name = icon_name

    def _make_sidebar_row(self, label, sub, icon_name, tooltip):
        """Build the shared left-tab chrome; caller fills row.page / kind."""
        row = Gtk.ListBoxRow()
        row.set_focus_on_click(False)
        hit = Gtk.EventBox()
        hit.set_visible_window(True)
        hit.set_above_child(False)
        hit.set_can_focus(False)
        hit.set_focus_on_click(False)
        box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        group_bar = Gtk.Box()
        group_bar.set_size_request(4, -1)
        group_bar.get_style_context().add_class("group-bar")
        box.pack_start(group_bar, False, False, 0)
        icon_img = self._session_icon(icon_name)
        box.pack_start(icon_img, False, False, 0)
        # L/R after icon when this session is in a content pane (split mode)
        pin_badge = Gtk.Label(label="")
        pin_badge.get_style_context().add_class("pin-badge")
        pin_badge.set_no_show_all(True)
        pin_badge.hide()
        box.pack_start(pin_badge, False, False, 0)
        titles = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        title = Gtk.Label(label=label)
        title.set_ellipsize(Pango.EllipsizeMode.END)
        title.set_xalign(0)
        titles.pack_start(title, False, False, 0)
        subtitle = Gtk.Label(label=sub or "")
        subtitle.set_ellipsize(Pango.EllipsizeMode.END)
        subtitle.set_xalign(0)
        subtitle.get_style_context().add_class("session-sub")
        subtitle.set_no_show_all(not sub)
        titles.pack_start(subtitle, False, False, 0)
        box.pack_start(titles, True, True, 0)
        # AI agent status: media icons (play/pause) or bold glyphs (? ✓ ✕)
        agent_status = Gtk.Image()
        agent_status.set_pixel_size(15)
        agent_status.get_style_context().add_class("agent-status")
        agent_status.set_no_show_all(True)
        box.pack_start(agent_status, False, False, 0)
        agent_glyph = Gtk.Label(label="")
        agent_glyph.set_xalign(0.5)
        agent_glyph.get_style_context().add_class("agent-status-glyph")
        agent_glyph.set_no_show_all(True)
        box.pack_start(agent_glyph, False, False, 0)
        dot = Gtk.Label(label="●")
        dot.get_style_context().add_class("activity")
        dot.set_no_show_all(True)
        box.pack_start(dot, False, False, 0)
        close = Gtk.Button.new_from_icon_name("window-close-symbolic",
                                              Gtk.IconSize.MENU)
        close.set_relief(Gtk.ReliefStyle.NONE)
        close.get_style_context().add_class("close")
        close.connect("clicked", lambda *_: self._close_session(row))
        box.pack_start(close, False, False, 0)
        hit.add(box)
        hit.connect("button-press-event", self._on_tab_button, row)
        row.add(hit)
        self._enable_row_dnd(row, hit)
        row.set_tooltip_text(tooltip or "")
        row.session_label = f"{label} {sub}" if sub else label
        row.title_text = label
        row.title_label = title
        row.sub_text = sub
        row.icon_name = icon_name
        row.icon_img = icon_img
        row.subtitle = subtitle
        row.dot = dot
        row.pin_badge = pin_badge
        row.agent_status_lbl = agent_status
        row.agent_status_glyph = agent_glyph
        row.agent_status = None
        row._agent_status_src = None
        row.group_bar = group_bar
        row.group_color = None
        row.dead = False
        row.kind = "term"
        row.term = None
        row.view = None
        row.buffer = None
        row.file_path = None
        row.cmd_bar = None
        return row

    def _get_active_group_color(self):
        selected = self.listbox.get_selected_row()
        if selected is not None:
            g = getattr(selected, "group_color", None)
            if g:
                return g
        left = getattr(self, "_left_row", None)
        if left is not None:
            return getattr(left, "group_color", None)
        return None

    def _place_tab_row(self, row, page):
        """Insert row under selection, show, select, persist.

        New tabs inherit the focused work group (any tab type — AI, Connect,
        Serial, plain tmux, …). If nothing is focused / no group, stay
        ungrouped. During restore from sessions.json we skip auto-join
        (saved color is applied by the restore loop) and skip select —
        selecting members was expanding groups and wiping collapsed_groups
        on every restart.
        """
        self._counter += 1
        row._stack_name = f"session-{self._counter}"
        page.set_hexpand(True)
        page.set_vexpand(True)
        row.page = page
        row._pane = None  # attached on select / pin
        restoring = getattr(self, "_restoring_sessions", False)
        # opened from the phone: the page picks the group, and the desk
        # keeps the tab it shows
        remote = getattr(self, "_remote_placing", False)
        if not restoring and not remote:
            cur_group = self._get_active_group_color()
            if cur_group:
                row.group_color = cur_group
                self._apply_group(row, cur_group)
                if cur_group in self._collapsed_groups:
                    self._collapsed_groups.discard(cur_group)
                    self._save_collapsed_groups()
        selected = self.listbox.get_selected_row()
        if selected is not None:
            row._order = selected._order + 1
            for r in self.listbox.get_children():
                if r._order >= row._order:
                    r._order += 1
        else:
            row._order = self._order_seq
        self._order_seq = max(self._order_seq, row._order) + 1
        self.listbox.add(row)
        self._relayout()  # keep group members clustered under their header
        if not restoring:
            if not remote:
                self.listbox.select_row(row)
            self._save_sessions()

    def _apply_term_colors(self, term, theme_info=None):
        if theme_info is None:
            theme_info = get_theme_colors(getattr(self, "theme", "tokyo-night"))
        fg, bg = Gdk.RGBA(), Gdk.RGBA()
        fg.parse(theme_info["fg"])
        bg.parse(theme_info["bg"])
        palette = []
        for hex_color in theme_info["palette"]:
            c = Gdk.RGBA()
            c.parse(hex_color)
            palette.append(c)
        term.set_colors(fg, bg, palette)

    def _apply_term_font(self, term):
        settings = self._load_settings()
        family = settings.get("term_font", "Monospace")
        size = settings.get("term_font_size", 12)
        font_desc = Pango.FontDescription.from_string(f"{family} {size}")
        term.set_font(font_desc)
        try:
            line_spacing = float(settings.get("term_line_spacing", 1.20))
        except (TypeError, ValueError):
            line_spacing = 1.20
        # VTE accepts 1.0–2.0.  Clamp hand-edited settings rather than letting
        # an invalid value break terminal creation.
        line_spacing = max(1.0, min(2.0, line_spacing))
        if hasattr(term, "set_cell_height_scale"):
            term.set_cell_height_scale(line_spacing)

    def _apply_editor_font(self, font_family=None, font_size=None):
        if font_family is None or font_size is None:
            settings = self._load_settings()
            font_family = settings.get("term_font", "Monospace")
            font_size = settings.get("term_font_size", 12)
        font_desc = Pango.FontDescription.from_string(f"{font_family} {font_size}")
        for row in self.listbox.get_children():
            if getattr(row, "kind", None) == "note" and getattr(row, "view", None) is not None:
                row.view.override_font(font_desc)

    def _apply_theme(self, theme_key):
        self.theme = theme_key
        theme_info = get_theme_colors(theme_key)
        CSS_PROVIDER.load_from_data(get_theme_css(theme_key))
        for row in self.listbox.get_children():
            if getattr(row, "kind", None) == "term" and getattr(row, "term", None) is not None:
                self._apply_term_colors(row.term, theme_info)
                self._apply_term_font(row.term)
        self._apply_editor_font()

    def _scrollback_lines_for_argv(self, argv):
        """Return bounded VTE scrollback when tmux already buffers history."""
        if self._ai_tmux_unwrap(argv)[1] is not None:
            return TMUX_SCROLLBACK_LINES
        if self._tmux_session_from_argv(argv) is not None:
            return TMUX_SCROLLBACK_LINES
        return PLAIN_SCROLLBACK_LINES

    def _add_session(self, label, argv, icon_name, sub=None, cwd=None,
                     track_cwd=False, launch_argv=None, asleep=False,
                     exited=False):
        """argv is what the tab keeps and runs again after a restart;
        launch_argv, when given, is what runs this first time instead.
        asleep: an AI tab put to sleep for memory, started when opened.
        exited: an AI tab that exited before restart, kept until resumed or closed."""
        term = Vte.Terminal()
        term.set_hexpand(True)
        term.set_vexpand(True)
        # Allow paned to shrink below geometry-hints width (else left half clips)
        term.set_size_request(1, 1)
        # Links: OSC 8 hyperlinks from the child, plus plain URLs in the text.
        # The pointer cursor is VTE's own hover feedback for a match.
        term.set_allow_hyperlink(True)
        for rx, is_path in ((TERM_URL_REGEX, False), (TERM_PATH_REGEX, True)):
            if rx is None:
                continue
            tag = term.match_add_regex(rx, 0)
            term.match_set_cursor_name(tag, "pointer")
            if is_path:
                term.tabit_path_tag = tag
        self._apply_term_colors(term)
        self._apply_term_font(term)
        term.connect("key-press-event", self._on_term_key)
        term.connect("button-press-event", self._on_term_button)
        term.drag_dest_set(Gtk.DestDefaults.ALL,
                            [Gtk.TargetEntry.new("text/uri-list", 0, 0)],
                            Gdk.DragAction.COPY)
        term.connect("drag-data-received", self._on_term_drag_data_received)

        # VTE handles its own scrolling; give it a real draggable scrollbar on
        # the right — a Gtk.Scrollbar bound to the terminal's own vadjustment
        # (the same approach gnome-terminal uses) rather than a ScrolledWindow,
        # which would fight VTE's built-in scroll handling.
        if sub and isinstance(sub, str) and sub.endswith(" [tmux]"):
            sub = sub[:-7].rstrip()
            if _is_ai_icon(icon_name):
                icon_name = ICON_AI_TMUX
        # M2: plain +tmux attach of ai-* / conn-* → proper sidebar chrome
        label, argv, icon_name, sub = self._normalize_tmux_hosted_tab(
            label, argv, icon_name, sub)
        term.set_scrollback_lines(self._scrollback_lines_for_argv(argv))
        row = self._make_sidebar_row(label, sub, icon_name, " ".join(argv))
        row.argv = argv
        if _is_ai_icon(icon_name):
            # Prefer tmux chrome when wrapped OR session name is ai-* (M2)
            _, sess = self._ai_tmux_unwrap(argv)
            if sess or icon_name == ICON_AI_TMUX:
                want = ICON_AI_TMUX
            else:
                tname = self._tmux_session_from_argv(argv)
                want = (ICON_AI_TMUX if (
                    tname and self._tmux_session_category(tname) == "ai")
                    else ICON_AI)
            if want != icon_name:
                self._set_row_icon(row, want)
        row.kind = "term"
        row.term = term
        row.pid = None
        row.track_cwd = track_cwd  # shell tabs show live cwd in the subtitle
        # terminal page = search bar (hidden) + [VTE | scrollbar] + quick-cmd bar
        page = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        page.set_hexpand(True)
        page.set_vexpand(True)
        page.pack_start(self._build_term_search_bar(row, term), False, False, 0)
        term_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL)
        term_row.set_hexpand(True)
        term_row.set_vexpand(True)
        term_row.pack_start(term, True, True, 0)
        scrollbar = Gtk.Scrollbar(orientation=Gtk.Orientation.VERTICAL,
                                  adjustment=term.get_vadjustment())
        scrollbar.get_style_context().add_class("term-scroll")
        term_row.pack_start(scrollbar, False, False, 0)
        page.pack_start(term_row, True, True, 0)
        page.pack_start(self._build_cmd_bar(row), False, False, 0)
        self._place_tab_row(row, page)

        if not (cwd and os.path.isdir(cwd)) and _is_ai_icon(icon_name):
            parsed = self._ai_cd_path(argv)
            if parsed and os.path.isdir(parsed):
                cwd = parsed
        workdir = cwd if cwd and os.path.isdir(cwd) else GLib.get_home_dir()
        # started in home for now (its folder is on a disk not mounted):
        # save the folder it wants until it really moves somewhere else
        row._cwd_wanted = cwd if cwd and workdir != cwd else None
        row._cwd_saved = cwd
        term.connect("child-exited", self._on_child_exited, row)
        term.connect("contents-changed", self._on_activity, row)
        if _is_ai_icon(icon_name):
            # Episode + display state live in agent_status (pure module).
            as_ = self._agent_status_mod()
            row._agent_window_title = ""
            if as_ is not None:
                row._agent_episode = as_.Episode()
                row._agent_display = as_.Display(ui="unknown")
            else:
                row._agent_episode = None
                row._agent_display = None
            # Esc or Ctrl+C runs no claude hook; tabit sees the key itself
            term.connect("key-press-event", self._on_ai_term_key, row)
            try:
                term.connect("window-title-changed",
                             self._on_ai_term_title_changed, row)
            except TypeError:
                pass
            self._set_agent_status(row, "unknown")

            def _kick(r=row):
                self._update_agent_status(r)
                return False

            GLib.timeout_add(800, _kick)
        if _is_ai_icon(icon_name):
            # a tab saved earlier starts Grok in minimal too, and Codex with tabit's notify
            argv = self._ai_ensure_codex_notify(self._ai_ensure_grok_minimal(argv))
            row.argv = argv
            if launch_argv:
                launch_argv = self._ai_ensure_codex_notify(self._ai_ensure_grok_minimal(launch_argv))
        if asleep:
            self._ai_mark_asleep(row)
            return row
        if exited:
            self._ai_mark_exited(row)
            return row
        run = launch_argv or argv
        self._spawn_term(row, run, workdir)
        return row

    def _spawn_term(self, row, run, workdir):
        """Start `run` in the row's terminal, with what an AI tab needs:
        its claude hooks, and a hook key of its own when not in tmux."""
        envv = None
        if _is_ai_icon(getattr(row, "icon_name", None)):
            if CLAUDE_HOOKS_FILE in " ".join(run):
                _ensure_claude_hooks()
                _ensure_claude_statusline()
            if CODEX_NOTIFY_FILE in " ".join(run):
                _ensure_codex_notify()
            if self._ai_tmux_unwrap(run)[1] is None:
                # the name its claude hooks write under (a tmux tab uses its
                # session); TMUX is dropped since this tab is not in tmux
                row._agent_key = os.urandom(6).hex()
                envv = [f"{k}={v}" for k, v in os.environ.items()
                        if k not in ("TMUX", "TMUX_PANE")]
                envv.append(f"TABIT_AGENT={row._agent_key}")
        flags = GLib.SpawnFlags.SEARCH_PATH
        if envv is not None:
            # without this VTE puts envv on top of tabit's own environment,
            # and a TMUX from it would stay
            flags = GLib.SpawnFlags(
                int(flags) | getattr(Vte, "SPAWN_NO_PARENT_ENVV", 0))
        # copy: the saved command stays free of the filter path
        run = _guard_tmux_client(list(run))
        row.term.spawn_async(Vte.PtyFlags.DEFAULT, workdir, run,
                         envv, flags, None, None,
                         -1, None, self._on_term_spawned, row)

    # --- quick command bar ------------------------------------------------

    @staticmethod
    def _load_commands():
        try:
            with open(COMMANDS_FILE) as f:
                data = json.load(f)
            if isinstance(data, list):
                out = [{"cmd": str(it["cmd"]),
                        "enter": bool(it.get("enter", True))}
                       for it in data
                       if isinstance(it, dict) and it.get("cmd")]
                return out
        except (OSError, ValueError):
            pass
        return [dict(c) for c in DEFAULT_COMMANDS]

    @staticmethod
    def _save_commands(cmds):
        os.makedirs(CONFIG_DIR, exist_ok=True)
        data = [{"cmd": c["cmd"], "enter": bool(c.get("enter", True))}
                for c in cmds if c.get("cmd")]
        with open(COMMANDS_FILE, "w") as f:
            json.dump(data, f, indent=2)

    @staticmethod
    def _scrollable_bar(bar, css_class):
        """Let a button bar shrink with its pane instead of widening it.

        A row of buttons asks for the sum of all button widths as its minimum.
        Inside a Gtk.Paned that minimum wins over the divider and pushes the
        pane content sideways out of view, so keep the buttons full size but
        give the bar no minimum width — a narrow pane scrolls it instead.
        """
        sc = Gtk.ScrolledWindow()
        sc.set_policy(Gtk.PolicyType.AUTOMATIC, Gtk.PolicyType.NEVER)
        sc.set_propagate_natural_height(True)
        sc.set_overlay_scrolling(True)
        sc.get_style_context().add_class(css_class)
        sc.add(bar)
        return sc

    def _build_cmd_bar(self, row):
        bar = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
        bar.get_style_context().add_class("cmd-bar")
        row.cmd_bar = bar
        self._populate_cmd_bar(row)
        return self._scrollable_bar(bar, "cmd-bar-scroll")

    def _populate_cmd_bar(self, row):
        bar = row.cmd_bar
        for c in bar.get_children():
            bar.remove(c)
        acc = self._action_accel_label("term_find")
        find = Gtk.Button(label=f"Find  ({acc})" if acc else "Find")
        find.set_tooltip_text("Search the terminal"
                              + (f" — {acc}" if acc else ""))
        find.connect("clicked", lambda _b, r=row: self._term_find_trigger(r))
        bar.pack_start(find, False, False, 0)
        for entry in self._load_commands():
            b = Gtk.Button(label=entry["cmd"])
            b.set_tooltip_text(("runs" if entry.get("enter") else "types")
                               + f" “{entry['cmd']}”")
            b.connect("clicked",
                      lambda _b, e=entry, r=row: self._send_cmd(r, e))
            bar.pack_start(b, False, False, 0)
        edit = Gtk.Button.new_from_icon_name("document-edit-symbolic",
                                             Gtk.IconSize.MENU)
        edit.set_relief(Gtk.ReliefStyle.NONE)
        edit.set_tooltip_text("Edit quick commands…")
        edit.connect("clicked", lambda *_: self._on_edit_commands())
        bar.pack_end(edit, False, False, 0)
        bar.show_all()

    def _refresh_cmd_bars(self):
        for r in self.listbox.get_children():
            if getattr(r, "cmd_bar", None) is not None:
                self._populate_cmd_bar(r)

    def _send_cmd(self, row, entry):
        term = getattr(row, "term", None)
        if term is None or row.dead:
            return
        # "\r" is what the Enter key sends on a pty, so the shell runs it
        text = entry["cmd"] + ("\r" if entry.get("enter") else "")
        term.feed_child(text.encode("utf-8"))
        term.grab_focus()

    def _on_edit_commands(self):
        dialog = Gtk.Dialog(title="Quick commands", transient_for=self,
                            modal=True)
        self._open_dialogs.add(dialog)
        dialog.add_button("Close", Gtk.ResponseType.CLOSE)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8,
                      margin=12)
        dialog.get_content_area().add(box)

        listbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        box.pack_start(listbox, True, True, 0)
        box.pack_start(Gtk.Separator(orientation=Gtk.Orientation.HORIZONTAL),
                       False, False, 0)

        add_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        entry = Gtk.Entry(placeholder_text="command", width_chars=20)
        entry.set_hexpand(True)
        enter_chk = Gtk.CheckButton(label="send Enter")
        enter_chk.set_active(True)
        add_btn = Gtk.Button(label="Add")
        add_row.pack_start(entry, True, True, 0)
        add_row.pack_start(enter_chk, False, False, 0)
        add_row.pack_start(add_btn, False, False, 0)
        box.pack_start(add_row, False, False, 0)

        def refresh():
            for c in listbox.get_children():
                listbox.remove(c)
            cmds = self._load_commands()
            if not cmds:
                lbl = Gtk.Label(label="No quick commands yet.", xalign=0)
                lbl.get_style_context().add_class("session-sub")
                listbox.pack_start(lbl, False, False, 0)
            for i, e in enumerate(cmds):
                r = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
                nl = Gtk.Label(label=e["cmd"], xalign=0)
                nl.set_hexpand(True)
                nl.set_ellipsize(Pango.EllipsizeMode.END)
                tag = Gtk.Label(label="↵ Enter" if e.get("enter") else "no Enter")
                tag.get_style_context().add_class("session-sub")
                dele = Gtk.Button.new_from_icon_name("user-trash-symbolic",
                                                     Gtk.IconSize.MENU)
                dele.set_relief(Gtk.ReliefStyle.NONE)
                dele.connect("clicked", lambda _b, idx=i: do_delete(idx))
                r.pack_start(nl, True, True, 0)
                r.pack_start(tag, False, False, 0)
                r.pack_start(dele, False, False, 0)
                listbox.pack_start(r, False, False, 0)
            listbox.show_all()

        def do_delete(idx):
            cmds = self._load_commands()
            if 0 <= idx < len(cmds):
                del cmds[idx]
                self._save_commands(cmds)
                refresh()
                self._refresh_cmd_bars()

        def do_add(*_a):
            cmd = entry.get_text().strip()
            if not cmd:
                return
            cmds = self._load_commands()
            cmds.append({"cmd": cmd, "enter": enter_chk.get_active()})
            self._save_commands(cmds)
            entry.set_text("")
            enter_chk.set_active(True)
            refresh()
            self._refresh_cmd_bars()

        add_btn.connect("clicked", do_add)
        entry.connect("activate", do_add)
        refresh()
        dialog.show_all()
        dialog.run()
        dialog.destroy()

    def _add_note_session(self, path=None, label=None, sub=None, content=None):
        """GtkSourceView note tab; path=None means untitled.
        content fills an untitled note (e.g. base64-decoded text)."""
        path = path or None
        if path:
            path = os.path.abspath(os.path.expanduser(path))
        view = GtkSource.View()
        view.set_show_line_numbers(True)
        view.set_auto_indent(True)
        view.set_monospace(True)
        view.set_highlight_current_line(True)
        view.set_tab_width(4)
        view.set_insert_spaces_instead_of_tabs(True)
        self._apply_editor_font()
        view.drag_dest_set(Gtk.DestDefaults.ALL,
                            [Gtk.TargetEntry.new("text/uri-list", 0, 0)],
                            Gdk.DragAction.COPY)
        view.connect("drag-data-received", self._on_note_drag_data_received)
        wrap_on = self._load_settings().get("note_wrap", True)
        view.set_wrap_mode(
            Gtk.WrapMode.WORD_CHAR if wrap_on else Gtk.WrapMode.NONE)
        buf = view.get_buffer()
        scheme_mgr = GtkSource.StyleSchemeManager.get_default()
        scheme = (scheme_mgr.get_scheme("oblivion")
                  or scheme_mgr.get_scheme("solarized-dark")
                  or scheme_mgr.get_scheme("classic"))
        if scheme:
            buf.set_style_scheme(scheme)

        wanted_lang = None
        # A saved note whose file is gone (a disk not mounted) or too big
        # for the editor (it would freeze tabit at start): keep the path,
        # show nothing, never write over it. It loads on the next start.
        unloaded = None
        if path and not os.path.isfile(path):
            unloaded = "missing"
        elif (path and not Tabit._is_binary_render(path)
              and self._note_file_too_big(path)):
            unloaded = "too big to open here"
        if unloaded:
            view.set_editable(False)
            buf.set_modified(False)
            label = label or os.path.basename(path)
            sub = sub if sub is not None else os.path.dirname(path)
            tooltip = path
        elif path and os.path.isfile(path):
            if Tabit._is_binary_render(path):
                # An image or a PDF has no text to edit. The buffer stays
                # empty and the preview shows the file itself, but the tab
                # still belongs to that path.
                buf.set_modified(False)
            else:
                try:
                    with open(path, "r", encoding="utf-8",
                              errors="replace") as f:
                        text = f.read()
                except OSError as e:
                    text = ""
                    sub = sub or f"open failed: {e}"
                buf.begin_not_undoable_action()
                buf.set_text(text)
                buf.end_not_undoable_action()
                buf.set_modified(False)
                wanted_lang = (GtkSource.LanguageManager.get_default()
                               .guess_language(path, None))
            base = os.path.basename(path)
            label = label or base
            sub = sub if sub is not None else os.path.dirname(path)
            tooltip = path
        else:
            path = None
            label = label or "untitled"
            sub = sub if sub is not None else "note"
            tooltip = "untitled note"
            if content is not None:
                buf.begin_not_undoable_action()
                buf.set_text(content)
                buf.end_not_undoable_action()
                buf.set_modified(True)  # decoded content is unsaved
            else:
                buf.set_modified(False)

        scroll = Gtk.ScrolledWindow()
        scroll.set_policy(Gtk.PolicyType.AUTOMATIC, Gtk.PolicyType.AUTOMATIC)
        scroll.add(view)

        # editor on the left; when preview or YAML browser is on, the reader
        # WebView is created lazily while the tab is visible so background note
        # tabs do not keep WebKitWebProcess helpers resident.
        webview = None
        if HAS_WEBKIT:
            content = Gtk.Paned(orientation=Gtk.Orientation.HORIZONTAL)
            content.pack1(scroll, resize=True, shrink=False)
        else:
            content = scroll

        row = self._make_sidebar_row(label, sub, ICON_NOTE, tooltip)
        row.argv = [NOTE_SENTINEL, path or ""]
        row.kind = "note"
        row.term = None
        row.view = view
        row.buffer = buf
        row.file_path = path
        row.note_unloaded = unloaded
        if unloaded:                  # shown only: sessions.json keeps the plain sub
            row.subtitle.set_text(f"{unloaded} · {sub}")
            row.subtitle.set_no_show_all(False)
        row.webview = webview
        row.content_paned = content if HAS_WEBKIT else None
        row.preview_on = False
        row.yaml_on = False
        row._preview_src = None       # debounced live re-render
        row._preview_pos_set = False  # split divider placed once
        row._wanted_lang = wanted_lang  # restore after heavy-mode ends
        row._note_heavy = False
        row._tune_src = None
        row.dot.set_no_show_all(True)

        # tools bar at bottom; labels include shortcut hints
        tools = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
        tools.get_style_context().add_class("note-tools")
        preview_btn = None
        if HAS_WEBKIT:
            acc = self._action_accel_label("note_preview")
            plab = f"Preview  ({acc})" if acc else "Preview"
            preview_btn = Gtk.ToggleButton(label=plab)
            preview_btn.set_tooltip_text(
                "Markdown preview" + (f" — {acc}" if acc else ""))
            tools.pack_start(preview_btn, False, False, 0)
            row.preview_btn = preview_btn
            row._preview_syncing = False

            def on_preview_toggle(btn):
                if getattr(row, "_preview_syncing", False):
                    return
                self._note_set_preview(row, btn.get_active())

            preview_btn.connect("toggled", on_preview_toggle)

            acc_y = self._action_accel_label("note_yaml_browser")
            ylab = f"YAML Browser  ({acc_y})" if acc_y else "YAML Browser"
            yaml_btn = Gtk.ToggleButton(label=ylab)
            yaml_btn.set_tooltip_text(
                "YAML interactive tree browser" + (f" — {acc_y}" if acc_y else ""))
            tools.pack_start(yaml_btn, False, False, 0)
            row.yaml_btn = yaml_btn
            row._yaml_syncing = False

            def on_yaml_toggle(btn):
                if getattr(row, "_yaml_syncing", False):
                    return
                self._note_set_yaml_browser(row, btn.get_active())

            yaml_btn.connect("toggled", on_yaml_toggle)
        tool_specs = (
            ("Base64 Enc", "note_b64_enc", self._note_b64_encode),
            ("Base64 Dec", "note_b64_dec", self._note_b64_decode),
            ("JSON Format", "note_json_fmt", self._note_json_format),
        )
        for text, action_id, handler in tool_specs:
            acc = self._action_accel_label(action_id)
            lab = f"{text}  ({acc})" if acc else text
            b = Gtk.Button(label=lab)
            b.set_tooltip_text(
                f"{text} — {acc}" if acc else text)
            tools.pack_start(b, False, False, 0)
            b.connect("clicked", lambda _b, fn=handler, r=row: fn(r))
        acc = self._action_accel_label("note_find")
        find_btn = Gtk.Button(label=f"Find  ({acc})" if acc else "Find")
        find_btn.set_tooltip_text("Search the note"
                                  + (f" — {acc}" if acc else ""))
        find_btn.connect("clicked",
                         lambda _b, r=row: self._note_find_trigger(r))
        tools.pack_start(find_btn, False, False, 0)
        tip = Gtk.Label(
            label="  (selection, or whole note if none)",
            xalign=0)
        tip.get_style_context().add_class("session-sub")
        tools.pack_start(tip, False, False, 0)

        search_bar = self._build_search_bar(row, view)

        page = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        page.pack_start(search_bar, False, False, 0)
        page.pack_start(content, True, True, 0)
        page.pack_start(self._scrollable_bar(tools, "note-tools-scroll"),
                        False, False, 0)
        self._place_tab_row(row, page)

        buf.connect("modified-changed",
                    lambda _b: self._refresh_note_title(row))
        buf.connect("changed", lambda _b: self._note_schedule_tune(row))
        buf.connect("changed", lambda _b: self._note_schedule_preview(row))
        view.connect("key-press-event", self._on_editor_key)
        view.connect("button-press-event", self._on_note_button, row)
        self._note_tune_perf(row)  # apply language only if not huge
        self._refresh_note_title(row)
        view.grab_focus()
        return row

    def _note_buffer_stats(self, buf):
        start, end = buf.get_bounds()
        text = buf.get_text(start, end, True)
        n = len(text)
        max_line = 0
        for line in text.splitlines() or [text]:
            if len(line) > max_line:
                max_line = len(line)
        return n, max_line

    def _note_schedule_tune(self, row):
        if getattr(row, "_tune_src", None):
            GLib.source_remove(row._tune_src)

        def run():
            row._tune_src = None
            self._note_tune_perf(row)
            return False

        row._tune_src = GLib.timeout_add(300, run)

    def _note_tune_perf(self, row):
        """Disable syntax / current-line highlight for huge or long-line notes."""
        if getattr(row, "kind", None) != "note":
            return
        buf, view = row.buffer, row.view
        n, max_line = self._note_buffer_stats(buf)
        heavy = n >= NOTE_BIG_CHARS or max_line >= NOTE_LONG_LINE
        was_heavy = getattr(row, "_note_heavy", False)
        row._note_heavy = heavy
        if heavy:
            lang = buf.get_language()
            if lang is not None:
                row._wanted_lang = lang
            buf.set_language(None)
            view.set_highlight_current_line(False)
        else:
            view.set_highlight_current_line(True)
            if was_heavy or buf.get_language() is None:
                lang = getattr(row, "_wanted_lang", None)
                if lang is None and row.file_path:
                    lang = GtkSource.LanguageManager.get_default().guess_language(
                        row.file_path, None)
                    row._wanted_lang = lang
                if lang is not None:
                    buf.set_language(lang)

    @staticmethod
    def _md_to_html(text, base_path=None):
        """Render markdown to a dark-themed HTML document."""
        if HAS_MARKDOWN:
            exts = ["fenced_code", "tables", "nl2br", "sane_lists"]
            try:
                body = markdown_lib.markdown(
                    text,
                    extensions=exts + ["codehilite"],
                    extension_configs={
                        "codehilite": {
                            "guess_lang": False, "noclasses": True,
                        },
                    },
                )
            except Exception:
                body = markdown_lib.markdown(text, extensions=exts)
        else:
            body = ("<p><em>python3-markdown not installed; "
                    "showing plain text. "
                    "sudo apt install python3-markdown</em></p>"
                    f"<pre>{html_module.escape(text)}</pre>")
        return f"""<!DOCTYPE html>
<html><head><meta charset="utf-8">
<style>
  body {{ background:#101016; color:#d5d5df; font-family:sans-serif;
         padding:16px 22px; line-height:1.55; max-width:52em; }}
  a {{ color:#7aa2f7; }}
  h1,h2,h3,h4 {{ color:#ececf4; border-bottom:1px solid #2c2c38;
                 padding-bottom:.2em; }}
  code, pre {{ background:#1a1a24; border-radius:4px; font-size:.92em; }}
  code {{ padding:.1em .35em; }}
  pre {{ padding:12px; overflow:auto; }}
  pre code {{ padding:0; background:none; }}
  blockquote {{ border-left:3px solid #7aa2f7; margin-left:0;
                padding-left:12px; color:#9a9aa8; }}
  table {{ border-collapse:collapse; }}
  th, td {{ border:1px solid #2c2c38; padding:6px 10px; }}
  hr {{ border:none; border-top:1px solid #2c2c38; }}
  img {{ max-width:100%; }}
</style></head><body>{body}</body></html>"""

    def _is_row_visible(self, row):
        """True when row is currently displayed in either the left or right pane."""
        if row is None:
            return False
        if row is getattr(self, "_left_row", None):
            return True
        return bool(getattr(self, "_split_on", False)
                    and row is getattr(self, "_right_row", None))

    def _ensure_note_webview(self, row):
        """Lazily create and attach row.webview when preview/YAML is active."""
        if not HAS_WEBKIT or getattr(row, "content_paned", None) is None:
            return None
        wv = getattr(row, "webview", None)
        if wv is None:
            wv = WebKit2.WebView()
            wset = wv.get_settings()
            self._set_page_scripts(wset, True)
            wset.set_allow_file_access_from_file_urls(True)
            wv.connect("decide-policy", self._on_preview_policy)
            row.content_paned.pack2(wv, resize=True, shrink=False)
            wv.set_no_show_all(True)
            row.webview = wv
        return wv

    def _destroy_note_webview(self, row):
        """Destroy row.webview so its WebKitWebProcess exits when unused/hidden."""
        wv = getattr(row, "webview", None)
        if wv is None:
            return
        parent = wv.get_parent()
        if parent is not None:
            parent.remove(wv)
        wv.destroy()
        row.webview = None

    def _sync_note_webviews(self):
        """Keep WebKit2 WebViews alive only for currently visible preview/YAML tabs."""
        if not HAS_WEBKIT:
            return
        for r in self._session_rows():
            if getattr(r, "kind", None) != "note":
                continue
            want = bool(getattr(r, "preview_on", False)
                        or getattr(r, "yaml_on", False))
            if want and self._is_row_visible(r):
                if getattr(r, "webview", None) is None:
                    wv = self._ensure_note_webview(r)
                    if wv is None:
                        continue
                    if getattr(r, "preview_on", False):
                        self._note_render_preview(r)
                        wv.set_no_show_all(False)
                        wv.show_all()
                        rendered = self._opens_full_width(r.file_path or "")
                        if not rendered and not getattr(r, "_preview_pos_set", False):
                            w = r.content_paned.get_allocated_width()
                            if w > 0:
                                r.content_paned.set_position(w // 2)
                                r._preview_pos_set = True
                    else:
                        wset = wv.get_settings()
                        self._set_page_scripts(wset, True)
                        wv.set_settings(wset)
                        self._note_render_yaml(r)
                        wv.set_no_show_all(False)
                        wv.show_all()
                        if not getattr(r, "_preview_pos_set", False):
                            w = r.content_paned.get_allocated_width()
                            if w > 0:
                                r.content_paned.set_position(w // 2)
                                r._preview_pos_set = True
            else:
                if getattr(r, "webview", None) is not None:
                    self._destroy_note_webview(r)

    def _note_render_preview(self, row):
        if getattr(row, "webview", None) is None:
            return
        path = row.file_path or ""
        page = self._is_browser_page(path)
        wset = row.webview.get_settings()
        # A file from terminal output is not necessarily yours. Scripts stay
        # on for a page, because a real report needs them, but they may not
        # read the rest of the disk and post it somewhere. Markdown needs no
        # script: raw HTML in it must not run any. (tabit's own Find script
        # still runs there; see _set_page_scripts.)
        self._set_page_scripts(wset, page)
        wset.set_allow_file_access_from_file_urls(False)
        row.webview.set_settings(wset)
        if page and not self._has_source(path):
            # An image or a PDF has nothing in the buffer to render from.
            row.webview.load_uri(GLib.filename_to_uri(path))
            return
        start, end = row.buffer.get_bounds()
        text = row.buffer.get_text(start, end, True)
        doc = text if page else self._md_to_html(text, path)
        base = "file:///"
        if path:
            base = "file://" + os.path.dirname(path) + "/"
        row.webview.load_html(doc, base)

    @staticmethod
    def _yaml_mod():
        """PyYAML if the system has it (python3-yaml), else None.

        Optional like WebKit: the YAML browser says so instead of raising an
        ImportError nobody sees.
        """
        try:
            import yaml
            return yaml
        except ImportError:
            return None

    def _note_yaml_missing_msg(self):
        self._note_msg(
            Gtk.MessageType.WARNING,
            "YAML browser needs PyYAML",
            "Install it with:  sudo apt install python3-yaml\n"
            "(or rerun ./install.sh)")

    def _note_render_yaml(self, row):
        if getattr(row, "webview", None) is None:
            return
        yaml = self._yaml_mod()
        if yaml is None:
            return
        start, end = row.buffer.get_bounds()
        text = row.buffer.get_text(start, end, True)
        
        line_map = {}
        for idx, line_str in enumerate(text.splitlines()):
            ln = idx + 1
            st = line_str.strip()
            if st and not st.startswith("#") and ":" in st:
                kp = st.split(":", 1)[0].strip().strip("'\"")
                if kp and not kp.startswith("-"):
                    if kp not in line_map:
                        line_map[kp] = ln
        # "<" escaped: a value holding "</script>" must not end the block
        line_map_json = json.dumps(line_map).replace("<", "\\u003c")

        try:
            parsed = yaml.safe_load(text)
            json_str = json.dumps(parsed if parsed is not None else {},
                                  default=str).replace("<", "\\u003c")
            err_msg = None
        except Exception as e:
            json_str = "{}"
            err_msg = str(e)

        if err_msg:
            doc = f"""<!DOCTYPE html><html><head><meta charset="utf-8">
<style>
  body {{ background-color: #1a1b26; color: #a9b1d6; font-family: monospace; padding: 16px; }}
  .err-box {{ background: rgba(247, 118, 142, 0.15); border-left: 4px solid #f7768e; color: #f7768e; padding: 12px; border-radius: 4px; white-space: pre-wrap; }}
</style></head><body>
<div class="err-box"><b>YAML Syntax Error:</b><br><br>{html_module.escape(err_msg)}</div>
</body></html>"""
        else:
            doc = f"""<!DOCTYPE html><html><head><meta charset="utf-8">
<style>
  body {{
    background-color: #1a1b26;
    color: #a9b1d6;
    font-family: 'JetBrains Mono', 'Fira Code', 'Cascadia Code', monospace;
    font-size: 13px;
    margin: 0;
    padding: 14px 16px;
    line-height: 1.6;
  }}
  .toolbar {{
    position: sticky;
    top: 0;
    z-index: 100;
    display: flex;
    gap: 10px;
    margin-bottom: 14px;
    padding: 8px 12px;
    background: rgba(26, 27, 38, 0.88);
    backdrop-filter: blur(10px);
    border: 1px solid rgba(65, 72, 104, 0.5);
    border-radius: 8px;
    align-items: center;
    box-shadow: 0 4px 16px rgba(0,0,0,0.3);
  }}
  .search-input {{
    background: #24283b;
    border: 1px solid #414868;
    color: #c0caf5;
    padding: 5px 10px;
    border-radius: 6px;
    font-size: 12px;
    flex-grow: 1;
    outline: none;
    transition: all 0.2s;
  }}
  .search-input:focus {{
    border-color: #7aa2f7;
    box-shadow: 0 0 8px rgba(122, 162, 247, 0.3);
  }}
  .btn {{
    background: #2ac3de;
    color: #15161e;
    border: none;
    padding: 5px 12px;
    border-radius: 6px;
    font-size: 11px;
    font-weight: 700;
    cursor: pointer;
    transition: all 0.2s ease;
  }}
  .btn:hover {{
    opacity: 0.9;
    transform: translateY(-1px);
    box-shadow: 0 2px 8px rgba(42, 195, 222, 0.3);
  }}
  .tree-node {{
    margin-left: 18px;
    padding-left: 10px;
    border-left: 1px dashed rgba(65, 72, 104, 0.4);
    transition: border-color 0.2s;
  }}
  .tree-node:hover {{
    border-left-color: rgba(125, 207, 255, 0.6);
  }}
  .tree-line {{
    margin: 2px 0;
    line-height: 1.6;
  }}
  .collapsible {{
    cursor: pointer;
    user-select: none;
    color: #7dcfff;
    font-weight: bold;
    padding: 0 4px;
    border-radius: 4px;
    transition: background 0.15s;
  }}
  .collapsible:hover {{
    background: rgba(125, 207, 255, 0.15);
  }}
  .collapsible::before {{
    content: "▼ ";
    font-size: 10px;
    display: inline-block;
    color: #7dcfff;
  }}
  .collapsed::before {{
    content: "▶ ";
    color: #e0af68;
  }}
  .collapsed ~ .content {{
    display: none !important;
  }}
  .bracket {{
    color: #7dcfff;
    font-weight: bold;
  }}
  .key {{
    color: #7aa2f7;
    font-weight: bold;
    cursor: pointer;
    padding: 1px 5px;
    border-radius: 4px;
    transition: all 0.15s;
  }}
  .key:hover {{
    text-decoration: underline;
    background: rgba(122, 162, 247, 0.18);
    color: #89ddff;
  }}
  .active-node {{
    background: rgba(122, 162, 247, 0.25) !important;
    border-radius: 4px;
    box-shadow: 0 0 8px rgba(122, 162, 247, 0.3);
    transition: background 0.2s;
  }}
  .str {{ color: #9ece6a; }}
  .num {{ color: #ff9e64; font-weight: 600; }}
  .bool {{
    color: #bb9af7;
    font-weight: bold;
    background: rgba(187, 154, 247, 0.12);
    border: 1px solid rgba(187, 154, 247, 0.25);
    padding: 0 5px;
    border-radius: 4px;
    font-size: 11px;
  }}
  .null-val {{
    color: #565f89;
    font-style: italic;
    background: rgba(86, 95, 137, 0.12);
    padding: 0 5px;
    border-radius: 4px;
    font-size: 11px;
  }}
  .item-count {{
    background: rgba(125, 207, 255, 0.08);
    color: #7dcfff;
    border: 1px solid rgba(125, 207, 255, 0.2);
    border-radius: 10px;
    padding: 1px 7px;
    font-size: 10px;
    font-weight: bold;
    margin-left: 8px;
    cursor: pointer;
    user-select: none;
    transition: all 0.2s;
  }}
  .item-count:hover {{
    background: rgba(125, 207, 255, 0.25);
    border-color: #7dcfff;
    box-shadow: 0 0 6px rgba(125, 207, 255, 0.3);
  }}
  .toast {{
    position: fixed;
    bottom: 20px;
    right: 20px;
    background: #7aa2f7;
    color: #15161e;
    padding: 8px 16px;
    border-radius: 6px;
    font-weight: 700;
    display: none;
    box-shadow: 0 4px 16px rgba(0,0,0,0.5);
    z-index: 200;
  }}
  .err-box {{ background: rgba(247, 118, 142, 0.15); border-left: 4px solid #f7768e; color: #f7768e; padding: 12px; border-radius: 4px; white-space: pre-wrap; }}
</style></head><body>
<div class="toolbar">
  <input type="text" id="search" class="search-input" placeholder="🔍 Filter key or value...">
  <button class="btn" onclick="expandAll()">Expand All</button>
  <button class="btn" onclick="collapseAll()">Collapse All</button>
</div>
<div id="tree"></div>
<div id="toast" class="toast">Copied Path!</div>
<script id="yaml-data" type="application/json">
{json_str}
</script>
<script id="yaml-lines" type="application/json">
{line_map_json}
</script>
<script>
let data = null;
let lineMap = {{}};
try {{
  data = JSON.parse(document.getElementById("yaml-data").textContent);
  lineMap = JSON.parse(document.getElementById("yaml-lines").textContent);
}} catch (err) {{
  document.getElementById("tree").innerHTML = '<div class="err-box">JSON Parse Error: ' + escapeHtml(err.message) + '</div>';
}}

function renderTree(obj, path = "", keyName = "") {{
  if (obj === null || obj === undefined) return '<span class="null-val">null</span>';
  const type = typeof obj;
  if (type === "number") return `<span class="num">${{obj}}</span>`;
  if (type === "boolean") return `<span class="bool">${{obj}}</span>`;
  if (type === "string") return `<span class="str">"${{escapeHtml(obj)}}"</span>`;

  if (Array.isArray(obj)) {{
    if (obj.length === 0) return '<span class="bracket">[]</span>';
    let html = `<span class="collapsible" onclick="toggle(this)">[</span><span class="item-count" onclick="toggle(this)">${{obj.length}} items</span><div class="content tree-node">`;
    obj.forEach((item, idx) => {{
      const currentPath = path ? `${{path}}[${{idx}}]` : `[${{idx}}]`;
      html += `<div class="tree-line"><span class="key" title="Click to copy path: ${{escapeHtml(currentPath)}}" data-path="${{escapeHtml(currentPath)}}" onclick="copyPath(this.dataset.path)">[${{idx}}]</span><span style="margin: 0 4px; color: #565f89;">:</span> ${{renderTree(item, currentPath, '')}}</div>`;
    }});
    html += `</div><span class="bracket">]</span>`;
    return html;
  }}

  if (type === "object") {{
    const keys = Object.keys(obj);
    if (keys.length === 0) return '<span class="bracket">{{}}</span>';
    let html = `<span class="collapsible" onclick="toggle(this)">{{</span><span class="item-count" onclick="toggle(this)">${{keys.length}} keys</span><div class="content tree-node">`;
    keys.forEach(k => {{
      const currentPath = path ? `${{path}}.${{k}}` : k;
      const kLineAttr = (lineMap[k]) ? `data-line="${{lineMap[k]}}"` : '';
      html += `<div class="tree-line" ${{kLineAttr}}><span class="key" title="Click to copy path: ${{escapeHtml(currentPath)}}" data-path="${{escapeHtml(currentPath)}}" onclick="copyPath(this.dataset.path)">${{escapeHtml(k)}}</span><span style="margin: 0 4px; color: #565f89;">:</span> ${{renderTree(obj[k], currentPath, k)}}</div>`;
    }});
    html += `</div><span class="bracket">}}</span>`;
    return html;
  }}

  return escapeHtml(String(obj));
}}

function escapeHtml(str) {{
  if (typeof str !== "string") str = String(str);
  return str.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");
}}
function toggle(el) {{
  if (!el) return;
  if (!el.classList.contains("collapsible")) {{
    el = el.parentElement.querySelector(".collapsible");
  }}
  if (el) {{
    el.classList.toggle("collapsed");
  }}
}}
function expandAll() {{ document.querySelectorAll(".collapsible").forEach(el => el.classList.remove("collapsed")); }}
function collapseAll() {{ document.querySelectorAll(".collapsible").forEach(el => el.classList.add("collapsed")); }}
function copyPath(p) {{
  navigator.clipboard.writeText(p);
  const t = document.getElementById("toast");
  t.innerText = "Copied: " + p;
  t.style.display = "block";
  setTimeout(() => t.style.display = "none", 1500);
}}

document.getElementById("search").addEventListener("input", function(e) {{
  const q = e.target.value.toLowerCase();
  const nodes = document.querySelectorAll("#tree .tree-node > div");
  if (!q) {{ nodes.forEach(n => n.style.display = ""); return; }}
  nodes.forEach(n => {{
    const text = n.innerText.toLowerCase();
    n.style.display = text.includes(q) ? "" : "none";
  }});
}});

if (data !== null) {{
  document.getElementById("tree").innerHTML = renderTree(data);
}}

</script>
</body></html>"""

        wset = row.webview.get_settings()
        wset.set_allow_file_access_from_file_urls(False)  # the tree reads no file
        row.webview.set_settings(wset)
        row.webview.load_html(doc, "file:///")

    def _note_schedule_preview(self, row):
        if getattr(row, "preview_on", False):
            if getattr(row, "_preview_src", None):
                GLib.source_remove(row._preview_src)
            def run():
                row._preview_src = None
                if getattr(row, "preview_on", False):
                    self._note_render_preview(row)
                return False
            row._preview_src = GLib.timeout_add(300, run)
        elif getattr(row, "yaml_on", False):
            if getattr(row, "_yaml_src", None):
                GLib.source_remove(row._yaml_src)
            def run_y():
                row._yaml_src = None
                if getattr(row, "yaml_on", False):
                    self._note_render_yaml(row)
                return False
            row._yaml_src = GLib.timeout_add(300, run_y)

    def _note_set_preview(self, row, on):
        if not HAS_WEBKIT or getattr(row, "content_paned", None) is None:
            return
        on = bool(on)
        row.preview_on = on
        btn = getattr(row, "preview_btn", None)
        if btn is not None and btn.get_active() != on:
            row._preview_syncing = True
            try:
                btn.set_active(on)
            finally:
                row._preview_syncing = False
        rendered = self._opens_full_width(row.file_path or "")
        source = row.content_paned.get_child1()
        if on:
            if rendered:
                # A page opens as a page. Toggling off brings the markup back
                # where there is any; an image has none to bring back.
                # no_show_all as well as hide: switching tabs calls show_all
                # on the page, which would otherwise put the source back.
                source.set_no_show_all(True)
                source.hide()
            if not getattr(self, "_restoring_sessions", False) or self._is_row_visible(row):
                wv = getattr(row, "webview", None)
                if wv is None and hasattr(self, "_ensure_note_webview"):
                    wv = self._ensure_note_webview(row)
                if wv is None:
                    return
                self._note_render_preview(row)
                wv.set_no_show_all(False)
                wv.show_all()
                if not rendered and not row._preview_pos_set:
                    # place the divider in the middle the first time only, so a
                    # user's later drag is kept across toggles
                    w = row.content_paned.get_allocated_width()
                    if w > 0:
                        row.content_paned.set_position(w // 2)
                        row._preview_pos_set = True
        else:
            if not getattr(row, "yaml_on", False) and hasattr(self, "_destroy_note_webview"):
                self._destroy_note_webview(row)
            elif getattr(row, "webview", None) is not None:
                # no_show_all as well as hide, or the next show_all on this page
                # brings the preview back after it was switched off.
                row.webview.set_no_show_all(True)
                row.webview.hide()
            source.set_no_show_all(False)
            # show_all, not show: while no_show_all was set the editor
            # inside was never shown, so showing only the scroller would
            # bring back an empty pane.
            source.show_all()
        if on and rendered and getattr(row, "webview", None) is not None:
            row.webview.grab_focus()
        else:
            row.view.grab_focus()

    def _note_set_yaml_browser(self, row, on):
        if not HAS_WEBKIT or getattr(row, "content_paned", None) is None:
            return
        on = bool(on)
        # The tools-bar toggle reaches this directly, not only via the shortcut
        if on and self._yaml_mod() is None:
            self._note_yaml_missing_msg()
            btn = getattr(row, "yaml_btn", None)
            if btn is not None and btn.get_active():
                row._yaml_syncing = True
                try:
                    btn.set_active(False)
                finally:
                    row._yaml_syncing = False
            return
        row.yaml_on = on
        if on and getattr(row, "preview_on", False):
            self._note_set_preview(row, False)

        btn = getattr(row, "yaml_btn", None)
        if btn is not None and btn.get_active() != on:
            row._yaml_syncing = True
            try:
                btn.set_active(on)
            finally:
                row._yaml_syncing = False

        if on:
            if not getattr(self, "_restoring_sessions", False) or self._is_row_visible(row):
                wv = self._ensure_note_webview(row)
                if wv is None:
                    return
                wset = wv.get_settings()
                self._set_page_scripts(wset, True)
                wv.set_settings(wset)
                self._note_render_yaml(row)
                wv.set_no_show_all(False)
                wv.show_all()
                if not row._preview_pos_set:
                    w = row.content_paned.get_allocated_width()
                    if w > 0:
                        row.content_paned.set_position(w // 2)
                        row._preview_pos_set = True
        else:
            if not getattr(row, "preview_on", False):
                self._destroy_note_webview(row)
            elif getattr(row, "webview", None) is not None:
                # no_show_all as well as hide, or the next show_all on this page
                # brings the browser back after it was switched off.
                row.webview.set_no_show_all(True)
                row.webview.hide()
        row.view.grab_focus()

    def _note_toggle_preview(self, row=None):
        row = row or self.listbox.get_selected_row()
        if row is None or getattr(row, "kind", None) != "note":
            return False
        if not HAS_WEBKIT:
            self._note_msg(
                Gtk.MessageType.WARNING,
                "Markdown preview needs WebKit2",
                "Install gir1.2-webkit2-4.0 and python3-markdown.")
            return False

        start, end = row.buffer.get_bounds()
        text = row.buffer.get_text(start, end, True).strip()
        if not text:
            self._note_msg(
                Gtk.MessageType.WARNING,
                "Empty Note Content",
                "Cannot render Markdown preview for an empty note. Please type or paste some Markdown content first.")
            return False

        self._note_set_preview(row, not getattr(row, "preview_on", False))
        return True

    def _note_toggle_yaml_browser(self, row=None):
        row = row or self.listbox.get_selected_row()
        if row is None or getattr(row, "kind", None) != "note":
            return False
        if not HAS_WEBKIT:
            self._note_msg(
                Gtk.MessageType.WARNING,
                "YAML browser needs WebKit2",
                "Install gir1.2-webkit2-4.0.")
            return False
        yaml = self._yaml_mod()
        if yaml is None:
            self._note_yaml_missing_msg()
            return False

        start, end = row.buffer.get_bounds()
        text = row.buffer.get_text(start, end, True).strip()
        if not text:
            self._note_msg(
                Gtk.MessageType.WARNING,
                "Empty Note Content",
                "Cannot render YAML tree for an empty note. Please type or paste YAML content first.")
            return False

        try:
            yaml.safe_load(text)
        except Exception as e:
            self._note_msg(
                Gtk.MessageType.WARNING,
                "Invalid YAML Syntax Warning",
                f"The note content contains invalid YAML syntax:\n\n{e}\n\nOpening tree browser with syntax error view.")

        self._note_set_yaml_browser(row, not getattr(row, "yaml_on", False))
        return True

    def _note_get_range(self, row):
        """Text + iters for selection, or whole buffer if nothing selected."""
        buf = row.buffer
        bounds = buf.get_selection_bounds()
        if bounds:
            start, end = bounds
        else:
            start, end = buf.get_bounds()
        text = buf.get_text(start, end, True)
        return text, start, end

    def _note_replace_range(self, row, start, end, new_text):
        # a result with a very long line (e.g. base64 of a big file) would
        # freeze GtkSourceView; hand it to a terminal editor instead
        longest = max((len(ln) for ln in new_text.splitlines()),
                      default=len(new_text))
        if longest > NOTE_MAX_OPEN_LINE or len(new_text) > NOTE_MAX_OPEN_SIZE:
            self._note_result_to_editor(new_text, row)
            return
        buf = row.buffer
        buf.begin_user_action()
        buf.delete(start, end)
        buf.insert(start, new_text)
        buf.end_user_action()
        self._note_tune_perf(row)

    def _note_result_to_editor(self, text, row):
        """Oversized result: let the user choose where to save it, then open
        it in $EDITOR (terminal) — GtkSourceView can't show a huge line."""
        editor = os.environ.get("EDITOR") or "vi"
        chooser = Gtk.FileChooserDialog(
            title="Result is too large for the note editor — save to a file",
            parent=self, action=Gtk.FileChooserAction.SAVE)
        chooser.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                            f"Save & open in {editor}", Gtk.ResponseType.OK)
        chooser.set_do_overwrite_confirmation(True)
        if row is not None and getattr(row, "file_path", None):
            chooser.set_current_folder(os.path.dirname(row.file_path))
            chooser.set_current_name(os.path.basename(row.file_path) + ".b64")
        else:
            chooser.set_current_name("output.b64")
        path = chooser.get_filename() if chooser.run() == Gtk.ResponseType.OK \
            else None
        chooser.destroy()
        if not path:
            return
        try:
            with open(path, "w", encoding="utf-8") as f:
                f.write(text)
        except OSError as e:
            self._note_msg(Gtk.MessageType.ERROR, "Could not save", str(e))
            return
        q = shlex.quote(path)
        self._add_session(os.path.basename(path),
                          ["/bin/sh", "-c", f"exec {editor} {q}"],
                          "utilities-terminal-symbolic", sub=editor)

    def _raise_open_dialog(self, key):
        """Bring an already-open dialog of this kind to the front.

        These dialogs are deliberately non-modal, so you can keep typing in a
        terminal while one is open — but that also meant every extra click on
        the button stacked another copy on top of the last one.
        """
        dlg = self._single_dialogs.get(key)
        if dlg is None:
            return False
        try:
            dlg.present()
            return True
        except Exception:
            self._single_dialogs.pop(key, None)
            return False

    def _register_dialog(self, key, dialog):
        """Track a dialog for close-on-quit and for the one-at-a-time rule."""
        self._open_dialogs.add(dialog)
        self._single_dialogs[key] = dialog
        dialog.connect(
            "destroy", lambda _d, k=key: self._single_dialogs.pop(k, None))
        return dialog

    def _note_msg(self, kind, text, secondary=None, parent=None):
        parent_win = parent or self
        dialog = Gtk.MessageDialog(
            transient_for=parent_win, modal=True,
            message_type=kind,
            buttons=Gtk.ButtonsType.OK,
            text=text)
        if secondary:
            dialog.format_secondary_text(secondary)
        self._open_dialogs.add(dialog)
        def _on_msg_response(dlg, _r):
            self._open_dialogs.discard(dlg)
            dlg.destroy()
        dialog.connect("response", _on_msg_response)
        dialog.show_all()

    def _note_b64_encode(self, row):
        text, start, end = self._note_get_range(row)
        if text == "":
            return
        try:
            out = base64.b64encode(text.encode("utf-8")).decode("ascii")
        except Exception as e:
            self._note_msg(Gtk.MessageType.ERROR, "Base64 encode failed", str(e))
            return
        self._note_replace_range(row, start, end, out)

    def _note_b64_decode(self, row):
        text, start, end = self._note_get_range(row)
        if text == "":
            return
        raw = "".join(text.split())  # allow wrapped base64
        try:
            out = base64.b64decode(raw, validate=False).decode("utf-8")
        except Exception as e:
            self._note_msg(Gtk.MessageType.ERROR, "Base64 decode failed", str(e))
            return
        self._note_replace_range(row, start, end, out)

    def _note_json_format(self, row):
        text, start, end = self._note_get_range(row)
        if text.strip() == "":
            return
        try:
            data = json.loads(text)
            out = json.dumps(data, indent=2, ensure_ascii=False)
            if text.endswith("\n"):
                out += "\n"
        except json.JSONDecodeError as e:
            # put the cursor where the parser stopped, so the line shows
            it = start.copy()
            it.forward_chars(e.pos)
            row.buffer.place_cursor(it)
            if row.view is not None:
                row.view.scroll_to_iter(it, 0.1, False, 0.0, 0.0)
                row.view.grab_focus()
            self._note_msg(
                Gtk.MessageType.ERROR, "Invalid JSON",
                f"Line {e.lineno}, col {e.colno}: {e.msg}")
            return
        self._note_replace_range(row, start, end, out)
        lang = GtkSource.LanguageManager.get_default().get_language("json")
        if lang:
            row._wanted_lang = lang
            # only apply if buffer is not in heavy mode
            if not getattr(row, "_note_heavy", False):
                row.buffer.set_language(lang)

    def _on_note_button(self, view, event, row):
        if event.type != Gdk.EventType.BUTTON_PRESS or event.button != 3:
            return False
        menu = Gtk.Menu()
        items = (
            ("Markdown Preview", "note_preview",
             lambda r: self._note_toggle_preview(r)),
            ("Base64 Encode", "note_b64_enc", self._note_b64_encode),
            ("Base64 Decode", "note_b64_dec", self._note_b64_decode),
            ("JSON Format", "note_json_fmt", self._note_json_format),
        )
        for label, action_id, fn in items:
            acc = self._action_accel_label(action_id)
            text = f"{label}    {acc}" if acc else label
            item = Gtk.MenuItem(label=text)
            item.connect("activate", lambda _i, f=fn: f(row))
            menu.append(item)
        menu.show_all()
        menu.popup_at_pointer(event)
        return True

    def _build_search_bar(self, row, view):
        search_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6, margin=4)
        search_box.get_style_context().add_class("search-bar")

        entry = Gtk.SearchEntry()
        entry.set_placeholder_text("Search note...")
        entry.set_width_chars(30)

        search_settings = GtkSource.SearchSettings.new()
        search_settings.set_wrap_around(True)

        search_context = GtkSource.SearchContext.new(view.get_buffer(), search_settings)
        search_context.set_highlight(True)

        row.search_settings = search_settings
        row.search_context = search_context
        row.search_entry = entry
        row.search_box = search_box

        btn_prev = Gtk.Button.new_from_icon_name("go-up-symbolic", Gtk.IconSize.BUTTON)
        btn_prev.set_tooltip_text("Previous occurrence")
        btn_next = Gtk.Button.new_from_icon_name("go-down-symbolic", Gtk.IconSize.BUTTON)
        btn_next.set_tooltip_text("Next occurrence")

        btn_close = Gtk.Button.new_from_icon_name("window-close-symbolic", Gtk.IconSize.BUTTON)
        btn_close.set_relief(Gtk.ReliefStyle.NONE)
        btn_close.set_tooltip_text("Close search")

        chk_case = Gtk.CheckButton(label="Match Case")
        chk_word = Gtk.CheckButton(label="Whole Word")
        chk_highlight = Gtk.CheckButton(label="Highlight")
        chk_highlight.set_active(True)
        chk_highlight.set_tooltip_text("Highlight all matches")

        search_box.pack_start(entry, False, False, 0)
        search_box.pack_start(btn_prev, False, False, 0)
        search_box.pack_start(btn_next, False, False, 0)
        search_box.pack_start(chk_case, False, False, 0)
        search_box.pack_start(chk_word, False, False, 0)
        search_box.pack_start(chk_highlight, False, False, 0)
        search_box.pack_start(btn_close, False, False, 0)

        def page_again():
            # the editor's search follows its settings by itself; a page
            # preview's marks are made once, so make them again
            if (self._note_find_page(row) is not None
                    and getattr(row, "_page_find_js", True)
                    and hasattr(row.webview, "evaluate_javascript")):
                self._note_page_find_js(row, 0)

        def on_option(b, set_it):
            set_it(b.get_active())
            page_again()
        chk_case.connect("toggled", on_option, search_settings.set_case_sensitive)
        chk_word.connect("toggled", on_option, search_settings.set_at_word_boundaries)
        chk_highlight.connect("toggled", on_option, search_context.set_highlight)

        lbl_status = Gtk.Label(label="")
        lbl_status.get_style_context().add_class("session-sub")
        search_box.pack_start(lbl_status, False, False, 0)
        row.search_status_lbl = lbl_status

        def on_search_changed(entry_widget):
            text = entry_widget.get_text()
            search_settings.set_search_text(text or None)
            if text or self._note_find_page(row) is not None:
                # jump to the first match as you type
                self._search_find(row, forward=True)
            else:
                self._update_note_search_status(row)

        entry.connect("search-changed", on_search_changed)

        def go_next(*_):
            self._search_find(row, forward=True)

        def go_prev(*_):
            self._search_find(row, forward=False)

        entry.connect("activate", go_next)
        btn_next.connect("clicked", go_next)
        btn_prev.connect("clicked", go_prev)

        def on_close(*_):
            search_box.set_no_show_all(True)
            search_box.hide()
            search_settings.set_search_text(None)
            fc = self._note_find_page(row)
            if fc is not None:
                fc.search_finish()
                row._page_find = None
                if getattr(row, "_page_find_js", True) \
                        and hasattr(row.webview, "evaluate_javascript"):
                    self._note_page_find_js(row, 0)     # empty text: clears
            lbl_status.set_text("")
            view.grab_focus()

        btn_close.connect("clicked", on_close)

        def on_entry_key(widget, event):
            if event.keyval == Gdk.KEY_Escape:
                on_close()
                return True
            elif event.keyval == Gdk.KEY_F3:
                shift = (event.state & Gdk.ModifierType.SHIFT_MASK) != 0
                self._search_find(row, forward=not shift)
                return True
            return False
        entry.connect("key-press-event", on_entry_key)

        def on_occurrences_changed(*_):
            self._update_note_search_status(row)
        search_context.connect("notify::occurrences-count", on_occurrences_changed)

        search_box.set_no_show_all(True)
        search_box.hide()
        return search_box

    def _update_note_search_status(self, row):
        """Show current/total (e.g. 2/5) for the active Note Find match."""
        lbl = getattr(row, "search_status_lbl", None)
        if lbl is None or not hasattr(row, "search_context"):
            return
        if self._note_find_page(row) is not None:
            return                          # the page find sets it
        settings = row.search_settings
        ctx = row.search_context
        if not settings.get_search_text():
            lbl.set_text("")
            return
        cnt = ctx.get_occurrences_count()
        if cnt == 0:
            lbl.set_text("No matches")
            return
        if cnt < 0:
            # GtkSource still scanning the buffer
            lbl.set_text("…")
            return
        bounds = row.buffer.get_selection_bounds()
        if bounds:
            pos = ctx.get_occurrence_position(bounds[0], bounds[1])
            if pos > 0:
                lbl.set_text(f"{pos}/{cnt}")
                return
        lbl.set_text(f"{cnt} matches")

    # --- terminal (VTE) search -------------------------------------------

    def _term_get_all_text(self, term):
        """Best-effort full scrollback text for Find match counting.

        Prefer get_text_range_format (VTE >= 0.72). Deprecated get_text /
        get_text_range return NULL on modern VTE when PyGObject requests the
        attributes out-array, which made Find status stick on "No matches"
        even while search_find_next still jumped between hits.
        """
        if term is None:
            return ""
        try:
            _col, crow = term.get_cursor_position()
            crow = int(crow)
        except Exception:
            crow = 0
        try:
            vis = max(1, int(term.get_row_count()))
        except Exception:
            vis = 24
        try:
            sb = max(0, int(term.get_scrollback_lines()))
        except Exception:
            sb = 0
        start_row = max(0, crow - sb)
        end_row = crow + vis
        # Passing -1 as end_col is unsafe with some VTE versions: it can
        # wrap during size calculation and trigger a multi-GiB allocation.
        try:
            end_col = max(0, int(term.get_column_count()) - 1)
        except Exception:
            end_col = 500

        # Prefer modern get_text_range_format (VTE >= 0.72), with legacy fallback.
        text = _vte_text_range(term, start_row, 0, end_row, end_col)
        if text:
            return text
        try:
            text, _attrs = term.get_text(None)
            if text:
                return text
        except (TypeError, GLib.Error, Exception):
            try:
                text, _attrs = term.get_text(lambda *_a: False)
                if text:
                    return text
            except Exception:
                return ""
        return ""

    def _term_count_matches(self, term, needle, case_sensitive, whole_word):
        if not needle:
            return 0
        hay = self._term_get_all_text(term)
        if not hay:
            return 0
        pat = re.escape(needle)
        if whole_word:
            pat = r"\b" + pat + r"\b"
        flags = 0 if case_sensitive else re.IGNORECASE
        try:
            return len(re.findall(pat, hay, flags))
        except re.error:
            return 0

    def _update_term_search_status(self, row, current, total):
        lbl = getattr(row, "term_search_status_lbl", None)
        if lbl is None:
            return
        if not getattr(row, "term_search_entry", None) or not row.term_search_entry.get_text():
            lbl.set_text("")
        elif total <= 0:
            lbl.set_text("No matches")
        elif current > 0:
            lbl.set_text(f"{current}/{total}")
        else:
            lbl.set_text(f"{total} matches")

    def _build_term_search_bar(self, row, term):
        """Find bar for all VTE tabs (Shell, Serial, AI, Command, tmux, …)."""
        box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6,
                      margin=4)
        box.get_style_context().add_class("search-bar")
        entry = Gtk.SearchEntry()
        entry.set_placeholder_text("Search terminal...")
        entry.set_width_chars(30)
        btn_prev = Gtk.Button.new_from_icon_name("go-up-symbolic",
                                                 Gtk.IconSize.BUTTON)
        btn_prev.set_tooltip_text("Previous occurrence")
        btn_next = Gtk.Button.new_from_icon_name("go-down-symbolic",
                                                 Gtk.IconSize.BUTTON)
        btn_next.set_tooltip_text("Next occurrence")
        chk_case = Gtk.CheckButton(label="Match Case")
        chk_word = Gtk.CheckButton(label="Whole Word")
        chk_highlight = Gtk.CheckButton(label="Highlight")
        chk_highlight.set_active(True)
        chk_highlight.set_tooltip_text("Highlight all matches")
        btn_close = Gtk.Button.new_from_icon_name("window-close-symbolic",
                                                  Gtk.IconSize.BUTTON)
        btn_close.set_relief(Gtk.ReliefStyle.NONE)
        btn_close.set_tooltip_text("Close search")
        lbl_status = Gtk.Label(label="")
        lbl_status.get_style_context().add_class("session-sub")
        for w in (entry, btn_prev, btn_next, chk_case, chk_word,
                  chk_highlight, btn_close, lbl_status):
            box.pack_start(w, False, False, 0)
        row.term_search_box = box
        row.term_search_entry = entry
        row.term_search_status_lbl = lbl_status
        row.term_search_highlight = chk_highlight
        row._term_match_idx = 0

        def apply_regex():
            text = entry.get_text()
            if not text:
                term.search_set_regex(None, 0)
                return False
            # PCRE2: multiline + utf, caseless unless "Match Case"
            flags = 0x00000400 | 0x00080000
            if not chk_case.get_active():
                flags |= 0x00000008
            pat = re.escape(text)
            if chk_word.get_active():
                pat = r"\b" + pat + r"\b"
            try:
                rx = Vte.Regex.new_for_search(pat, -1, flags)
            except GLib.Error:
                return False
            term.search_set_regex(rx, 0)
            term.search_set_wrap_around(True)
            return True

        def clear_all_match_highlight():
            # Drop the search regex so VTE stops painting every hit, while
            # leaving the current selection (active match) intact.
            term.search_set_regex(None, 0)

        def refresh_highlight_decoration():
            if chk_highlight.get_active():
                apply_regex()
            else:
                clear_all_match_highlight()

        def go_next(*_, reset=False):
            if reset:
                row._term_match_idx = 0
            text = entry.get_text()
            if not text:
                row._term_match_idx = 0
                self._update_term_search_status(row, 0, 0)
                term.search_set_regex(None, 0)
                return
            if not apply_regex():
                row._term_match_idx = 0
                self._update_term_search_status(row, 0, 0)
                return
            found = term.search_find_next()
            if not chk_highlight.get_active():
                clear_all_match_highlight()
            total = self._term_count_matches(
                term, text, chk_case.get_active(), chk_word.get_active())
            if not found or total <= 0:
                row._term_match_idx = 0
                self._update_term_search_status(row, 0, total)
                return
            idx = row._term_match_idx
            if idx <= 0 or idx >= total:
                idx = 1
            else:
                idx = idx + 1
                if idx > total:
                    idx = 1
            row._term_match_idx = idx
            self._update_term_search_status(row, idx, total)

        def go_prev(*_):
            text = entry.get_text()
            if not text:
                row._term_match_idx = 0
                self._update_term_search_status(row, 0, 0)
                term.search_set_regex(None, 0)
                return
            if not apply_regex():
                row._term_match_idx = 0
                self._update_term_search_status(row, 0, 0)
                return
            found = term.search_find_previous()
            if not chk_highlight.get_active():
                clear_all_match_highlight()
            total = self._term_count_matches(
                term, text, chk_case.get_active(), chk_word.get_active())
            if not found or total <= 0:
                row._term_match_idx = 0
                self._update_term_search_status(row, 0, total)
                return
            idx = row._term_match_idx
            if idx <= 1:
                idx = total
            else:
                idx = idx - 1
            row._term_match_idx = idx
            self._update_term_search_status(row, idx, total)

        entry.connect("search-changed",
                      lambda *_: go_next(reset=True))  # jump as you type
        entry.connect("activate", go_next)
        btn_next.connect("clicked", go_next)
        btn_prev.connect("clicked", go_prev)
        chk_case.connect("toggled", lambda *_: go_next(reset=True))
        chk_word.connect("toggled", lambda *_: go_next(reset=True))
        chk_highlight.connect("toggled",
                              lambda *_: refresh_highlight_decoration())
        row._term_find_next = go_next  # so F3 works from the terminal too
        row._term_find_prev = go_prev

        def on_close(*_):
            box.set_no_show_all(True)
            box.hide()
            term.search_set_regex(None, 0)
            row._term_match_idx = 0
            lbl_status.set_text("")
            term.grab_focus()

        btn_close.connect("clicked", on_close)

        def on_key(_w, event):
            if event.keyval == Gdk.KEY_Escape:
                on_close()
                return True
            if event.keyval == Gdk.KEY_F3:
                shift = (event.state & Gdk.ModifierType.SHIFT_MASK) != 0
                go_prev() if shift else go_next()
                return True
            return False

        entry.connect("key-press-event", on_key)
        box.set_no_show_all(True)
        box.hide()
        return box

    def _term_find_trigger(self, row):
        if not hasattr(row, "term_search_box"):
            return
        row.term_search_box.set_no_show_all(False)
        row.term_search_box.show_all()
        row.page.queue_resize()
        row.term_search_entry.grab_focus()
        row.term_search_entry.select_region(0, -1)

    def _note_find_trigger(self, row):
        if not hasattr(row, "search_box"):
            return
        row.search_box.set_no_show_all(False)
        row.search_box.show_all()
        row.page.queue_resize()
        buf = row.buffer
        bounds = buf.get_selection_bounds()
        if bounds:
            start, end = bounds
            text = buf.get_text(start, end, True)
            if "\n" not in text and len(text) < 100:
                row.search_entry.set_text(text)
        # re-sync the entry text into the search settings so reopening Find
        # keeps working (on_close cleared it); select all so typing replaces
        row.search_settings.set_search_text(row.search_entry.get_text() or None)
        row.search_entry.grab_focus()
        row.search_entry.select_region(0, -1)

    @staticmethod
    def _set_page_scripts(wset, on):
        """Turn the page's own scripts on or off. Where WebKit can tell them
        apart (2.24+), JavaScript stays on with only the page's scripts off,
        so tabit's Find can still mark the matches; an older WebKit keeps
        all script off."""
        if hasattr(wset, "set_enable_javascript_markup"):
            wset.set_enable_javascript(True)
            wset.set_enable_javascript_markup(on)
        else:
            wset.set_enable_javascript(on)

    def _note_page_find_js(self, row, step):
        """Find in the page in tabit's colours (CSS highlights, run in a
        world of its own). step: 1 next, -1 previous, 0 again from the
        start. Falls back to WebKit's find where this cannot run."""
        st = row.search_settings
        text = st.get_search_text() or ""
        args = json.dumps([text, bool(st.get_case_sensitive()),
                           bool(st.get_at_word_boundaries()), step,
                           bool(row.search_context.get_highlight()),
                           PREVIEW_FIND_CSS])
        lbl = row.search_status_lbl

        def done(view, res):
            try:
                out = view.evaluate_javascript_finish(res).to_string()
            except Exception:
                out = "nohl"
            if out == "nohl":                   # no CSS highlights here
                row._page_find_js = False
                if text:
                    self._search_find(row, forward=step >= 0)
                return
            lbl.set_text("" if not text else
                         "No matches" if out == "0" else out)
        row.webview.evaluate_javascript(PREVIEW_FIND_JS + "(" + args + ")", -1,
                                        "tabit-find", None, None, done)

    def _note_find_page(self, row):
        """The webview's find, when a page preview stands in for the
        source (HTML, Markdown): the hidden source cannot show a match."""
        if not (getattr(row, "preview_on", False)
                and getattr(row, "webview", None) is not None
                and self._opens_full_width(row.file_path or "")):
            return None
        return row.webview.get_find_controller()

    def _note_page_find(self, row, fc, forward=True):
        """Find in the page preview: matches highlighted, the current one
        scrolled into view. A new text or option starts over."""
        text = row.search_settings.get_search_text()
        if not text:
            fc.search_finish()
            row._page_find = None
            row.search_status_lbl.set_text("")
            return
        F = WebKit2.FindOptions
        opts = F.WRAP_AROUND
        if not row.search_settings.get_case_sensitive():
            opts |= F.CASE_INSENSITIVE
        if row.search_settings.get_at_word_boundaries():
            opts |= F.AT_WORD_STARTS
        lbl = row.search_status_lbl
        n = getattr(row, "_page_find_n", 0)
        if getattr(row, "_page_find", None) == (text, int(opts)):
            if n:
                # WebKit says 1 for a next, so count the place here: 2/5
                row._page_find_i = ((row._page_find_i if forward
                                     else row._page_find_i - 2) % n) + 1
                lbl.set_text(f"{row._page_find_i}/{n}")
            fc.search_next() if forward else fc.search_previous()
            return
        row._page_find = (text, int(opts))
        row._page_find_n = 0
        if not getattr(row, "_page_find_hooked", False):
            row._page_find_hooked = True

            def found(_f, count):
                if not row._page_find_n:        # the new search's total
                    row._page_find_n, row._page_find_i = count, 1
                    lbl.set_text(f"1/{count}")
            fc.connect("found-text", found)
            fc.connect("failed-to-find-text", lambda _f: lbl.set_text("No matches"))
        fc.search(text, opts | (0 if forward else F.BACKWARDS), 1000)

    def _search_find(self, row, forward=True):
        if not hasattr(row, "search_context"):
            return
        fc = self._note_find_page(row)
        if fc is not None:
            if (getattr(row, "_page_find_js", True)
                    and hasattr(row.webview, "evaluate_javascript")):
                self._note_page_find_js(row, 1 if forward else -1)
            else:
                self._note_page_find(row, fc, forward)
            return
        buf = row.buffer
        insert_mark = buf.get_insert()
        start_iter = buf.get_iter_at_mark(insert_mark)

        if forward:
            res = row.search_context.forward(start_iter)
        else:
            res = row.search_context.backward(start_iter)

        if res and res[0]:
            match_start, match_end = res[1], res[2]
            sel_bounds = buf.get_selection_bounds()
            if sel_bounds and sel_bounds[0].equal(match_start) and sel_bounds[1].equal(match_end):
                if forward:
                    start_iter.forward_char()
                    res = row.search_context.forward(start_iter)
                else:
                    start_iter.backward_char()
                    res = row.search_context.backward(start_iter)
                if res and res[0]:
                    match_start, match_end = res[1], res[2]
                else:
                    self._update_note_search_status(row)
                    return

            buf.select_range(match_start, match_end)
            row.view.scroll_to_iter(match_start, 0.0, False, 0.5, 0.5)
        self._update_note_search_status(row)

    def _action_accel_label(self, action_id):
        pair = self._keys.get(action_id)
        if not pair:
            return ""
        return self._accel_label(*pair)

    def _refresh_note_title(self, row):
        if getattr(row, "kind", None) != "note":
            return
        base = (os.path.basename(row.file_path) if row.file_path
                else "untitled")
        star = " *" if row.buffer.get_modified() else ""
        row.title_text = base + star
        row.title_label.set_text(row.title_text)
        row.session_label = (f"{row.title_text} {row.sub_text}"
                             if row.sub_text else row.title_text)
        if self.listbox.get_selected_row() is row:
            self.set_title(f"{row.session_label} — tabit")

    def _save_note(self, row, save_as=False):
        if getattr(row, "kind", None) != "note":
            return False
        path = row.file_path
        if getattr(row, "note_unloaded", None):
            # its file was never read in: writing would empty it
            return True
        if path and self._is_binary_render(path):
            # The buffer was never filled from this file, so writing it back
            # would replace an image with an empty text file. Save As is no
            # safer: its chooser opens on this very path.
            return True
        if save_as or not path:
            chooser = Gtk.FileChooserDialog(
                title="Save note", parent=self,
                action=Gtk.FileChooserAction.SAVE)
            chooser.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                                "Save", Gtk.ResponseType.OK)
            chooser.set_do_overwrite_confirmation(True)
            if path:
                chooser.set_filename(path)
            else:
                chooser.set_current_name("untitled.txt")
            if chooser.run() != Gtk.ResponseType.OK:
                chooser.destroy()
                return False
            path = chooser.get_filename()
            chooser.destroy()
        try:
            start, end = row.buffer.get_bounds()
            text = row.buffer.get_text(start, end, True)
            with open(path, "w", encoding="utf-8") as f:
                f.write(text)
        except OSError as e:
            self._note_msg(Gtk.MessageType.ERROR, "Could not save", str(e))
            return False
        row.file_path = os.path.abspath(path)
        row.argv = [NOTE_SENTINEL, row.file_path]
        row.sub_text = os.path.dirname(row.file_path)
        row.subtitle.set_text(row.sub_text)
        row.subtitle.set_no_show_all(False)
        row.subtitle.show()
        row.set_tooltip_text(row.file_path)
        lang = GtkSource.LanguageManager.get_default().guess_language(
            row.file_path, None)
        row.buffer.set_language(lang)
        row.buffer.set_modified(False)
        self._refresh_note_title(row)
        self._save_sessions()
        return True

    def _confirm_close_row(self, row):
        """Return True if row may be closed (notes prompt when dirty)."""
        if getattr(row, "kind", None) != "note":
            return True
        if not row.buffer.get_modified():
            return True
        name = row.file_path or "untitled"
        dialog = Gtk.MessageDialog(
            transient_for=self, modal=True,
            message_type=Gtk.MessageType.QUESTION,
            buttons=Gtk.ButtonsType.NONE,
            text=f'"{os.path.basename(name)}" has unsaved changes.')
        dialog.format_secondary_text("Save before closing?")
        dialog.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                           "Discard", Gtk.ResponseType.REJECT,
                           "Save", Gtk.ResponseType.ACCEPT)
        dialog.set_default_response(Gtk.ResponseType.ACCEPT)
        resp = dialog.run()
        dialog.destroy()
        if resp == Gtk.ResponseType.ACCEPT:
            return self._save_note(row)
        # only Discard throws it away: Esc and the window X keep the note
        return resp == Gtk.ResponseType.REJECT

    def _set_app_icon(self):
        # running from the repo: load the svg next to this script; once
        # installed, tabit.py has no svg beside it so use the theme icon
        here = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                            "tabit.svg")
        if os.path.isfile(here):
            try:
                self.set_icon_from_file(here)
                return
            except GLib.Error:
                pass
        self.set_icon_name("tabit")

    def _on_delete_event(self, *_a):
        for d in list(getattr(self, "_open_dialogs", [])):
            try:
                d.response(Gtk.ResponseType.CANCEL)
                d.destroy()
            except Exception:
                pass
        self._open_dialogs.clear()

        for row in list(self.listbox.get_children()):
            if not self._confirm_close_row(row):
                return True  # abort window close
        # A first message sent since the last sweep has made a session
        # the saved command does not know about yet.
        try:
            jobs = self._ai_hunt_jobs()
            self._ai_hunt_apply(self._ai_hunt_scan(jobs),
                                {j[0]: j[0].argv for j in jobs})
        except Exception:
            pass
        self._save_sessions()  # capture each shell's current cwd before exit
        self._save_sidebar_geometry()
        # Window teardown destroys VTE widgets and may fire child-exited for
        # every attached tab. Mark shutdown so any kill helper path (e.g.
        # intentional close racing teardown) does NOT kill-session —
        # tabs/groups + tmux sessions must resume/Attach.
        self._shutting_down = True
        self._remote_stop(unpublish=False)  # keep the Tailscale mapping for next start
        self._local_stop()
        # Nearby: take its firewall rule away; tabs survive, a LAN door should not
        nearby = getattr(getattr(self, "_chat_manager", None), "nearby", None)
        if nearby is not None and nearby.on():
            nearby.turn_off()
        return False

    def _move_session(self, delta, row=None):
        """Reorder the focused tab (Ctrl+Shift+PageUp/Down), or `row`.

        Collapsed groups are atomic: an ungrouped tab jumps over them and
        never joins. Internal reorder only happens in expanded groups; if the
        tab is somehow inside a collapsed group, expand first then move.
        """
        if row is None:
            row = self.listbox.get_selected_row()
        if row is None:
            return
        if getattr(row, "kind", None) == "group_header":
            self._move_group(row.group_color, delta)
            return
        rows = self._session_rows()  # ignore group-header rows
        if row not in rows:
            return
        blocks = self._blocks()
        g = row.group_color
        if g:
            # already in a group — if collapsed, expand so the move is visible
            if g in self._collapsed_groups:
                self._set_group_collapsed(g, False)
                if self.listbox.get_selected_row() is not row:
                    self.listbox.select_row(row)
                blocks = self._blocks()
            gb = next((b for b in blocks if b[0] == "group" and b[1] == g), None)
            if gb is None or row not in gb[2]:
                return
            members = gb[2]
            gi = members.index(row)
            if (delta < 0 and gi == 0) or (delta > 0 and gi == len(members) - 1):
                # leave group and park the tab just outside the group block
                self._apply_group(row, None)
                blocks = self._blocks()
                # row is now its own top-level block; place it before/after the group
                gi_b = next((i for i, b in enumerate(blocks)
                             if b[0] == "group" and b[1] == g), None)
                bi = next((i for i, b in enumerate(blocks)
                           if b[0] == "tab" and b[1] is row), None)
                if gi_b is not None and bi is not None:
                    blocks.pop(bi)
                    if bi < gi_b:
                        gi_b -= 1
                    # delta < 0 was leaving past the top → sit above group
                    # delta > 0 was leaving past the bottom → sit below group
                    insert_at = gi_b if delta < 0 else gi_b + 1
                    blocks.insert(insert_at, ("tab", row))
                    self._apply_block_order(blocks)
                else:
                    self._relayout()
                self._save_sessions()  # immediate: soon() can be lost on quick restart
            else:                             # reorder within the (expanded) group
                members[gi], members[gi + delta] = \
                    members[gi + delta], members[gi]
                self._apply_block_order(blocks)
            return
        # ungrouped tab: move among top-level blocks
        bi = next(i for i, b in enumerate(blocks)
                  if b[0] == "tab" and b[1] is row)
        j = bi + delta
        if j < 0 or j >= len(blocks):
            return
        neighbor = blocks[j]
        if neighbor[0] == "group":
            color = neighbor[1]
            if color in self._collapsed_groups:
                # collapsed = one block: jump past the whole group, do not join
                blocks[bi], blocks[j] = blocks[j], blocks[bi]
                self._apply_block_order(blocks)
            else:
                # expanded group: join at the near edge (existing behavior)
                self._apply_group(row, color)
                blocks.pop(bi)
                members = neighbor[2]
                members.insert(0, row) if delta > 0 else members.append(row)
                self._apply_block_order(blocks)
        else:                                 # swap with the adjacent tab
            blocks[bi], blocks[j] = blocks[j], blocks[bi]
            self._apply_block_order(blocks)

    # --- drag-to-reorder --------------------------------------------------

    def _enable_row_dnd(self, row, hit):
        target = Gtk.TargetEntry.new("TABIT_ROW", Gtk.TargetFlags.SAME_APP, 0)
        hit.drag_source_set(Gdk.ModifierType.BUTTON1_MASK, [target],
                            Gdk.DragAction.MOVE)
        hit.connect("drag-begin", self._on_row_drag_begin, row)
        hit.connect("drag-end", self._on_row_drag_end, row)
        hit.connect("drag-data-get", self._on_row_drag_get)
        # MOTION|DROP keep auto accept + finish; drop HIGHLIGHT so we can
        # draw our own themed drop frame instead of the default green box
        row.drag_dest_set(Gtk.DestDefaults.MOTION | Gtk.DestDefaults.DROP,
                          [target], Gdk.DragAction.MOVE)
        row.connect("drag-data-received", self._on_row_drop)
        row.connect("drag-motion", self._on_row_drag_motion)
        row.connect("drag-leave", self._on_row_drag_leave)

    def _snapshot_widget_pixbuf(self, widget):
        """Best-effort screenshot of a mapped widget (for drag ghost)."""
        try:
            win = widget.get_window()
            if win is None:
                return None
            alloc = widget.get_allocation()
            w, h = alloc.width, alloc.height
            if w < 8 or h < 8:
                return None
            # ListBox rows share the parent window; use allocation offsets
            return Gdk.pixbuf_get_from_window(win, alloc.x, alloc.y, w, h)
        except Exception:
            return None

    def _build_drag_ghost_pixbuf(self, row):
        """Floating drag icon: prefer a live snapshot, else a built mini-row."""
        pb = self._snapshot_widget_pixbuf(row)
        if pb is not None:
            return self._pixbuf_with_alpha(pb, 0.88)

        # Fallback: synthesize a small row (icon + title + group stripe)
        box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        box.get_style_context().add_class("drag-ghost")
        bar = Gtk.Box()
        bar.set_size_request(4, 22)
        bar.get_style_context().add_class("group-bar")
        g = getattr(row, "group_color", None)
        if g:
            bar.get_style_context().add_class("grp-" + g)
        box.pack_start(bar, False, False, 0)
        if getattr(row, "kind", None) == "group_header":
            name = (self._group_names.get(g) or (g or "group")).upper()
            box.pack_start(Gtk.Label(label=f"▾ {name}"), False, False, 0)
        else:
            icon_name = getattr(row, "icon_name", None) or "utilities-terminal-symbolic"
            box.pack_start(self._session_icon(icon_name), False, False, 0)
            title = getattr(row, "title_text", None) or getattr(row, "session_label", "tab")
            lbl = Gtk.Label(label=title)
            lbl.set_ellipsize(Pango.EllipsizeMode.END)
            lbl.set_max_width_chars(28)
            box.pack_start(lbl, False, False, 0)

        off = Gtk.OffscreenWindow()
        # match sidebar width-ish so ghost is readable
        side_w = 0
        try:
            side_w = self.listbox.get_allocated_width()
        except Exception:
            pass
        off.set_default_size(max(side_w - 8, 160), 1)
        off.add(box)
        off.show_all()
        # let GTK realize/layout the offscreen tree
        while Gtk.events_pending():
            Gtk.main_iteration_do(False)
        try:
            pb = off.get_pixbuf()
        except Exception:
            pb = None
        off.destroy()
        if pb is None:
            return None
        return self._pixbuf_with_alpha(pb, 0.92)

    @staticmethod
    def _pixbuf_with_alpha(pixbuf, alpha):
        """Return a copy of pixbuf with overall opacity (0..1)."""
        try:
            import cairo
            w, h = pixbuf.get_width(), pixbuf.get_height()
            surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, w, h)
            cr = cairo.Context(surface)
            Gdk.cairo_set_source_pixbuf(cr, pixbuf, 0, 0)
            cr.paint_with_alpha(max(0.0, min(1.0, alpha)))
            return Gdk.pixbuf_get_from_surface(surface, 0, 0, w, h)
        except Exception:
            return pixbuf

    def _on_row_drag_begin(self, _hit, context, row):
        self._drag_row = row
        row.get_style_context().add_class("dragging")
        # clear leftover drop highlights from a previous drag
        for r in self.listbox.get_children():
            self._clear_drop_classes(r)
        pb = self._build_drag_ghost_pixbuf(row)
        if pb is not None:
            # hot spot near left-center so the stripe stays under the cursor
            hot_x = min(16, max(4, pb.get_width() // 8))
            hot_y = max(4, pb.get_height() // 2)
            Gtk.drag_set_icon_pixbuf(context, pb, hot_x, hot_y)
        else:
            Gtk.drag_set_icon_default(context)

    def _on_row_drag_end(self, _hit, _ctx, row):
        row.get_style_context().remove_class("dragging")
        for r in self.listbox.get_children():
            self._clear_drop_classes(r)
            r.get_style_context().remove_class("dragging")
        # drop handler usually clears this first; keep end-path safe on cancel
        if getattr(self, "_drag_row", None) is row:
            self._drag_row = None

    _DROP_CLASSES = ("drop-into", "drop-above", "drop-below")

    @staticmethod
    def _row_drop_zone(row, y):
        # top/bottom quarters reorder; the middle half joins the group
        h = row.get_allocation().height or 1
        if y < h * 0.25:
            return "above"
        if y > h * 0.75:
            return "below"
        return "into"

    @staticmethod
    def _clear_drop_classes(row):
        ctx = row.get_style_context()
        for c in Tabit._DROP_CLASSES:
            ctx.remove_class(c)

    def _on_row_drag_motion(self, row, _ctx, _x, y, _time):
        self._clear_drop_classes(row)
        row.get_style_context().add_class("drop-" + self._row_drop_zone(row, y))
        return False  # let DestDefaults.MOTION set the drag status

    def _on_row_drag_leave(self, row, _ctx, _time):
        self._clear_drop_classes(row)

    @staticmethod
    def _on_row_drag_get(_hit, _ctx, data, _info, _time):
        data.set(data.get_target(), 8, b"1")  # payload unused; _drag_row holds it

    def _on_row_drop(self, row, _ctx, _x, y, _data, _info, _time):
        self._clear_drop_classes(row)
        dragged = getattr(self, "_drag_row", None)
        self._drag_row = None
        if dragged is None or dragged is row:
            return

        # 1. Move whole group if dragging a group header
        if getattr(dragged, "kind", None) == "group_header":
            self._drop_group(dragged.group_color, row, y)
            return

        # 2. Drop single tab onto a group header
        if getattr(row, "kind", None) == "group_header":
            target_color = row.group_color
            if target_color:
                self._apply_group(dragged, target_color)
                if target_color in self._collapsed_groups:
                    self._collapsed_groups.discard(target_color)
                    self._save_collapsed_groups()
                rows = self._session_rows()
                if dragged in rows:
                    rows.remove(dragged)
                group_members = [r for r in rows if getattr(r, "group_color", None) == target_color]
                idx = rows.index(group_members[0]) if group_members else len(rows)
                rows.insert(idx, dragged)
                for i, r in enumerate(rows):
                    r._order = i
                self._order_seq = len(rows)
                self._relayout()
                self.listbox.select_row(dragged)
                self._save_sessions()
            return

        # 3. Drop single tab onto another session tab
        zone = self._row_drop_zone(row, y)
        if zone == "into":
            self._group_with(dragged, row)
            return

        target_group = getattr(row, "group_color", None)
        if target_group:
            self._apply_group(dragged, target_group)
            if target_group in self._collapsed_groups:
                self._collapsed_groups.discard(target_group)
                self._save_collapsed_groups()
        else:
            # reorder next to an ungrouped tab → leave any previous group
            # (previously color was kept, so restart put the tab back in group)
            if getattr(dragged, "group_color", None):
                self._apply_group(dragged, None)

        before = (zone == "above")
        rows = self._session_rows()
        if dragged in rows:
            rows.remove(dragged)
        if row in rows:
            idx = rows.index(row) + (0 if before else 1)
            rows.insert(idx, dragged)
            for i, r in enumerate(rows):
                r._order = i
            self._order_seq = len(rows)
        self._relayout()
        self.listbox.select_row(dragged)
        self._save_sessions()

    def _session_rows(self):
        """Session rows (not group headers), in visual order."""
        return sorted((r for r in self.listbox.get_children()
                       if getattr(r, "kind", None) != "group_header"),
                      key=lambda r: r._order)

    def _blocks(self):
        """Sidebar as movable blocks: ('tab', row) or ('group', color, rows)."""
        blocks, seen = [], set()
        sessions = self._session_rows()
        for r in sessions:
            g = r.group_color
            if g:
                if g in seen:
                    continue
                blocks.append(("group", g,
                               [m for m in sessions if m.group_color == g]))
                seen.add(g)
            else:
                blocks.append(("tab", r))
        return blocks

    def _apply_block_order(self, blocks):
        o = 0
        for b in blocks:
            for r in ([b[1]] if b[0] == "tab" else b[2]):
                r._order = o
                o += 1
        self._relayout()
        self._save_sessions_soon()

    def _move_block(self, match, delta):
        blocks = self._blocks()
        bi = next((i for i, b in enumerate(blocks) if match(b)), None)
        if bi is None:
            return
        j = bi + delta
        if 0 <= j < len(blocks):
            blocks[bi], blocks[j] = blocks[j], blocks[bi]
            self._apply_block_order(blocks)

    def _move_group(self, color, delta):
        self._move_block(lambda b: b[0] == "group" and b[1] == color, delta)
        header_row = next((r for r in self.listbox.get_children()
                           if getattr(r, "kind", None) == "group_header" and getattr(r, "group_color", None) == color), None)
        if header_row:
            self.listbox.select_row(header_row)
            self.listbox.grab_focus()

    def _drop_group(self, color, target_row, y):
        """Move a whole group (dragged by its header) next to target_row."""
        tcolor = target_row.group_color
        if tcolor == color:
            return  # dropped on its own group
        blocks = self._blocks()
        gi = next((i for i, b in enumerate(blocks)
                   if b[0] == "group" and b[1] == color), None)
        if gi is None:
            return
        if tcolor:
            ti = next(i for i, b in enumerate(blocks)
                      if b[0] == "group" and b[1] == tcolor)
        else:
            ti = next(i for i, b in enumerate(blocks)
                      if b[0] == "tab" and b[1] is target_row)
        grp = blocks.pop(gi)
        if gi < ti:
            ti -= 1
        before = y < (target_row.get_allocation().height or 1) / 2
        blocks.insert(ti if before else ti + 1, grp)
        self._apply_block_order(blocks)

    def _new_group_color(self):
        used = {getattr(r, "group_color", None) for r in self._session_rows()}
        free_base = [c for c in GROUP_BASE_COLORS if c not in used]
        if free_base:
            return random.choice(free_base)
        free_rgb = [c for c in GROUP_RGB_COLORS if c not in used]
        return random.choice(free_rgb or GROUP_COLORS)

    def _group_with(self, dragged, target):
        color = getattr(target, "group_color", None)
        if not color:                      # target ungrouped → start a new group
            color = self._new_group_color()
            self._apply_group(target, color)
        self._apply_group(dragged, color)
        # joining a collapsed group expands it so the new member is visible
        if color in self._collapsed_groups:
            self._collapsed_groups.discard(color)
            self._save_collapsed_groups()
        self._relayout()
        self._save_sessions()

    def _make_group_header(self, color, member_count=0):
        row = Gtk.ListBoxRow()
        row.set_selectable(True)
        row.set_can_focus(True)
        row.set_focus_on_click(False)
        row.kind = "group_header"
        row.group_color = color
        row.get_style_context().add_class("group-header")
        row.get_style_context().add_class("grp-" + color)
        box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        collapsed = color in self._collapsed_groups
        chev = Gtk.Label(label="▶" if collapsed else "▼")
        chev.get_style_context().add_class("group-chevron")
        chev.set_xalign(0.5)
        box.pack_start(chev, False, False, 0)
        row.chevron = chev
        # member count shown when collapsed so you still know how many tabs hide
        count_lbl = Gtk.Label(label=f"({member_count})" if collapsed else "")
        count_lbl.get_style_context().add_class("group-count")
        count_lbl.set_margin_right(6)
        count_lbl.set_no_show_all(not collapsed)
        if collapsed:
            count_lbl.show()
        box.pack_start(count_lbl, False, False, 0)
        row.count_label = count_lbl
        dot = Gtk.Box()
        dot.set_size_request(9, 9)
        dot.set_valign(Gtk.Align.CENTER)
        dot.get_style_context().add_class("group-dot")
        dot.get_style_context().add_class("grp-" + color)
        box.pack_start(dot, False, False, 0)
        name = _group_label(color, self._group_names)
        name_lbl = Gtk.Label(label=name.upper(), xalign=0)
        name_lbl.get_style_context().add_class("group-name")
        box.pack_start(name_lbl, False, False, 0)
        # Spacer pushes AI summary to the right (same side as tab status icons)
        spacer = Gtk.Label()
        box.pack_start(spacer, True, True, 0)
        # AI status summary (collapsed only; not clickable — whole header
        # EventBox owns expand/collapse + drag)
        ai_sum = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=2)
        ai_sum.get_style_context().add_class("group-ai-summary")
        ai_sum.set_halign(Gtk.Align.END)
        ai_sum.set_no_show_all(True)
        ai_sum.hide()
        row.ai_summary_box = ai_sum
        row.ai_summary_slots = {}
        for st in self._AI_ATTENTION_ORDER:
            slot_box, pack = self._ai_agg_slot_widgets(st, for_click=None)
            ai_sum.pack_start(slot_box, False, False, 0)
            row.ai_summary_slots[st] = pack
        box.pack_start(ai_sum, False, False, 0)
        hit = Gtk.EventBox()
        hit.set_tooltip_text(
            "Click to expand" if collapsed else "Click to collapse")
        hit.add(box)
        hit.connect("button-press-event", self._on_header_button, row)
        hit.connect("button-release-event", self._on_header_release, row)
        # drag the header to move the whole group (source only; not a drop dest)
        target = Gtk.TargetEntry.new("TABIT_ROW", Gtk.TargetFlags.SAME_APP, 0)
        hit.drag_source_set(Gdk.ModifierType.BUTTON1_MASK, [target],
                            Gdk.DragAction.MOVE)
        hit.connect("drag-begin", self._on_header_drag_begin, row)
        hit.connect("drag-end", self._on_row_drag_end, row)
        hit.connect("drag-data-get", self._on_row_drag_get)
        row._hdr_did_drag = False
        row._hdr_ignore_release = False
        row._hdr_toggle_src = None
        row.add(hit)
        return row

    def _cancel_header_toggle(self, row):
        src = getattr(row, "_hdr_toggle_src", None)
        if src is not None:
            GLib.source_remove(src)
            row._hdr_toggle_src = None

    def _on_header_drag_begin(self, widget, context, row):
        # dragging the header: do not treat the click as collapse/expand
        row._hdr_did_drag = True
        self._cancel_header_toggle(row)
        self._on_row_drag_begin(widget, context, row)

    def _on_header_release(self, _hit, event, row):
        """Single-click (no drag / no double-click) toggles collapse."""
        if event.button != 1:
            return False
        if getattr(row, "_hdr_ignore_release", False):
            row._hdr_ignore_release = False
            return False
        if getattr(row, "_hdr_did_drag", False):
            row._hdr_did_drag = False
            return False
        color = getattr(row, "group_color", None)
        if not color:
            return False
        # delay so a double-click rename can cancel the pending toggle
        self._cancel_header_toggle(row)

        def fire():
            row._hdr_toggle_src = None
            self._toggle_group_collapsed(color)
            return False

        row._hdr_toggle_src = GLib.timeout_add(220, fire)
        return False

    def _group_header_row(self, color):
        """Current listbox row for a group header (headers are rebuilt on relayout)."""
        return next(
            (r for r in self.listbox.get_children()
             if getattr(r, "kind", None) == "group_header"
             and getattr(r, "group_color", None) == color),
            None)

    def _set_group_collapsed(self, color, collapsed):
        """Show or hide a group's member tabs; persist across restarts.

        Collapse always hides members. If a member was selected, selection
        moves to the group header (stack keeps the last terminal page).
        """
        if not color:
            return
        prev_selected = self.listbox.get_selected_row()
        prev_kind = getattr(prev_selected, "kind", None) if prev_selected else None
        prev_color = getattr(prev_selected, "group_color", None) if prev_selected else None
        # session rows survive relayout; headers do not
        prev_session = (
            prev_selected if prev_selected is not None
            and prev_kind != "group_header"
            and prev_selected.get_parent() is not None
            else None)

        if collapsed:
            self._collapsed_groups.add(color)
        else:
            self._collapsed_groups.discard(color)
        self._save_collapsed_groups()
        self._relayout()

        header_row = self._group_header_row(color)
        if collapsed:
            # always land on header so a hidden member is not left "selected"
            if header_row is not None:
                self.listbox.select_row(header_row)
            return

        # expand: restore previous selection when possible
        if (prev_session is not None
                and prev_session.get_parent() is not None
                and prev_session.get_visible()
                and getattr(prev_session, "group_color", None) == color):
            self.listbox.select_row(prev_session)
        elif header_row is not None and prev_color == color:
            self.listbox.select_row(header_row)
        elif (prev_session is not None
              and prev_session.get_parent() is not None
              and prev_session.get_visible()):
            self.listbox.select_row(prev_session)
        elif header_row is not None:
            self.listbox.select_row(header_row)

    def _toggle_group_collapsed(self, color):
        if not color:
            return
        self._set_group_collapsed(color, color not in self._collapsed_groups)

    def _apply_group_collapse(self):
        """Hide members of collapsed groups. State and UI always match."""
        sessions = self._session_rows()
        group_members = {}
        for r in sessions:
            g = getattr(r, "group_color", None)
            if g:
                group_members.setdefault(g, []).append(r)

        for r in sessions:
            g = getattr(r, "group_color", None)
            if g and g in self._collapsed_groups:
                r.set_no_show_all(True)
                r.hide()
            else:
                r.set_no_show_all(False)
                r.show()

        for header in (r for r in self.listbox.get_children()
                       if getattr(r, "kind", None) == "group_header"):
            g = header.group_color
            members = group_members.get(g, [])
            is_collapsed = g in self._collapsed_groups
            if hasattr(header, "chevron"):
                header.chevron.set_text("▶" if is_collapsed else "▼")
            if hasattr(header, "count_label"):
                header.count_label.set_text(f"({len(members)})" if is_collapsed else "")
                header.count_label.set_visible(is_collapsed)
        self._schedule_ai_summary_refresh()

    def _relayout(self):
        """Rebuild the sidebar: each group's members cluster under a color
        header, ungrouped tabs keep their place. Collapsed groups hide members."""
        children = self.listbox.get_children()
        for h in children:
            if getattr(h, "kind", None) == "group_header":
                self.listbox.remove(h)
        sessions = self._session_rows()
        seq, emitted = [], set()
        for r in sessions:
            g = getattr(r, "group_color", None)
            if g:
                if g in emitted:
                    continue
                members = [m for m in sessions if m.group_color == g]
                seq.append(self._make_group_header(g, member_count=len(members)))
                seq.extend(members)
                emitted.add(g)
            else:
                seq.append(r)
        for i, r in enumerate(seq):
            r._order = i
            if getattr(r, "kind", None) == "group_header":
                self.listbox.add(r)
        self._order_seq = len(seq)
        self.listbox.invalidate_sort()
        self.listbox.show_all()
        self._apply_group_collapse()
        # show_all would re-show hidden agent icons; re-apply visibility
        self._refresh_ai_status_widgets()
        # peeks/header aggregates (also scheduled from _refresh_ai_status_widgets)
        self._schedule_ai_summary_refresh()
        # forget names / collapse flags of colors no longer in use
        # (not when the tab list could not be read: its groups are not here)
        if not (getattr(self, "_restoring_sessions", False)
                or getattr(self, "_sessions_unreadable", False)):
            # tabs not restored keep their group: their colors stay in use
            emitted = set(emitted) | {
                s.get("color") for s in getattr(self, "_unrestored", [])
                if isinstance(s, dict)}
            pruned = False
            for c in list(self._group_names):
                if c not in emitted:
                    del self._group_names[c]
                    pruned = True
            collapsed_pruned = False
            for c in list(self._collapsed_groups):
                if c not in emitted:
                    self._collapsed_groups.discard(c)
                    collapsed_pruned = True
            if pruned:
                self._save_group_names()
            if collapsed_pruned:
                self._save_collapsed_groups()

    def _save_group_names(self):
        self._save_settings({"group_names": self._group_names})

    def _save_collapsed_groups(self):
        self._save_settings({"collapsed_groups": sorted(self._collapsed_groups)})

    def _on_header_button(self, _hit, event, row):
        color = getattr(row, "group_color", "red")
        if event.button == 1 and event.type == Gdk.EventType.BUTTON_PRESS:
            # start of a potential click; drag-begin will clear this
            row._hdr_did_drag = False
            return False
        if event.button == 1 and event.type == Gdk.EventType.DOUBLE_BUTTON_PRESS:
            # double-click renames; cancel any pending single-click toggle
            self._cancel_header_toggle(row)
            row._hdr_ignore_release = True
            GLib.idle_add(self._rename_group, row)
            return True
        if event.button != 3 or event.type != Gdk.EventType.BUTTON_PRESS:
            return False
        self._cancel_header_toggle(row)
        menu = Gtk.Menu()
        collapsed = color in self._collapsed_groups
        ce = Gtk.MenuItem(label="Expand group" if collapsed else "Collapse group")
        ce.connect("activate",
                   lambda *_: self._set_group_collapsed(color, not collapsed))
        rn = Gtk.MenuItem(label="Rename group…")
        rn.connect("activate", lambda *_: self._rename_group(row))
        up = Gtk.MenuItem(label="Move group up")
        up.connect("activate", lambda *_: self._move_group(color, -1))
        dn = Gtk.MenuItem(label="Move group down")
        dn.connect("activate", lambda *_: self._move_group(color, 1))
        ug = Gtk.MenuItem(label="Ungroup")
        ug.connect("activate", lambda *_: self._ungroup(color))
        for it in (ce, rn, up, dn, ug):
            menu.append(it)
        menu.show_all()
        menu.popup_at_pointer(event)
        return True

    def _build_color_swatch_grid(self, current_color, on_select=None, include_none=False):
        """Build classic 2-row color swatches plus an expandable 6-bit RGB grid."""
        used_colors = {getattr(r, "group_color", None) for r in self._session_rows()
                       if getattr(r, "group_color", None) and getattr(r, "group_color", None) != current_color}

        color_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin_top=6, margin_bottom=4)
        row1 = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        row2 = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        color_box.pack_start(row1, False, False, 0)
        color_box.pack_start(row2, False, False, 0)

        swatches = {}
        active_color = [current_color]

        def add_swatch(target_row, c, size):
            btn = Gtk.Button()
            btn.set_can_focus(False)
            btn.get_style_context().add_class("color-swatch")

            if c is None:
                btn.set_tooltip_text("None (Ungrouped)")
            elif c in used_colors:
                name = _group_label(c, self._group_names)
                btn.set_tooltip_text(f"{name} (In use)")
            else:
                name = _group_label(c, self._group_names)
                btn.set_tooltip_text(name)

            overlay = Gtk.Overlay()
            dot = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL)
            dot.set_size_request(size, size)
            dot.set_valign(Gtk.Align.CENTER)
            dot.set_halign(Gtk.Align.CENTER)
            dot.get_style_context().add_class("group-dot")
            if c is None:
                dot.get_style_context().add_class("grp-none")
            else:
                dot.get_style_context().add_class("grp-" + c)

            is_selected = (current_color == c)
            symbol = ("✕" if c is None else "✔") if is_selected else ""

            check = Gtk.Label(label=symbol)
            check.set_xalign(0.5)
            check.set_yalign(0.5)
            check.set_valign(Gtk.Align.CENTER)
            check.set_halign(Gtk.Align.CENTER)
            check.get_style_context().add_class("swatch-check")
            if c and _group_color_is_light(c):
                check.get_style_context().add_class("dark-text")
            dot.pack_start(check, True, True, 0)
            overlay.add(dot)

            if c is not None and c in used_colors:
                badge = Gtk.Box()
                badge.set_size_request(6, 6)
                badge.set_valign(Gtk.Align.START)
                badge.set_halign(Gtk.Align.END)
                badge.get_style_context().add_class("in-use-badge")
                overlay.add_overlay(badge)

            btn.add(overlay)

            def make_click_handler(target_c):
                def on_click(_b):
                    active_color[0] = target_c
                    for k, b_item in swatches.items():
                        ov = b_item.get_child()
                        if isinstance(ov, Gtk.Overlay):
                            d_box = ov.get_children()[0]
                            for child in d_box.get_children():
                                if isinstance(child, Gtk.Label):
                                    child.set_text(("✕" if k is None else "✔") if k == target_c else "")
                    if on_select:
                        on_select(target_c)
                return on_click

            btn.connect("clicked", make_click_handler(c))
            swatches[c] = btn
            target_row.pack_start(btn, False, False, 0)

        base_colors = list(GROUP_BASE_COLORS)
        if include_none:
            base_colors.insert(0, None)
        half = (len(base_colors) + 1) // 2
        for idx, c in enumerate(base_colors):
            add_swatch(row1 if idx < half else row2, c, 22)

        rgb_keys = list(GROUP_RGB_COLORS)
        expander = Gtk.Expander(label=f"More colors ({len(rgb_keys)})")
        expander.set_expanded(current_color in GROUP_RGB_COLORS)
        rgb_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4, margin_top=4)
        for start in range(0, len(rgb_keys), 8):
            rgb_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
            for c in rgb_keys[start:start + 8]:
                add_swatch(rgb_row, c, 20)
            rgb_box.pack_start(rgb_row, False, False, 0)
        expander.add(rgb_box)
        color_box.pack_start(expander, False, False, 0)

        return color_box, active_color

    def _rename_group(self, row):
        """Edit group name and color in a popover bubble anchored to the right of the header."""
        color = getattr(row, "group_color", "red")
        old = getattr(self, "_group_pop", None)
        if old is not None:
            old.popdown()

        pop = Gtk.Popover.new(row)
        pop.set_position(Gtk.PositionType.RIGHT)
        pop.set_modal(True)

        vbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10, margin=10)

        # Name row (Entry + OK button)
        name_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        entry = Gtk.Entry(text=self._group_names.get(color, ""), width_chars=16)
        entry.set_placeholder_text(_group_color_label(color))
        ok = Gtk.Button(label="OK")
        ok.get_style_context().add_class("suggested-action")
        name_box.pack_start(entry, True, True, 0)
        name_box.pack_start(ok, False, False, 0)
        vbox.pack_start(name_box, False, False, 0)

        color_box, active_color = self._build_color_swatch_grid(color, include_none=True)
        vbox.pack_start(color_box, False, False, 0)
        pop.add(vbox)
        vbox.show_all()
        self._group_pop = pop

        def apply(*_a):
            name = entry.get_text().strip()
            new_color = active_color[0]

            if new_color is None:
                self._ungroup(color)
                pop.popdown()
                return

            if new_color != color:
                self._recolor_group(color, new_color)
                if name:
                    self._group_names[new_color] = name
            else:
                if name:
                    self._group_names[color] = name
                else:
                    self._group_names.pop(color, None)

            self._save_group_names()
            self._relayout()

            # Reselect the renamed group header to keep keyboard focus
            header_row = next((r for r in self.listbox.get_children()
                               if getattr(r, "kind", None) == "group_header" and getattr(r, "group_color", None) == new_color), None)
            if header_row:
                self.listbox.select_row(header_row)

            pop.popdown()

        def on_key(_w, event):
            key_name = (Gdk.keyval_name(event.keyval) or "").lower()
            if key_name == "escape":
                pop.popdown()
                return True
            if key_name in ("return", "kp_enter"):
                apply()
                return True
            return False

        ok.connect("clicked", apply)
        entry.connect("key-press-event", on_key)
        ok.connect("key-press-event", on_key)
        pop.popup()
        entry.grab_focus()

    def _recolor_group(self, color, new_color):
        """Give every tab of a group a new colour; its name and fold go along."""
        for r in self._session_rows():
            if getattr(r, "group_color", None) == color:
                r.group_color = new_color
                self._apply_group(r, new_color)
        if color in self._group_names:
            self._group_names[new_color] = self._group_names.pop(color)
        if color in self._collapsed_groups:
            self._collapsed_groups.discard(color)
            self._collapsed_groups.add(new_color)
            self._save_collapsed_groups()
        self._save_sessions()

    def _ungroup(self, color):
        for r in self._session_rows():
            if r.group_color == color:
                self._apply_group(r, None)
        self._group_names.pop(color, None)
        self._save_group_names()
        if color in self._collapsed_groups:
            self._collapsed_groups.discard(color)
            self._save_collapsed_groups()
        self._relayout()
        self._save_sessions()

    def _on_child_exited(self, _term, status, row):
        # VTE child gone (detach / session ended). Do NOT kill the named
        # tmux session here — leave it so the user sees "exited" and can
        # decide; intentional single-tab close (_close_session) kills it.
        # keep the tab and its scrollback; only the x really closes it
        if getattr(row, "_respawn", None):
            self._ai_respawn(row)          # an account switch: start the new one
            return
        if getattr(row, "_asleep", False):
            self._ai_mark_asleep(row)      # put to sleep for memory: it comes back
            if getattr(row, "_wake_on_exit", False) is True:
                row._wake_on_exit = False  # a chat line came while it went
                self._ai_wake(row)
            self._save_sessions_soon()
            return
        row.dead = True
        # Gone at once (its folder or program missing after a restore, a
        # serial device unplugged): it never ran, so keep it in sessions.json
        # to try again next start. Only the x drops it.
        # A new tab that ends at once (a quick command, an "exit") is not
        # this: it would run again at every start.
        row._died_young = (getattr(row, "_restored", False) and status != 0
                           and time.monotonic() - getattr(row, "_spawned_at", 0) < 5)
        row.get_style_context().add_class("dead")
        row.dot.hide()
        row.subtitle.set_text("exited")
        row.subtitle.set_no_show_all(False)
        row.subtitle.show()
        if _is_ai_icon(getattr(row, "icon_name", None)):
            self._set_agent_status(row, "exited")
        # Drop from sessions.json so a restart does not respawn this argv
        self._save_sessions_soon()

    def _on_activity(self, _term, row):
        # Only AI tabs show status chrome; no orange activity dots on
        # serial / shell / command / tmux / connect.
        if _is_ai_icon(getattr(row, "icon_name", None)):
            # PTY timestamp only — does NOT enter working by itself (user
            # keystrokes also fire contents-changed on VTE).
            ep = getattr(row, "_agent_episode", None)
            if ep is not None:
                ep.last_pty = time.time()
            else:
                row._agent_last_pty_activity = time.time()
            # PTY alone does not arm sticky ✔ (that was pause→check spam).
            # Ready requires a real working/blocked episode in display_step.
            self._schedule_agent_status(row)
        self._refresh_term_cwd(row)

    def _on_ai_term_title_changed(self, term, row):
        """OSC 0/2 window title — herdr osc_title region (e.g. braille spinner)."""
        try:
            row._agent_window_title = term.get_window_title() or ""
        except Exception:
            row._agent_window_title = ""
        if _is_ai_icon(getattr(row, "icon_name", None)):
            self._schedule_agent_status(row)

    # --- AI agent status --------------------------------------------------
    # Pure logic lives in agent_status.py (evidence → raw → display FSM).
    # Wording: tabit_chrome.toml + agent-detection/*.toml
    # Tests: tests/test_agent_status.py + tests/fixtures/agent_status/
    _AGENT_DEBOUNCE_MS = 400
    _AGENT_POLL_SEC = 3
    _AGENT_TAIL_LINES = 40
    _AGENT_READY_STABLE_S = 1.0      # stable idle before sticky ✔
    _agent_status_module = None      # lazy-loaded agent_status

    def _poll_ai_agent_statuses(self):
        """Periodic backup; contents-changed already schedules updates."""
        if getattr(self, "_agent_status_busy", False):
            return True
        self._agent_status_busy = True
        try:
            for r in self._session_rows():
                if (_is_ai_icon(getattr(r, "icon_name", None))
                        and not getattr(r, "dead", False)
                        and getattr(r, "term", None) is not None):
                    try:
                        self._update_agent_status(r)
                    except Exception as e:
                        # one bad tab must not end this timer for every tab
                        print(f"[tabit] AI status: {e!r}", file=sys.stderr)
        finally:
            self._agent_status_busy = False
        return True  # keep timer

    # How often AI tabs are checked for the session their agent is in.
    # Not the 3s status poll: this walks /proc, and a session id changes
    # once per session, not once per screen.
    _AI_HUNT_SEC = 15

    @staticmethod
    def _proc_children():
        """ppid -> [pid] for every process that can be seen."""
        kids = {}
        for name in os.listdir("/proc"):
            if not name.isdigit():
                continue
            try:
                with open("/proc/%s/stat" % name) as f:
                    stat = f.read()
                # comm may hold spaces and ")"; ppid follows the last ")"
                ppid = int(stat.rsplit(")", 1)[1].split()[1])
            except (OSError, IndexError, ValueError):
                continue
            kids.setdefault(ppid, []).append(int(name))
        return kids

    @staticmethod
    def _proc_open_files(root, kids):
        """Every file held open by `root` and the processes under it."""
        out, todo, seen = [], [root], set()
        while todo:
            pid = todo.pop()
            if pid in seen:
                continue
            seen.add(pid)
            todo.extend(kids.get(pid, ()))
            fd_dir = "/proc/%d/fd" % pid
            try:
                names = os.listdir(fd_dir)
            except OSError:
                continue
            for n in names:
                try:
                    out.append(os.readlink(os.path.join(fd_dir, n)))
                except OSError:
                    pass
        return out

    def _ai_hunt_jobs(self):
        """(row, cli, tmux name, pid) for each tab worth looking at."""
        jobs = []
        for r in self._session_rows():
            if (not _is_ai_icon(getattr(r, "icon_name", None))
                    or getattr(r, "dead", False)
                    or getattr(r, "term", None) is None):
                continue
            got = self._ai_cli_path_of(getattr(r, "argv", None))
            if got is None or os.path.basename(
                    got[0].rstrip("/")) not in AI_SESSION_FILES:
                continue
            inner, sess = self._ai_tmux_unwrap(r.argv)
            if (self._ai_argv_plain(inner) == inner
                    and not getattr(r, "ai_hunt", False)):
                continue  # set to start fresh after a restart; leave it
            jobs.append((r, got[0], sess, getattr(r, "pid", None)))
        return jobs

    def _ai_hunt_wanted(self, r, argv):
        """Whether a scan result for `r`, taken while its command was
        `argv`, may still be written. A box changed during the scan (Resume
        turned off, tmux, the CLI) makes the result about another tab."""
        return (getattr(r, "argv", None) == argv
                and not getattr(r, "dead", False)
                and any(j[0] is r for j in self._ai_hunt_jobs()))

    @classmethod
    def _ai_hunt_scan(cls, jobs):
        """{row: session id} for the jobs whose agent holds one open.

        No GTK in here: it runs off the main loop, because tmux can take
        its time answering and the window must not wait for it.
        """
        panes = {}
        if any(sess for _r, _c, sess, _p in jobs):
            fmt = ["list-panes", "-a", "-F", "#{session_name} #{pane_pid}"]
            for line in (_tmux_lines([*TMUX_AI_SOCKET, *fmt], 3)
                         + _tmux_lines([*TMUX_OLD_SOCKET, *fmt], 3)):
                name, _sp, pid = line.rpartition(" ")
                if pid.isdigit():
                    panes.setdefault(name, int(pid))
        kids = cls._proc_children()
        found = {}
        for r, cli, sess, pid in jobs:
            root = panes.get(sess) if sess else pid
            if not root:
                continue
            sid = cls._ai_session_id_from_links(
                cli, cls._proc_open_files(root, kids))
            if sid:  # none yet: no message, so no session file yet
                found[r] = sid
        return found

    def _ai_hunt_apply(self, found, seen):
        """Write what a scan found. `seen` is each row's argv at the time
        the scan was set up."""
        changed = False
        for r, sid in found.items():
            if not self._ai_hunt_wanted(r, seen.get(r)):
                continue
            new = self._ai_argv_with_session(r.argv, sid)
            if new != r.argv:
                r.argv = new
                changed = True
        if changed:
            self._save_sessions_soon()

    def _ai_hunt_session_ids(self):
        """Store the session each codex / agy tab is really in.

        These CLIs pick their own id, so a tab can only resume its own
        session after a restart if tabit reads the id off the running
        agent. Kept up after the first hit: a new session inside the
        agent (/new) should be the one that comes back.
        """
        if getattr(self, "_ai_hunting", False):
            return True
        jobs = self._ai_hunt_jobs()
        # Codex's notify names the session after each turn. Only fall back to
        # /proc scanning when notify has no session yet (e.g. legacy_notify hit
        # E2BIG on a large turn); _ai_session_id_from_links refuses multiple ids
        # so an older shared daemon is never misattributed.
        named = {}
        for j in [j for j in jobs if os.path.basename(j[1].rstrip("/")) == "codex"]:
            tx = self._codex_rollout(self._codex_notified(j[0]))
            sid = (re.findall(_UUID_RE, os.path.basename(tx)) or [None])[-1]
            if sid:
                jobs.remove(j)
                named[j[0]] = sid
        if named:
            self._ai_hunt_apply(named, {r: r.argv for r in named})
        if not jobs:
            return True
        self._ai_hunting = True
        seen = {j[0]: j[0].argv for j in jobs}

        def work():
            try:
                found = self._ai_hunt_scan(jobs)
            except Exception:
                found = {}

            def done():
                self._ai_hunting = False
                self._ai_hunt_apply(found, seen)
                return False

            GLib.idle_add(done)

        threading.Thread(target=work, daemon=True).start()
        return True

    def _refresh_ai_status_widgets(self):
        """After show_all/relayout: re-apply which status widget is visible."""
        for r in self._session_rows():
            if not _is_ai_icon(getattr(r, "icon_name", None)):
                continue
            st = getattr(r, "agent_status", None)
            if not st:
                img = getattr(r, "agent_status_lbl", None)
                glyph = getattr(r, "agent_status_glyph", None)
                if img is not None:
                    img.set_no_show_all(True)
                    img.hide()
                if glyph is not None:
                    glyph.set_no_show_all(True)
                    glyph.hide()
                continue
            # Cleared first so the widgets are rebuilt from scratch.
            # Not a change of status, though, and it must not read as
            # one: notifying here re-armed a popup the user had already
            # dismissed, every time the sidebar was laid out again.
            r.agent_status = None
            self._set_agent_status(r, st, notify=False)
        self._schedule_ai_summary_refresh()

    # --- AI attention summaries (viewport peeks + collapsed headers) -------
    # Fixed slot order (severity → quieter). working/idle use themed media
    # icons (same as tab rows) — never emoji ⏸/▶ which draw yellow/blue buttons.
    _AI_ATTENTION_ORDER = ("blocked", "ready", "background", "working", "idle")
    _AI_AGG_GLYPHS = {
        "blocked": "?",
        "ready": "✓",  # U+2713 text check, not emoji
        "background": "↻",  # U+21BB
    }
    _AI_AGG_MEDIA = {
        "working": ("media-playback-start-symbolic", "media-playback-start"),
        "idle": ("media-playback-pause-symbolic", "media-playback-pause"),
    }
    _AI_AGG_TIPS = {
        "blocked": "Needs input",
        "ready": "Done — review",
        "background": "Replied — background work still running",
        "working": "Working",
        "idle": "Idle",
    }

    def _ai_agg_slot_widgets(self, st, for_click=None):
        """Build one aggregate slot: (icon|glyph) + count.

        Returns (container, pack). container is EventBox when for_click is set
        (peek bars), otherwise the inner Box (header — not clickable).
        pack: glyph, img, count for _ai_agg_set_slot.
        """
        inner = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=0)
        inner.set_can_focus(False)
        glyph = Gtk.Label(label="")
        glyph.set_xalign(0.5)
        glyph.get_style_context().add_class("agent-status-glyph")
        glyph.get_style_context().add_class("ai-peek-slot")
        glyph.get_style_context().add_class(self._AGENT_CSS.get(st, st))
        glyph.set_no_show_all(True)
        glyph.hide()
        img = Gtk.Image()
        img.set_pixel_size(14)
        img.get_style_context().add_class("agent-status")
        img.get_style_context().add_class(self._AGENT_CSS.get(st, st))
        img.set_no_show_all(True)
        img.hide()
        count = Gtk.Label(label="")
        count.set_xalign(0)
        count.get_style_context().add_class("agent-status-glyph")
        count.get_style_context().add_class("ai-peek-slot")
        count.get_style_context().add_class(self._AGENT_CSS.get(st, st))
        count.set_no_show_all(True)
        count.hide()
        inner.pack_start(img, False, False, 0)
        inner.pack_start(glyph, False, False, 0)
        inner.pack_start(count, False, False, 0)
        pack = {"glyph": glyph, "img": img, "count": count, "inner": inner}
        if for_click is None:
            inner.set_no_show_all(True)
            inner.hide()
            return inner, pack
        hit = Gtk.EventBox()
        hit.set_can_focus(False)
        hit.set_visible_window(False)
        hit.add(inner)
        edge, status = for_click
        hit.connect(
            "button-press-event", self._on_ai_peek_click, edge, status)
        hit.set_no_show_all(True)
        hit.hide()
        return hit, pack

    def _ai_agg_set_slot(self, pack, st, n, tip):
        """Show/hide one aggregate slot for status st with count n."""
        glyph = pack["glyph"]
        img = pack["img"]
        count = pack["count"]
        inner = pack.get("inner")
        if n <= 0:
            glyph.hide()
            img.hide()
            count.hide()
            if inner is not None:
                inner.set_no_show_all(True)
                inner.hide()
            return False
        if st in self._AI_AGG_MEDIA:
            icon = self._agent_status_icon_name(st)
            img.set_from_icon_name(icon, Gtk.IconSize.MENU)
            img.set_pixel_size(14)
            img.set_tooltip_text(tip)
            img.set_no_show_all(False)
            img.show()
            glyph.set_no_show_all(True)
            glyph.hide()
        else:
            g = self._AI_AGG_GLYPHS.get(st, "?")
            glyph.set_markup(
                f'<span font_weight="ultrabold">'
                f'{GLib.markup_escape_text(g)}</span>')
            glyph.set_tooltip_text(tip)
            glyph.set_no_show_all(False)
            glyph.show()
            img.set_no_show_all(True)
            img.hide()
        count.set_markup(
            f'<span font_weight="ultrabold">'
            f'{GLib.markup_escape_text(str(n))}</span>')
        count.set_tooltip_text(tip)
        count.set_no_show_all(False)
        count.show()
        if inner is not None:
            inner.set_no_show_all(False)
            inner.show()
        return True

    def _make_ai_peek_bar(self, edge):
        """Right-aligned overlay: ▲ ?2 ✓1 ▶3 ⏸1  (media icons for play/pause)."""
        box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
        box.get_style_context().add_class("ai-peek")
        box.get_style_context().add_class(
            "ai-peek-top" if edge == "top" else "ai-peek-bottom")
        box.set_can_focus(False)
        # Same side as per-tab agent status (right edge of sidebar list)
        box.set_halign(Gtk.Align.END)
        box.set_valign(
            Gtk.Align.START if edge == "top" else Gtk.Align.END)
        box.set_hexpand(False)
        box.set_vexpand(False)
        box.set_no_show_all(True)
        box.hide()
        arrow = Gtk.Label(label="▲" if edge == "top" else "▼")
        arrow.get_style_context().add_class("ai-peek-arrow")
        arrow.set_can_focus(False)
        box.pack_start(arrow, False, False, 0)
        slots = {}
        for st in self._AI_ATTENTION_ORDER:
            hit, pack = self._ai_agg_slot_widgets(st, for_click=(edge, st))
            box.pack_start(hit, False, False, 0)
            slots[st] = (hit, pack)
        box._peek_edge = edge
        box._peek_slots = slots
        return box

    def _make_ai_status_bar(self):
        """Foot of the sidebar: every AI tab by status, plus a clock.

        The peek bars only count tabs scrolled out of view; this one counts
        them all, so a full list never hides an agent waiting on you.
        """
        bar = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
        bar.get_style_context().add_class("ai-statusbar")
        bar.set_can_focus(False)
        slots_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
        slots_box.get_style_context().add_class("ai-peek")  # status colors
        slots_box.set_can_focus(False)
        slots_box.set_no_show_all(True)
        slots_box.hide()
        slots = {}
        for st in self._AI_ATTENTION_ORDER:
            hit, pack = self._ai_agg_slot_widgets(st, for_click=("bar", st))
            slots_box.pack_start(hit, False, False, 0)
            slots[st] = (hit, pack)
        slots_box._peek_slots = slots
        bar.pack_start(slots_box, False, False, 0)
        clock = Gtk.Label(label="")
        clock.get_style_context().add_class("ai-statusbar-clock")
        clock.set_xalign(1.0)
        bar.pack_end(clock, True, True, 0)
        bar._slots_box = slots_box
        bar._clock = clock
        clock.set_text(time.strftime("%H:%M"))  # self.ai_status_bar is not set yet
        # 30s, not 1s: the label has no seconds, so a minute-ish tick is all
        # the accuracy it can show.
        GLib.timeout_add_seconds(30, self._tick_sidebar_clock)
        return bar

    def _tick_sidebar_clock(self):
        bar = getattr(self, "ai_status_bar", None)
        if bar is not None:
            bar._clock.set_text(time.strftime("%H:%M"))
        return True

    def _schedule_ai_summary_refresh(self, from_scroll=False):
        """Coalesce: idle for layout/status; short debounce for scroll."""
        src = getattr(self, "_ai_summary_src", None)
        if src is not None:
            GLib.source_remove(src)
            self._ai_summary_src = None

        def fire():
            self._ai_summary_src = None
            try:
                self._refresh_ai_summaries()
            except Exception:
                pass
            return False

        if from_scroll:
            self._ai_summary_src = GLib.timeout_add(100, fire)
        else:
            self._ai_summary_src = GLib.idle_add(fire)

    def _ai_viewport_band(self, row):
        """Classify row vs sidebar scroll: above | visible | below | hidden."""
        if row is None or row.get_parent() is None:
            return "hidden"
        try:
            if not row.get_visible() or not row.get_mapped():
                return "hidden"
        except Exception:
            return "hidden"
        adj = self.sidebar_scroll.get_vadjustment()
        if adj is None:
            return "visible"
        try:
            alloc = row.get_allocation()
        except Exception:
            return "hidden"
        if alloc.height <= 1:
            return "hidden"
        mid = alloc.y + alloc.height / 2.0
        value = float(adj.get_value())
        page = float(adj.get_page_size())
        if page <= 1:
            return "visible"
        if mid < value:
            return "above"
        if mid > value + page:
            return "below"
        return "visible"

    def _ai_empty_buckets(self):
        return {st: [] for st in self._AI_ATTENTION_ORDER}

    def _refresh_ai_summaries(self):
        """One pass → top peek, bottom peek, collapsed header clusters."""
        if not getattr(self, "ai_peek_top", None):
            return
        above = self._ai_empty_buckets()
        below = self._ai_empty_buckets()
        overall = self._ai_empty_buckets()  # every AI tab, for the status bar
        by_group = {}  # color -> status -> [rows]

        for r in self._session_rows():
            if not _is_ai_icon(getattr(r, "icon_name", None)):
                continue
            st = getattr(r, "agent_status", None)
            if st not in self._AI_ATTENTION_ORDER:
                continue
            overall[st].append(r)
            g = getattr(r, "group_color", None)
            if g and g in self._collapsed_groups:
                by_group.setdefault(g, self._ai_empty_buckets())
                by_group[g][st].append(r)
                continue
            band = self._ai_viewport_band(r)
            if band == "above":
                above[st].append(r)
            elif band == "below":
                below[st].append(r)

        # Collapsed header scrolled away → roll group into that edge peek
        for color, buckets in by_group.items():
            hdr = self._group_header_row(color)
            if hdr is None:
                continue
            band = self._ai_viewport_band(hdr)
            if band == "above":
                for st, rows in buckets.items():
                    above[st].extend(rows)
            elif band == "below":
                for st, rows in buckets.items():
                    below[st].extend(rows)

        self._ai_peek_targets = {"above": above, "below": below,
                                 "bar": overall}
        self._fill_ai_peek_bar(self.ai_peek_top, above, "above")
        self._fill_ai_peek_bar(self.ai_peek_bottom, below, "below")
        bar = getattr(self, "ai_status_bar", None)
        if bar is not None:
            self._fill_ai_peek_bar(bar._slots_box, overall, "bar")
        self._fill_group_header_ai_summaries(by_group)

    def _fill_ai_peek_bar(self, bar, buckets, direction):
        if bar is None:
            return
        slots = getattr(bar, "_peek_slots", None) or {}
        any_shown = False
        tip_parts = []
        for st in self._AI_ATTENTION_ORDER:
            entry = slots.get(st)
            if not entry:
                continue
            hit, pack = entry
            rows = buckets.get(st) or []
            n = len(rows)
            if n <= 0:
                hit.set_no_show_all(True)
                hit.hide()
                self._ai_agg_set_slot(pack, st, 0, "")
                continue
            names = []
            for r in rows[:12]:
                names.append(
                    getattr(r, "title_text", None)
                    or getattr(r, "session_label", None)
                    or "?")
            more = f" (+{n - 12} more)" if n > 12 else ""
            tip = (
                f"{self._AI_AGG_TIPS.get(st, st)} ({n}): "
                + ", ".join(names) + more
                + "\nClick to jump (repeat to cycle)"
            )
            self._ai_agg_set_slot(pack, st, n, tip)
            hit.set_tooltip_text(tip)
            hit.set_no_show_all(False)
            hit.show_all()
            # ensure only the active face (img vs glyph) stays visible
            self._ai_agg_set_slot(pack, st, n, tip)
            any_shown = True
            if st in self._AI_AGG_MEDIA:
                tip_parts.append(f"{st[0]}{n}")
            else:
                tip_parts.append(f"{self._AI_AGG_GLYPHS.get(st, '?')}{n}")
        if any_shown:
            bar.set_tooltip_text(
                ("Above view: " if direction == "above" else "Below view: ")
                + "  ".join(tip_parts))
            bar.set_no_show_all(False)
            bar.show_all()
            for st in self._AI_ATTENTION_ORDER:
                entry = slots.get(st)
                if not entry:
                    continue
                hit, pack = entry
                rows = buckets.get(st) or []
                if not rows:
                    hit.hide()
                    self._ai_agg_set_slot(pack, st, 0, "")
                else:
                    self._ai_agg_set_slot(pack, st, len(rows), hit.get_tooltip_text() or "")
        else:
            bar.set_no_show_all(True)
            bar.hide()

    def _fill_group_header_ai_summaries(self, by_group):
        for header in self.listbox.get_children():
            if getattr(header, "kind", None) != "group_header":
                continue
            box = getattr(header, "ai_summary_box", None)
            slots = getattr(header, "ai_summary_slots", None)
            if box is None or not slots:
                continue
            color = getattr(header, "group_color", None)
            collapsed = color in self._collapsed_groups
            buckets = by_group.get(color) if collapsed else None
            if not collapsed or not buckets:
                box.set_no_show_all(True)
                box.hide()
                continue
            any_shown = False
            tip_bits = []
            for st in self._AI_ATTENTION_ORDER:
                pack = slots.get(st)
                rows = buckets.get(st) or []
                n = len(rows)
                if pack is None:
                    continue
                if n <= 0:
                    self._ai_agg_set_slot(pack, st, 0, "")
                    continue
                names = [
                    getattr(r, "title_text", None)
                    or getattr(r, "session_label", None)
                    or "?"
                    for r in rows[:8]
                ]
                tip = f"{self._AI_AGG_TIPS.get(st, st)}: " + ", ".join(names)
                self._ai_agg_set_slot(pack, st, n, tip)
                any_shown = True
                tip_bits.append(
                    f"{self._AI_AGG_TIPS.get(st, st)}×{n}: "
                    + ", ".join(names[:4]))
            if any_shown:
                box.set_tooltip_text(" · ".join(tip_bits))
                box.set_no_show_all(False)
                box.show_all()
                for st in self._AI_ATTENTION_ORDER:
                    pack = slots.get(st)
                    rows = buckets.get(st) or []
                    if pack is None:
                        continue
                    if not rows:
                        self._ai_agg_set_slot(pack, st, 0, "")
                    else:
                        self._ai_agg_set_slot(
                            pack, st, len(rows),
                            f"{self._AI_AGG_TIPS.get(st, st)}")
            else:
                box.set_no_show_all(True)
                box.hide()

    def _on_ai_peek_click(self, _widget, event, edge, status):
        """Jump to next off-screen AI tab of this status in that direction."""
        if getattr(event, "button", 1) != 1:
            return False
        # "top"/"bottom" are the overlay peeks; any other edge (the docked
        # status bar) names its own bucket in _ai_peek_targets.
        direction = {"top": "above", "bottom": "below"}.get(edge, edge)
        buckets = (getattr(self, "_ai_peek_targets", None) or {}).get(
            direction) or {}
        rows = list(buckets.get(status) or [])
        if not rows:
            return True
        key = (direction, status)
        cycle = getattr(self, "_ai_peek_cycle", None)
        if cycle is None:
            self._ai_peek_cycle = {}
            cycle = self._ai_peek_cycle
        idx = (cycle.get(key, -1) + 1) % len(rows)
        cycle[key] = idx
        row = rows[idx]
        if row is None or row.get_parent() is None:
            return True
        # Selecting expands collapsed groups and scrolls (see _on_row_selected)
        self.listbox.select_row(row)
        GLib.timeout_add(50, self._scroll_to_row, row)
        return True

    def _schedule_agent_status(self, row):
        src = getattr(row, "_agent_status_src", None)
        if src is not None:
            GLib.source_remove(src)
            row._agent_status_src = None

        def fire():
            row._agent_status_src = None
            self._update_agent_status(row)
            return False

        row._agent_status_src = GLib.timeout_add(self._AGENT_DEBOUNCE_MS, fire)

    def _term_tail_text(self, term, max_lines=40):
        """Recent VTE text only — never dump full scrollback (freezes UI).

        Must include rows *below* the cursor: Claude multi-select puts the
        highlight on an option while "Enter to select / Esc to cancel" sits
        on the footer under the cursor. Ending the range at crow alone made
        that chrome invisible → false idle (pause) instead of blocked (?).
        """
        if term is None:
            return ""
        text = None
        try:
            _col, crow = term.get_cursor_position()
            crow = int(crow)
            # Visible height: footer chrome is often 1–3 rows under the list
            # cursor; take a full screen below when available.
            try:
                vis = max(1, int(term.get_row_count()))
            except Exception:
                vis = 24
            below = max(vis, 16)
            start_row = max(0, crow - max_lines + 1)
            end_row = crow + below
            # Passing -1 as end_col is unsafe with some VTE versions: it can
            # wrap during size calculation and trigger a multi-GiB allocation.
            try:
                end_col = max(0, int(term.get_column_count()) - 1)
            except Exception:
                end_col = 500
            text = _vte_text_range(term, start_row, 0, end_row, end_col)
        except Exception:
            text = None
        if not text:
            # Bounded fallback: still never feed 10k lines into the matcher
            try:
                text, _attrs = term.get_text(None)
            except (TypeError, GLib.Error, Exception):
                try:
                    text, _attrs = term.get_text(lambda *_a: False)
                except Exception:
                    return ""
            if text and len(text) > 6000:
                text = text[-6000:]
        if not text:
            return ""
        lines = text.splitlines()
        while lines and not lines[-1].strip():
            lines.pop()
        return "\n".join(lines[-max_lines:])

    # Map argv / CLI names → herdr agent-detection ids
    _HERDR_AGENT_ALIASES = (
        ("claude", "claude"),
        ("codex", "codex"),
        ("grok", "grok"),
        ("cursor-agent", "cursor"),
        ("cursor", "cursor"),
        ("gemini", "gemini"),
        ("opencode", "opencode"),
        ("open-code", "opencode"),
        ("agy", "agy"),
        ("copilot", "copilot"),
        ("devin", "devin"),
        ("hermes", "hermes"),
        ("amp", "amp"),
        ("kimi", "kimi"),
        ("kilo", "kilo"),
        ("droid", "droid"),
        ("cline", "cline"),
        ("pi ", "pi"),
        ("/pi", "pi"),
    )

    @staticmethod
    def _agent_detect_roots():
        """Dirs that may hold agent_detect / agent_status / manifests / vendor."""
        return [
            os.path.expanduser("~/.local/share/tabit"),
            os.path.dirname(os.path.abspath(__file__)),
            os.path.expanduser("~/tabit"),
        ]

    def _agent_status_mod(self):
        """Lazy-import agent_status (pure detection + display FSM)."""
        mod = getattr(Tabit, "_agent_status_module", None)
        if mod is not None and mod is not False:
            return mod
        if mod is False:
            return None
        for d in self._agent_detect_roots():
            if os.path.isfile(os.path.join(d, "agent_status.py")):
                if d not in sys.path:
                    sys.path.insert(0, d)
                break
        try:
            import agent_status as as_
            as_.reload_patterns_from_disk()
            Tabit._agent_status_module = as_
            return as_
        except ImportError:
            Tabit._agent_status_module = False
            return None

    def _deferred_init_agent_store(self):
        """Init after first frame so TOML load does not block window map."""
        self._agent_status_mod()  # warm patterns early
        try:
            self._agent_store = self._init_agent_manifest_store()
        except Exception:
            self._agent_store = None
        # network update off the GTK thread
        if self._agent_store is not None:
            store = self._agent_store

            def work():
                try:
                    store.maybe_update_remote(force=False)
                except Exception:
                    pass

            threading.Thread(target=work, daemon=True).start()
        return False

    def _init_agent_manifest_store(self):
        """Load herdr-compatible TOML manifests (no herdr binary)."""
        for d in self._agent_detect_roots():
            if os.path.isfile(os.path.join(d, "agent_detect.py")):
                if d not in sys.path:
                    sys.path.insert(0, d)
                break
        try:
            import agent_detect as ad
        except ImportError:
            self._agent_detect = None
            return None
        self._agent_detect = ad
        vendored = None
        for d in self._agent_detect_roots():
            cand = os.path.join(d, "agent-detection")
            if os.path.isdir(cand):
                vendored = cand
                break
        cache = os.path.join(CONFIG_DIR, "agent-detection")
        settings = self._load_settings()
        remote = bool(settings.get("agent_manifest_check", True))
        try:
            return ad.ManifestStore(
                vendored_dir=vendored or cache,
                cache_dir=cache,
                check_interval_sec=24 * 3600,
                remote_check=remote,
            )
        except Exception:
            return None

    # agents whose manifest alone says when they ask: the shared blocked
    # chrome is Claude's, and agy 1.5 shows "esc to cancel" while it works
    _OWN_MENU_AGENTS = ("agy",)

    def _ai_agent_kind(self, argv):
        """Best-effort herdr agent id from spawn argv: the AI program's own
        name first, as a folder in the command may hold another name
        (an agy tab in /tmp/claude-1000/... is not Claude)."""
        got = self._ai_cli_path_of(argv)
        name = os.path.basename(got[0].rstrip("/")).lower() if got else ""
        for needle, kind in self._HERDR_AGENT_ALIASES:
            if name and needle in name:
                return kind
        blob = " ".join(str(a) for a in (argv or [])).lower()
        for needle, kind in self._HERDR_AGENT_ALIASES:
            if needle in blob:
                return kind
        return "claude"  # most common for +AI tabs

    def _manifest_evaluate(self, text, argv, osc_title=""):
        """Optional herdr store → (state, rule_id, flags)."""
        store = getattr(self, "_agent_store", None)
        if store is None or not (text or osc_title):
            return None, None, {}
        kind = self._ai_agent_kind(argv)
        try:
            state, matched_rule, _mid, flags = store.evaluate(
                text or "", kind, osc_title=osc_title, osc_progress="")
            return state, matched_rule, flags or {}
        except TypeError:
            try:
                out = store.evaluate(text or "", kind)
                if len(out) >= 2:
                    return out[0], out[1], {}
            except Exception:
                pass
        except Exception:
            pass
        return None, None, {}

    def _detect_agent_status(self, text, argv=None, row=None):
        """Evidence + episode → raw. See agent_status.py invariants."""
        as_ = self._agent_status_mod()
        now = time.time()
        osc_title = ""
        if row is not None:
            osc_title = getattr(row, "_agent_window_title", "") or ""
            if not osc_title:
                term = getattr(row, "term", None)
                if term is not None:
                    try:
                        osc_title = term.get_window_title() or ""
                        row._agent_window_title = osc_title
                    except Exception:
                        pass

        state, matched_rule, flags = self._manifest_evaluate(
            text, argv, osc_title=osc_title)

        if as_ is None:
            # Minimal fallback if agent_status.py missing from install
            if state in ("working", "idle", "blocked", "unknown"):
                return state
            return "unknown"

        ep = None
        if row is not None:
            ep = getattr(row, "_agent_episode", None)
            if ep is None:
                ep = as_.Episode(
                    prev_raw=getattr(row, "_agent_raw_status", None),
                    working_since=float(
                        getattr(row, "_agent_working_since", 0) or 0),
                    last_pty=float(
                        getattr(row, "_agent_last_pty_activity", 0) or 0),
                )
                row._agent_episode = ep

        chrome = self._ai_agent_kind(argv) not in self._OWN_MENU_AGENTS
        ev = as_.gather_evidence(
            text or "",
            osc_title=osc_title,
            manifest_state=state,
            matched_rule=matched_rule,
            flags=flags,
            chrome_blocked=chrome,
        )
        return as_.detect_raw(
            ev, ep or as_.Episode(), now, argv=argv, text=text or "",
            chrome_blocked=chrome,
        )

    @classmethod
    def _agent_hook_key(cls, row):
        """The name a tab's claude hooks write under: its tmux session, or
        the key a plain tab was started with."""
        _inner, session = cls._ai_tmux_unwrap(getattr(row, "argv", None) or [])
        return session or getattr(row, "_agent_key", None)

    # the transcript line claude writes when the user presses Esc or says
    # No to a tool: no hook runs then, so a turn would look busy for good
    _AGENT_INTERRUPTED = b'"text":"[Request interrupted by user'

    @classmethod
    def _agent_hook_bg_meta(cls, key):
        """Parsed <key>.bg dict, or None when absent/invalid."""
        if not key:
            return None
        try:
            with open(os.path.join(AGENT_HOOK_DIR, key + ".bg")) as f:
                p = json.load(f)
            return p if isinstance(p, dict) else None
        except (OSError, ValueError):
            return None

    @classmethod
    def _agent_hook_bg_tasks(cls, row):
        """The tasks claude said still run after its turn, from the
        <key>.bg its Stop hook keeps, less those that have ended; None
        when there is no such file (a claude started before that hook)."""
        p = cls._agent_hook_bg_meta(cls._agent_hook_key(row))
        if p is None:
            return None
        return _bg_tasks_alive(p.get("background_tasks"), p.get("session_id"))

    @classmethod
    def _agent_hook_bg_items(cls, row):
        """All live background tasks and listening servers for `row`."""
        p = cls._agent_hook_bg_meta(cls._agent_hook_key(row))
        if p is None:
            return []
        return _bg_task_items(p.get("background_tasks"), p.get("session_id"))

    @classmethod
    def _agent_hook_bg_stop(cls, key, task_id, tmux_sess=None, can_ui=True):
        """Stop one background shell task belonging to tab hook `key`."""
        p = cls._agent_hook_bg_meta(key)
        if p is None:
            return 404, {"error": "no background task record for this tab"}
        tasks = p.get("background_tasks") if isinstance(p.get("background_tasks"), list) else []
        hit = next((t for t in tasks if isinstance(t, dict) and str(t.get("id") or "") == task_id), None)
        if hit is None:
            return 404, {"error": "background task not found"}
        if hit.get("type") != "shell":
            return 400, {"error": "only background shell tasks can be stopped"}
        session = p.get("session_id")
        desc = (hit.get("description") or hit.get("command") or "").strip()
        if can_ui and tmux_sess and session and "/" not in session and _BG_TASK_ID_RE.match(task_id or ""):
            out_hit = glob.glob(f"/tmp/claude-{os.getuid()}/*/{session}/tasks/{task_id}.output")
            if out_hit and _stop_claude_bg_via_ui(tmux_sess, hit, out_hit[0]):
                body = {"ok": True, "method": "ui"}
                return 200, (dict(body, task=desc) if desc else body)
        code, body = _stop_bg_task(session, task_id)
        if code == 200 and desc and isinstance(body, dict):
            body = dict(body, task=desc)
        return code, body

    @classmethod
    def _agent_hook_bg(cls, row):
        """What still runs after claude's turn, one line each ("shell: …")."""
        return _bg_task_lines(cls._agent_hook_bg_tasks(row))

    @classmethod
    def _agent_hook_raw(cls, row):
        """working / blocked / idle / background (done, work still
        running) from the tab's hooks, or None when it has none
        (another CLI, a tab built before the hooks)."""
        key = cls._agent_hook_key(row)
        if not key:
            return None
        path = os.path.join(AGENT_HOOK_DIR, key)
        try:
            mtime = os.stat(path).st_mtime
            with open(path) as f:
                state, tx, size, back = (f.read().split("\n") + [""] * 4)[:4]
        except OSError:
            return None
        if state not in ("working", "blocked", "idle", "background"):
            return None
        row._agent_hook_mtime = mtime
        # where a sub-agent's question goes back to; empty for the main one
        row._agent_hook_back = back
        # the session the hooks speak for: claude changes it on /clear,
        # /resume and a plan's "clear context"
        row._agent_hook_tx = tx
        if state == "background" and cls._agent_hook_bg_tasks(row) == []:
            return "idle"       # all it left running has ended
        if state == "idle" or not tx:
            return state
        # Esc or No since this event: read only what the transcript gained
        # since the hook ran (an older interrupt further up must not count),
        # and only what was not read on an earlier look
        mark = cls._AGENT_INTERRUPTED
        seen = getattr(row, "_agent_hook_scan", None)
        if seen is None or seen[0] != mtime:
            seen = (mtime, int(size) if size.isdigit() else 0, False, True)
        if not seen[2]:
            # after the first look, back up so a line cut in two still counts
            start = seen[1] if seen[3] else max(0, seen[1] - len(mark) + 1)
            try:
                with open(tx, "rb") as f:
                    f.seek(start)
                    data = f.read(8 << 20)
                seen = (mtime, start + len(data), mark in data, False)
            except OSError:
                pass
        row._agent_hook_scan = seen
        return "idle" if seen[2] else state

    # Esc or Ctrl+C runs no hook. After one pressed in tabit, the turn is
    # over once claude's busy line has been gone this long
    _AGENT_HOOK_QUIET_S = 3.0

    @classmethod
    def _agent_hook_scrolled(cls, row):
        """True while a tmux tab is scrolled up (copy mode). It shows old
        lines that do not move, and keys go to tmux, so nobody can stop
        claude then. Asked of tmux: the VTE of a tmux tab cannot tell."""
        session = cls._ai_tmux_unwrap(getattr(row, "argv", None) or [])[1]
        if session is None:
            return False
        try:
            out = subprocess.run(
                ["tmux", *_tmux_sock(session), "display-message", "-p",
                 "-t", _tmux_exact(session), "#{pane_in_mode}"],
                capture_output=True, text=True, timeout=1).stdout
        except (OSError, subprocess.SubprocessError):
            return False
        return out.strip() == "1"

    @classmethod
    def _tmux_unscroll(cls, row):
        """Bring a scrolled-up tmux tab back to the bottom before typing
        into it from afar. In copy mode tmux takes keys as its own
        commands, so the text never reaches the program."""
        if not cls._agent_hook_scrolled(row):
            return
        session = cls._ai_tmux_unwrap(row.argv)[1]
        try:
            subprocess.run(["tmux", *_tmux_sock(session), "send-keys", "-X",
                            "-t", _tmux_exact(session), "cancel"],
                           capture_output=True, timeout=1)
        except (OSError, subprocess.SubprocessError):
            pass

    def _agent_hook_screen_says(self, row, what, seen):
        """seen, the screen's word on a sub-agent's question, unless the
        tab is scrolled up and shows old lines. tmux is asked once per hook
        event: a denied question leaves the state blocked until the next
        one, and this runs on every look."""
        if not seen:
            return False
        mtime = getattr(row, "_agent_hook_mtime", 0)
        if getattr(row, "_agent_hook_seen", None) == (what, mtime):
            return True
        if self._agent_hook_scrolled(row):
            return False
        row._agent_hook_seen = (what, mtime)
        return True

    def _agent_note_interrupt(self, row):
        """Esc or Ctrl+C went to this tab. Not when a tmux tab is scrolled
        up: the key then goes to tmux, not to claude."""
        if self._agent_hook_key(row) and not self._agent_hook_scrolled(row):
            row._agent_esc_at = time.time()

    def _on_ai_term_key(self, _term, event, row):
        if not event.is_modifier:
            row._tg_box_back = None # typed here: the box is the user's now (_tg_paste)
        ctrl = event.state & Gdk.ModifierType.CONTROL_MASK
        shift = event.state & Gdk.ModifierType.SHIFT_MASK
        if event.state & Gdk.ModifierType.MOD1_MASK:
            return False        # Alt+Esc, Alt+Ctrl+C: not an interrupt
        # Ctrl+Shift+C is copy and never reaches claude; C as well as c
        # for Caps Lock, and the key's first layout for a Cyrillic or
        # other non-Latin one
        if event.keyval == Gdk.KEY_Escape or (
                ctrl and not shift
                and self._key_in_first_layout(event) in (Gdk.KEY_c, Gdk.KEY_C)):
            self._agent_note_interrupt(row)
        return False

    @staticmethod
    def _key_in_first_layout(event):
        """The keyval of this key in the first keyboard layout."""
        try:
            ok, keyval, _g, _l, _c = Gdk.Keymap.get_default().translate_keyboard_state(
                event.hardware_keycode, Gdk.ModifierType(0), 0)
            if ok:
                return keyval
        except (AttributeError, TypeError):
            pass
        return event.keyval

    # A turn stopped before claude answered runs no hook either, and tabit
    # may not have seen the key: it was pressed before tabit restarted, or
    # the stop came from claude. No busy line and a screen that has not
    # changed for this long is no turn.
    _AGENT_HOOK_STALE_S = 30.0

    def _agent_hook_still_busy(self, row, text, now):
        """Only a hook ends a turn, and a reply streaming in shows no busy
        line, so a short quiet alone is not the end. Esc or Ctrl+C runs
        no hook: after one pressed here since the last event, the turn is
        over once the busy line has been gone for a few seconds. Typing
        into the prompt claude put back does not count; a busy line does,
        since then the key did not stop it. Without a key, the turn is over
        when the busy line is gone and the screen has not changed for
        _AGENT_HOOK_STALE_S (not while the tab is scrolled up)."""
        as_ = self._agent_status_mod()
        if as_ is None or as_.bottom_live_busy(text or ""):
            row._agent_hook_busy_at = now
            return True
        if text != getattr(row, "_agent_hook_seen_text", None):
            row._agent_hook_seen_text = text
            row._agent_hook_seen_at = now
        hook_at = getattr(row, "_agent_hook_mtime", 0) or 0
        quiet = now - max(getattr(row, "_agent_hook_seen_at", 0) or 0,
                          getattr(row, "_agent_hook_busy_at", 0) or 0, hook_at)
        if self._agent_hook_screen_says(row, "stale", quiet >= self._AGENT_HOOK_STALE_S):
            return False
        esc = getattr(row, "_agent_esc_at", 0) or 0
        if esc <= hook_at:
            return True
        since = max(esc, getattr(row, "_agent_hook_busy_at", 0) or 0)
        return now - since < self._AGENT_HOOK_QUIET_S

    def _on_agent_hook_changed(self, _mon, f, other, _event):
        names = {x.get_basename() for x in (f, other) if x is not None}
        for row in self._session_rows():
            if (_is_ai_icon(getattr(row, "icon_name", None))
                    and self._agent_hook_key(row) in names):
                self._update_agent_status(row)

    def _update_agent_status(self, row):
        if row is None or row.get_parent() is None:
            return
        if not _is_ai_icon(getattr(row, "icon_name", None)):
            return
        as_ = self._agent_status_mod()
        if getattr(row, "dead", False):
            if as_ is not None:
                disp = getattr(row, "_agent_display", None) or as_.Display()
                row._agent_display = as_.display_step(
                    "exited", disp, selected=False, now=time.time(),
                    dead=True,
                )
                ep = getattr(row, "_agent_episode", None)
                if ep is not None:
                    ep.prev_raw = "exited"
            self._set_agent_status(row, "exited")
            return

        # a tab whose hooks wrote a state; the screen is the fallback
        # for every other tab
        hook_raw = self._agent_hook_raw(row)
        if hook_raw is not None:
            self._ai_follow_session(row)
        term = getattr(row, "term", None)
        # an idle tab's screen is read only when it changed since the hook:
        # claude can ask before a turn starts, and no hook says so
        ep0 = getattr(row, "_agent_episode", None)
        pty = (ep0.last_pty if ep0 is not None
               else getattr(row, "_agent_last_pty_activity", 0.0)) or 0.0
        mtime = getattr(row, "_agent_hook_mtime", 0)
        # Skip VTE read for quiet idle tabs; if PTY activity landed right
        # before the idle hook (e.g. SessionStart racing a startup trust
        # prompt), check the screen once per (mtime, pty) pair.
        idle_quiet = (
            hook_raw == "idle"
            and (pty <= 0
                 or (pty <= mtime
                     and (mtime - pty > 2.0
                          or getattr(row, "_agent_idle_quiet_at", None) == (mtime, pty))))
        )
        text = "" if idle_quiet else self._term_tail_text(
            term, max_lines=self._AGENT_TAIL_LINES)
        now = time.time()
        if hook_raw == "blocked" and as_ is not None and as_.bottom_live_busy(
                text or ""):
            # approved: no hook runs until the tool ends, but the busy line
            # is back (it is not on screen while claude asks)
            hook_raw = "working"
        elif (hook_raw == "blocked" and getattr(row, "_agent_hook_back", "")
                and as_ is not None and self._agent_hook_screen_says(
                    row, "answered", not as_.dialog_open(text))):
            # a sub-agent's question is gone from the screen: approved or
            # denied, and No runs no hook
            hook_raw = row._agent_hook_back
        elif (hook_raw == "background" and as_ is not None
                and self._agent_hook_screen_says(
                    row, "asking", as_.dialog_open(text))):
            # a sub-agent asks; a Stop from an older hooks file did not know
            hook_raw = "blocked"
        if (hook_raw == "idle" and text and as_ is not None):
            if self._agent_hook_screen_says(
                    row, "asking", as_.dialog_open(text)):
                # a menu shown before a turn starts (workspace trust,
                # "resume this long, idle conversation?") runs no hook
                hook_raw = "blocked"
            elif pty <= mtime:
                row._agent_idle_quiet_at = (mtime, pty)
        if (hook_raw == "working" and as_ is not None
                and self._agent_hook_screen_says(
                    row, "asking", as_.dialog_open(text))):
            # claude asks, but another tool of the turn ended after the
            # question and its hook wrote working
            hook_raw = "blocked"
        # Esc ends a Claude turn and runs no hook. Grok reports a cancel
        # on its own, and Esc there does not stop the turn.
        if (hook_raw == "working" and _hook_esc_ends_turn(row)
                and not self._agent_hook_still_busy(row, text, now)):
            hook_raw = "idle"
        # Selected means the user is watching, which a tab in a window
        # behind something else is not. The FSM holds a selected tab at
        # idle rather than letting it reach ready, so without this a tab
        # left selected while tabit sat in the background never reported
        # that its agent had finished.
        selected = (self.listbox.get_selected_row() is row
                    and self.is_active())

        if as_ is None:
            raw = hook_raw or self._detect_agent_status(
                text, getattr(row, "argv", None), row=row)
            self._set_agent_status(row, raw if raw != "unknown" else "unknown")
            return

        ep = getattr(row, "_agent_episode", None) or as_.Episode()
        disp = getattr(row, "_agent_display", None)
        if disp is None:
            disp = as_.Display(ui=getattr(row, "agent_status", None))
        elif getattr(row, "agent_status", None) and disp.ui != row.agent_status:
            from dataclasses import replace as _dc_replace
            disp = _dc_replace(disp, ui=row.agent_status)

        prev_raw = ep.prev_raw
        if hook_raw:
            raw = hook_raw
        else:
            osc_title = getattr(row, "_agent_window_title", "") or ""
            state, matched_rule, flags = self._manifest_evaluate(
                text, getattr(row, "argv", None), osc_title=osc_title)
            chrome = self._ai_agent_kind(getattr(row, "argv", None)) not in self._OWN_MENU_AGENTS
            ev = as_.gather_evidence(
                text or "",
                osc_title=osc_title,
                manifest_state=state,
                matched_rule=matched_rule,
                flags=flags,
                chrome_blocked=chrome,
            )
            raw = as_.detect_raw(
                ev, ep, now, argv=getattr(row, "argv", None), text=text or "",
                chrome_blocked=chrome,
            )
        ep = as_.apply_raw_to_episode(ep, raw, now)
        row._agent_episode = ep
        disp = as_.display_step(
            raw, disp,
            selected=selected,
            now=now,
            ready_stable_s=self._AGENT_READY_STABLE_S,
            prev_raw=prev_raw,
        )
        row._agent_display = disp
        self._set_agent_status(row, disp.ui or "unknown")

    # Status icons (user mapping):
    #   working→play, idle→pause, blocked→stop, ready→check, exited→cross
    _AGENT_STATUS_ICONS = {
        "working": (
            "media-playback-start-symbolic",
            "media-playback-start",
        ),
        "idle": (
            "media-playback-pause-symbolic",
            "media-playback-pause",
        ),
        # needs your input / approval
        "blocked": (
            "dialog-question-symbolic",
            "help-faq-symbolic",
            "dialog-warning-symbolic",
        ),
        "ready": (
            "emblem-ok-symbolic",
            "object-select-symbolic",
            "emblem-default-symbolic",
        ),
        # replied, background work still running
        "background": (
            "emblem-synchronizing-symbolic",
            "view-refresh-symbolic",
            "media-playlist-repeat-symbolic",
        ),
        "exited": (
            "window-close-symbolic",
            "edit-delete-symbolic",
            "process-stop-symbolic",
        ),
        "done": (  # legacy alias → same as exited
            "window-close-symbolic",
            "edit-delete-symbolic",
            "process-stop-symbolic",
        ),
        "unknown": (
            "dialog-question-symbolic",
            "media-optical-symbolic",
        ),
    }

    @staticmethod
    def _icon_theme_has(name):
        theme = Gtk.IconTheme.get_default()
        try:
            return theme.has_icon(name)
        except Exception:
            return False

    def _agent_status_icon_name(self, status):
        for name in self._AGENT_STATUS_ICONS.get(status, ()):
            if self._icon_theme_has(name):
                return name
        # last resort: always try first candidate even if has_icon is wrong
        cands = self._AGENT_STATUS_ICONS.get(status) or ("dialog-question-symbolic",)
        return cands[0]

    # Bold unicode glyphs — denser stroke than thin symbolic ? / check / x
    # the CSS class a status paints with: GTK's own "background" class
    # would put the window colour behind the glyph
    _AGENT_CSS = {"background": "subagents"}

    _AGENT_STATUS_GLYPHS = {
        "blocked": "?",
        "ready": "✔",   # heavy check mark (U+2714)
        "background": "↻",  # clockwise open circle arrow (U+21BB)
        "exited": "✕",  # heavy multiplication X (U+2715)
        "done": "✕",
        "unknown": "·",
    }

    # What a change of status is worth telling the desktop about.
    _AGENT_NOTIFY = {
        "ready": "Finished — open the tab to review.",
        "blocked": "Waiting for input or approval.",
        "background": "Replied — background work still running.",
    }
    # The two that wait on you. Background does not: its agents finish or
    # one of them asks, and either is news.
    _AGENT_WAITING = ("ready", "blocked")
    # How hard the popup insists, which is the only lever an app has over
    # how long it stays: GNOME gives every non-critical notification four
    # seconds and ignores any timeout an app asks for. Critical stays until
    # it is dismissed, and shows through Do Not Disturb. Default, because
    # four seconds is easy to miss while looking at something else -- which
    # is the whole point of the notification.
    _AGENT_NOTIFY_URGENCY = ("critical", "normal", "low")
    # Wait past one status poll (3s) before believing a change enough to
    # tell the desktop about it.
    _AGENT_NOTIFY_DELAY_S = 5
    # One popup per tab, oldest first. Three have cards at a time and the
    # rest wait in the same list rather than being thrown away: the popup
    # waiting on your return is the only record that a finished agent has
    # not been looked at, and the status row below counts it as done
    # whether or not anyone has.
    _TOAST_GAP = 4
    # Measured in a running window at the default UI font. Only the opened
    # list needs them, to take the control row off its height cap.
    _TOAST_CARD_H = 44
    _TOAST_CTRL_H = 17
    # Three cards, always. Two reviewers asked for a ladder down to two
    # and one card on a short window; measured, tabit's own minimum
    # window is 249px tall, which leaves 209px above the AI status row
    # where three need 161, so that ladder could never run. An overlong
    # stack grows upward anyway -- it is pinned above the status row by
    # its margin -- so the cost of being wrong here is terminal area.
    _TOAST_SHOWN = 3
    _TOAST_EXPANDED_MAX = 334
    _TOAST_SECONDS = 6        # only for the urgency that goes away by itself

    @staticmethod
    def _toast_align(sidebar_pos):
        """Which edge the popups line up on: the tab list's own.

        A popup is about a tab, so it belongs at the foot of the list of
        tabs, not in the far corner of the window. It covers the row of
        new-session buttons there, which is the trade: the buttons are
        still where they were the moment the popup goes.
        """
        return {"right": Gtk.Align.END,
                "center": Gtk.Align.CENTER}.get(sidebar_pos, Gtk.Align.START)

    @classmethod
    def _agent_notify_text(cls, prev, status):
        """The popup body for a status change worth one, or None.

        Only on the way in: an agent that was working now wants you. Once
        it is already waiting, saying so again is noise, and so is moving
        between the two ways of waiting.
        """
        if (status not in cls._AGENT_NOTIFY or prev == status
                or prev in cls._AGENT_WAITING):
            return None
        return cls._AGENT_NOTIFY[status]

    def _row_group_name(self, row):
        """The group a tab sits under, spelled as its header spells it."""
        color = getattr(row, "group_color", None)
        if not color:
            return ""
        return _group_label(color, self._group_names).upper()

    @staticmethod
    def _agent_notify_title(group, title):
        """Which tab this is about: the group first, as the sidebar reads.

        Several agents run at once and their tab names repeat, so the
        group is what tells them apart at a glance.
        """
        title = title or "AI session"
        return "%s · %s" % (group, title) if group else title

    def _notify_agent_status(self, row, prev, status):
        """Arm a desktop notification for an agent that stopped working.

        Not straight away: statuses come from a poll over terminal text, so
        a detection wobble that clears at the next poll would otherwise pop
        a notification about nothing. Waiting past one poll costs nothing
        -- the point of the popup is that nobody is watching -- and it also
        lets someone who switches to the tab in the meantime never see it.
        """
        pending = getattr(row, "_notify_src", None) is not None
        if not self._should_arm_notify(prev, status, pending):
            if status not in self._AGENT_NOTIFY:
                # Back at work, or gone: whatever was queued to be said
                # about it stopping is not true any more.
                self._cancel_agent_notify(row)
            return
        self._cancel_agent_notify(row)
        row._notify_src = GLib.timeout_add_seconds(
            self._AGENT_NOTIFY_DELAY_S, self._agent_notify_fire, row, status)

    @classmethod
    def _should_arm_notify(cls, prev, status, pending):
        """Whether this change of status is worth a notification.

        On the way in only: an agent that was working now wants you.
        Once it is already waiting, saying so again is noise, and so is
        moving between the two ways of waiting -- but only once the
        first one has actually been shown. A wait that changes kind
        inside the delay used to lose both of them, the armed one
        because its status no longer matched by the time it fired, and
        the new one because it looked like a repeat.
        """
        if status not in cls._AGENT_NOTIFY:
            return False
        if (prev == status or prev in cls._AGENT_WAITING) and not pending:
            return False
        return True

    @staticmethod
    def _cancel_agent_notify(row):
        """Drop a notification still waiting out its delay."""
        src = getattr(row, "_notify_src", None)
        if src is not None:
            GLib.source_remove(src)
        row._notify_src = None

    # --- Telegram: the same news, on a phone ---------------------------

    _TG_API = "https://api.telegram.org/bot%s/%s"
    _TG_TIMEOUT = 10
    _TG_HEAD = {
        "blocked": "\u2753 Waiting for you",
        "ready": "\u2705 Finished",
    }

    @staticmethod
    def _tg_load_secrets():
        """The bot token and chat id, or an empty dict."""
        try:
            with open(TELEGRAM_FILE) as f:
                data = json.load(f)
        except (OSError, ValueError):
            return {}
        return data if isinstance(data, dict) else {}

    @staticmethod
    def _tg_save_secrets(token, chat_id):
        """Write the token narrow, and narrow an existing file too.

        The mode on os.open only applies when it creates the file, so a
        file written before this rule existed would keep its old mode.
        """
        os.makedirs(CONFIG_DIR, exist_ok=True)
        # Narrow it first. The mode on os.open only applies when it
        # creates the file, so a file an older version left readable
        # would stay readable for as long as the write takes -- with the
        # new token already in it.
        try:
            os.chmod(TELEGRAM_FILE, 0o600)
        except OSError:
            pass
        # a new file, then one rename: a crash halfway must not leave an
        # empty file that the next Save turns into "no token" for good
        tmp = TELEGRAM_FILE + ".new"
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as f:
            json.dump({"bot_token": (token or "").strip(),
                       "chat_id": (chat_id or "").strip()}, f, indent=2)
            f.flush()
            os.fsync(f.fileno())
        os.chmod(tmp, 0o600)
        os.replace(tmp, TELEGRAM_FILE)

    @classmethod
    def _tg_api_url(cls, token, method):
        return cls._TG_API % (token, method)

    @staticmethod
    def _tg_error_text(exc):
        """One error line with the bot token taken out of it.

        The token is a path segment of every request URL, and urllib puts
        the URL it was given into the text of most errors it raises. The
        settings page shows this string, so it must not carry the key.
        """
        text = "%s: %s" % (type(exc).__name__, exc)
        return re.sub(r"/bot[^/\s]+", "/bot<token>", text)

    @classmethod
    def _tg_should_send(cls, conf, app_active, status):
        """Whether this status change is worth a buzz on the phone.

        Deliberately not tied to the desktop popup switch: "no popup on
        this screen" and "nothing on my phone" are two different wishes.
        """
        if not conf.get("telegram_enabled"):
            return False
        if status not in cls._TG_HEAD:
            return False
        if conf.get("telegram_when", "away") == "away" and app_active:
            return False
        return True

    @classmethod
    def _tg_message(cls, title, status):
        """What the phone shows. Same words the desktop popup uses."""
        return "%s\n%s\n%s" % (cls._TG_HEAD.get(status, status), title,
                                cls._AGENT_NOTIFY.get(status, ""))

    @staticmethod
    def _tg_chats_from_updates(updates):
        """Every private chat in a getUpdates answer, newest first, as
        (id, who). `who` is the name and @username the sender shows.

        Saves a trip to a third-party "what is my id" bot: the id is in
        the first message the person sends their own bot. All of them,
        not the newest: anyone can write to a bot, and taking the last
        sender as the owner hands tabit to whoever wrote after you.
        """
        out, seen = [], set()
        for upd in reversed(list(updates or [])):
            msg = (upd.get("message") or upd.get("edited_message")
                   or (upd.get("callback_query") or {}).get("message") or {})
            chat = msg.get("chat") or {}
            if chat.get("type") != "private" or chat.get("id") is None:
                continue
            cid = str(chat["id"])
            if cid in seen:
                continue
            seen.add(cid)
            name = " ".join(x for x in (chat.get("first_name"),
                                        chat.get("last_name")) if x)
            if chat.get("username"):
                name = ("%s @%s" % (name, chat["username"])).strip()
            out.append((cid, name or cid))
        return out

    @classmethod
    def _tg_call(cls, token, method, params, timeout=None):
        """One Bot API call. Returns (result, error line)."""
        data = urllib.parse.urlencode(params).encode("utf-8")
        req = urllib.request.Request(cls._tg_api_url(token, method), data=data)
        try:
            with urllib.request.urlopen(
                    req, timeout=timeout or cls._TG_TIMEOUT) as resp:
                body = json.loads(resp.read().decode("utf-8"))
        except Exception as exc:  # urllib raises a family of these
            return None, cls._tg_error_text(exc)
        if body.get("ok"):
            return body.get("result"), None
        return None, str(body.get("description") or "rejected")

    @classmethod
    def _tg_post(cls, token, chat, text):
        """Send one message. None on success, else a line to show."""
        _res, err = cls._tg_call(token, "sendMessage", {
            "chat_id": chat,
            "text": text,
            "disable_web_page_preview": "true",
        })
        return err

    # --- Telegram: which tab, and may it be typed into ------------------

    # No l/1/0/o: these get read off a phone screen and typed back.
    _TG_ID_ALPHABET = "abcdefghijkmnpqrstuvwxyz23456789"
    _TG_NAME_MAX = 16

    def _tg_row_id(self, row):
        """A short id for a tab that outlives its name and a restart.

        Buttons carry this, never the name: a tab renamed between the
        message going out and the button being pressed must still be the
        tab the message was about.
        """
        rid = getattr(row, "tg_id", None)
        if rid:
            return rid
        taken = {getattr(r, "tg_id", None) for r in self._session_rows()}
        while True:
            rid = "".join(random.choice(self._TG_ID_ALPHABET)
                          for _ in range(6))
            if rid not in taken:
                break
        row.tg_id = rid
        self._save_sessions_soon()
        return rid

    def _tg_row_by_id(self, rid):
        if not rid:
            return None
        for row in self._session_rows():
            if getattr(row, "tg_id", None) == rid:
                return row
        return None

    def _tg_row_by_name(self, name):
        if not name:
            return None
        for row in self._session_rows():
            if getattr(row, "tg_name", None) == name:
                return row
        return None

    @classmethod
    def _tg_clean_name(cls, name):
        """A usable short name, or None.

        Lower case so what is typed on a phone -- which likes to
        capitalise the first word of a line -- still matches.
        """
        text = (name or "").strip().lower()
        if not text or len(text) > cls._TG_NAME_MAX:
            return None
        if any(c.isspace() for c in text):
            return None
        return text

    def _tg_name_free(self, name, keep=None):
        """Whether a short name is not already some other tab's."""
        for row in self._session_rows():
            if row is keep:
                continue
            if getattr(row, "tg_name", None) == name:
                return False
        return True

    # An agent that has stopped being an agent. The process under an AI
    # tab is a tmux client or a shell either way, so its command line
    # cannot tell the two apart; the status poll is the only signal
    # there is, and it is not a complete one -- an agent that quit to a
    # live shell inside tmux reads as idle, not as exited. So this is a
    # guard, not a proof, and the last line of defence stays the fact
    # that a tab has to be turned on by hand.
    _TG_NOT_AGENT = ("exited", "done", "unknown")

    @classmethod
    def _tg_row_trouble(cls, row):
        """Why this tab cannot be typed into from a phone, or None."""
        why = cls._ai_row_trouble(row)
        if why is None and not getattr(row, "tg_name", None):
            return "that tab does not take tasks from Telegram"
        return why

    @classmethod
    def _ai_row_trouble(cls, row):
        """Why this is not a live AI tab that can be typed into, or None."""
        if row is None:
            return "that tab is gone"
        if not _is_ai_icon(getattr(row, "icon_name", None)):
            return "that is not an AI tab"
        if getattr(row, "_asleep", False):
            return "that tab is asleep to free memory: open it in tabit to wake it"
        if getattr(row, "dead", False) or getattr(row, "term", None) is None:
            return "that tab has exited"
        if getattr(row, "agent_status", None) in cls._TG_NOT_AGENT:
            return "no agent is running in that tab"
        return None

    def _tg_targets(self):
        """Tabs a task may be sent to, as (id, short name, title)."""
        out = []
        for row in self._session_rows():
            if self._tg_row_trouble(row) is not None:
                continue
            out.append((self._tg_row_id(row), row.tg_name,
                        self._agent_notify_title(
                            self._row_group_name(row),
                            getattr(row, "title_text", None))))
        return out

    # Everything a terminal reads as an instruction rather than as text.
    _TG_CONTROL = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]")

    @classmethod
    def _tg_safe_text(cls, text):
        """Text with anything the terminal would obey taken out.

        An ESC in the middle of a paste ends the bracketed-paste run --
        `ESC[201~` is the marker itself -- and everything after it
        arrives as live keystrokes instead of as pasted text. Tabs and
        line breaks stay; nothing else in C0 does.
        """
        return cls._TG_CONTROL.sub("", (text or "").replace("\r\n", "\n")
                                   .replace("\r", "\n"))

    def _tg_inject(self, row, text):
        """Type a task into a tab, the way a paste would arrive.

        paste_text is what the paste menu uses: VTE wraps it in the
        bracketed-paste markers when the program has asked for them, so a
        prompt with line breaks in it lands as one paste instead of being
        submitted a line at a time. The Enter is separate, and there is
        exactly one -- two makes some programs run it twice.

        The Enter comes _TG_ENTER_MS later. Claude Code first reads a
        file path at the end of a paste (an image becomes an attachment),
        and an Enter in the same read as the paste is lost: the text
        waits in the box until the next message. A second text sent
        before the Enter waits its turn, so two never become one.
        """
        waiting = getattr(row, "_tg_typing", None)
        if waiting is not None:             # the last one waits for its Enter
            waiting.append(text)
            return
        self._tg_paste(row, text)
        row._tg_typing = []                 # only once a timer waits: never stuck

    # Measured on a Claude tab: 0.1 s after the paste is enough.
    _TG_ENTER_MS = 300
    _TG_CLEAR_MS = 150
    # a tab still working this long after the Esc was not stopped by it
    _TG_BOX_STALE = 8

    def _tg_paste(self, row, text):
        self._tmux_unscroll(row)
        at = getattr(row, "_tg_box_back", None)
        if isinstance(at, float):
            # Esc from the chat or the phone before Claude answers puts that
            # message back in Claude's box, and the next one would be added
            # to it. One Ctrl+C empties the box; on an empty box it only
            # shows "Press Ctrl-C again to exit". In a turn that still runs
            # it would stop the turn: not then. The paste comes a moment
            # later, so Claude reads the Ctrl+C on its own.
            row._tg_box_back = None
            as_ = self._agent_status_mod()
            tail = self._term_tail_text(row.term, max_lines=self._AGENT_TAIL_LINES) or ""
            busy = as_ is not None and as_.bottom_live_busy(tail)
            # a Stop with a line queued: Claude sends that one at once, and
            # its turn runs (a reply streaming in shows no busy line); the
            # box is empty then
            if (not busy and self._claude_box_text(tail)
                    and (getattr(row, "agent_status", None) != "working"
                         or time.monotonic() - at < self._TG_BOX_STALE)):
                row.term.feed_child(b"\x03")
                GLib.timeout_add(self._TG_CLEAR_MS, self._tg_paste_late, row, text)
                return False
        self._tg_paste_now(row, text)
        return False

    @staticmethod
    def _claude_box_text(tail):
        """What Claude's message box holds on this screen: the text after
        the last ❯ (the lines above it are the conversation; a long
        message goes on below it). The screen text ends in blank rows when
        the pane is taller than the chat. Faint guesses read as text too."""
        lines = tail.rstrip().splitlines()
        # as screen_suggestion finds it: a rule, then the prompt line; a
        # menu (❯ 1. Yes) has no rule right above, a quoted ❯ neither
        at = next((i for i in range(len(lines) - 1, 0, -1)
                   if lines[i].startswith("❯") and "──" in lines[i - 1]), None)
        if at is None:
            return ""
        got = []
        for n, line in enumerate(lines[at:]):
            if n and "──" in line:
                break
            got.append((line[1:] if n == 0 else line).replace("\xa0", " ").strip())
        return "\n".join(x for x in got if x)

    def _tg_paste_late(self, row, text):
        """The paste after the Ctrl+C. Never a second Ctrl+C: two close
        together quit Claude. A tab gone meanwhile, or a paste that fails,
        ends the wait so the next text is not stuck behind it."""
        try:
            if getattr(row, "dead", False) is True or getattr(row, "_asleep", False) is True:
                row._tg_typing = None
            else:
                self._tmux_unscroll(row)
                self._tg_paste_now(row, text)
        except Exception as e:
            row._tg_typing = None
            print(f"[tabit] paste into a tab: {e!r}", file=sys.stderr)
        return False

    def _tg_paste_now(self, row, text):
        text = self._tg_safe_text(text)
        cli = self._chat_cli_of(row)
        stripped = text.rstrip("\n")
        if re.search(r"(?:^|\s)@\S*\Z", stripped) and cli in ("grok", "agy", "codex"):
            # an @word last opens Grok's (or agy/codex's) file picker, and the Enter then
            # picks a file instead of sending: a space closes it
            text = stripped + " "
        elif cli == "agy" and re.match(r"^/\S+/\S+\Z", stripped):
            # a bare /dir/file path starts with "/" and has no space, which opens
            # agy's slash-command picker ("No matches"); a trailing space closes it
            text = stripped + " "
        row.term.paste_text(text)
        if cli == "agy" and _agy_media_paths_only(stripped):
            # agy turns media-only pastes into "media attached" and leaves its
            # prompt box empty, so Enter does nothing; paste a short caption
            # after agy attaches them, then press Enter.
            GLib.timeout_add(self._TG_ENTER_MS, self._tg_agy_caption, row)
        else:
            GLib.timeout_add(self._TG_ENTER_MS, self._tg_enter, row)

    def _tg_agy_caption(self, row):
        """Paste a minimal prompt after agy absorbs a media-only paste."""
        try:
            if getattr(row, "dead", False) is True or getattr(row, "_asleep", False) is True:
                row._tg_typing = None
                return False
            row.term.paste_text(" " + _AGY_MEDIA_CAPTION)
            GLib.timeout_add(self._TG_ENTER_MS, self._tg_enter, row)
        except Exception as e:
            row._tg_typing = None
            print(f"[tabit] paste into a tab: {e!r}", file=sys.stderr)
        return False

    def _tg_enter(self, row):
        waiting, row._tg_typing = row._tg_typing, None
        row.term.feed_child(b"\r")
        if waiting:
            self._tg_paste(row, waiting.pop(0))
            row._tg_typing = waiting
        return False

    # --- Telegram: getting the answer back ------------------------------

    # Telegram's own cap is 4096; leaving room means a long answer splits
    # on a line rather than mid-word.
    _TG_MSG_LIMIT = 3500
    # How much of a task is quoted back. A message that quotes the whole
    # of a long one and adds a heading goes over Telegram's own cap and
    # is refused outright -- taking the buttons, or the receipt, with it.
    _TG_QUOTE_MAX = 1500
    _TG_REPLY_PARTS = 4
    # What to ask for is a phone screen's worth. An agent given no budget
    # writes a report, and a report is four messages and a "cut here".
    _TG_REPLY_LINES = 10
    # One line, in the first person, no rule above it. Measured with a
    # real agent: a footer that announced itself ("This task came from
    # Telegram") under a "---" read as instructions somebody else had
    # slipped into the paste, and the agent stopped to ask whether to
    # obey it instead of answering. Said as part of the request, it is
    # just the request.
    _TG_REPLY_ASK = (
        "\n\nWrite your reply to %s (about %d lines, result first) "
        "\u2014 I am reading it on my phone, so keep the detail in the "
        "terminal.")

    @classmethod
    def _tg_short(cls, text):
        """A task, shortened enough to quote back safely."""
        text = text or ""
        if len(text) <= cls._TG_QUOTE_MAX:
            return text
        return text[:cls._TG_QUOTE_MAX].rstrip() + "\n\u2026 (shortened)"

    @staticmethod
    def _tg_reply_path(token):
        return os.path.join(TELEGRAM_REPLY_DIR, "%s.md" % token)

    @classmethod
    def _tg_task_text(cls, text, token, ask):
        """What actually gets typed in: the task, and where to answer."""
        if not ask:
            return text
        return text + cls._TG_REPLY_ASK % (cls._tg_reply_path(token),
                                           cls._TG_REPLY_LINES)

    @classmethod
    def _tg_chunks(cls, text):
        """Split an answer into messages a phone will accept.

        Broken on line ends where it can be, and cut off rather than sent
        as twenty messages -- the tab itself is still the full record.
        """
        text = (text or "").strip()
        if not text:
            return []
        parts, rest = [], text
        while rest and len(parts) < cls._TG_REPLY_PARTS:
            if len(rest) <= cls._TG_MSG_LIMIT:
                parts.append(rest)
                rest = ""
                break
            cut = rest.rfind("\n", 0, cls._TG_MSG_LIMIT)
            if cut <= 0:
                cut = cls._TG_MSG_LIMIT
            parts.append(rest[:cut].rstrip())
            rest = rest[cut:].lstrip("\n")
        if rest:
            parts[-1] += "\n\n\u2026 cut here. The rest is in the tab."
        return parts

    @staticmethod
    def _tg_bot_key(token):
        """Which bot, without the token: this goes in a file that is
        not kept private."""
        if not token:
            return ""
        return hashlib.sha1(token.encode("utf-8")).hexdigest()[:12]

    @classmethod
    def _tg_dest_now(cls):
        """(chat id, bot key) as they are set right now."""
        sec = cls._tg_load_secrets()
        return (str(sec.get("chat_id") or ""),
                cls._tg_bot_key(sec.get("bot_token") or ""))

    @staticmethod
    def _tg_job_dest(job):
        """Where the answer to a task may go: the chat and bot the task
        came from. None for a job saved before this was kept."""
        if job.get("chat") is None:
            return None
        return (job["chat"], job.get("bot", ""))

    def _tg_await_reply(self, token, row, msg_id):
        """Remember that this tab owes us an answer, and to whom. Asked
        from one chat, the answer must not go to another one set up
        while the agent was still working."""
        waiting = self._tg_jobs()
        chat, bot = self._tg_dest_now()
        waiting[token] = {"row_id": self._tg_row_id(row), "msg_id": msg_id,
                          "name": row.tg_name, "chat": chat, "bot": bot}
        self._tg_save_jobs()

    def _tg_jobs(self):
        """Tasks still owed an answer, read back from disk once.

        An agent usually lives in tmux and outlives tabit, so a task sent
        before a restart is still being worked on after it. Keeping this
        in memory alone meant the answer arrived to nobody.
        """
        waiting = getattr(self, "_tg_waiting", None)
        if waiting is None:
            raw = self._tg_load_state().get("waiting")
            waiting = self._tg_waiting = dict(raw) if isinstance(raw, dict) \
                else {}
            # An older build saved "sending"; nothing is in flight now.
            for job in waiting.values():
                if isinstance(job, dict):
                    job.pop("sending", None)
        return waiting

    def _tg_save_jobs(self):
        # "sending" is about this run only. Saved, a send that never
        # finished would block the answer after a restart too.
        waiting = getattr(self, "_tg_waiting", None) or {}
        self._tg_save_state(waiting={
            t: {k: v for k, v in j.items() if k != "sending"}
            for t, j in waiting.items()})

    def _tg_deliver_reply(self, token):
        """Send what an agent wrote for a task, and tidy up.

        Nothing is removed until there is something to send. An empty
        file is an agent that has opened it and not written yet, and
        deleting that takes the answer with it.

        Sent whatever the "only when tabit is not in front" setting says:
        this is the answer to something asked from the phone, and a
        window that still holds focus on an empty desk is not a reason to
        withhold it.
        """
        waiting = self._tg_jobs()
        job = waiting.get(token)
        path = self._tg_reply_path(token)
        if job is None:
            # Already answered, or left behind by an older run. Nobody is
            # waiting for it, so it only has to stop taking up space.
            try:
                os.remove(path)
            except OSError:
                pass
            return False
        try:
            # O_NOFOLLOW: the path is written into the agent's own prompt,
            # and a link left there pointing at, say, telegram.json would
            # otherwise be read and uploaded as the answer.
            # O_NONBLOCK, a plain file, one link, a capped read: a FIFO left
            # there would freeze tabit, a hard link to telegram.json would
            # upload it, and a huge log would fill memory (chunks cut it
            # to a few messages anyway).
            fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
            with os.fdopen(fd, "rb") as f:
                st = os.fstat(f.fileno())
                if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1:
                    return False
                body = f.read(256 * 1024).decode("utf-8", "replace")
        except OSError:
            return False
        chunks = self._tg_chunks(body)
        if not chunks:
            return False
        if job.get("sending"):
            return False  # a tick and a status change both reached it
        job["sending"] = True
        # Every part has to arrive before the local copy may go. The last
        # part landing says nothing about the first.
        left = {"n": len(chunks), "ok": True}

        def part_done(ok, retry=True, t=token, p=path):
            left["n"] -= 1
            left["ok"] = left["ok"] and ok
            left["retry"] = left.get("retry", True) and retry
            if left["n"] > 0:
                return False
            if not left["ok"] and not left["retry"]:
                # Meant for a bot or chat that is no longer the one. Sent
                # again it would go to whoever that is now; drop it.
                self._tg_jobs().pop(t, None)
                self._tg_save_jobs()
                try:
                    os.remove(p)
                except OSError:
                    pass
                return False
            if not left["ok"]:
                # Keep the file and try again later. A part that did
                # arrive goes again: twice is better than missing.
                job.pop("sending", None)
                # One timer per answer. The status path can fail it
                # again meanwhile, and each failure adding its own timer
                # sends the answer once per timer.
                retrying = getattr(self, "_tg_retrying", None)
                if retrying is None:
                    retrying = self._tg_retrying = set()
                if t not in retrying:
                    retrying.add(t)

                    def again(t=t):
                        retrying.discard(t)
                        self._tg_settle_watch(t)
                        return False

                    GLib.timeout_add_seconds(self._TG_RETRY_SEC, again)
                return False
            self._tg_jobs().pop(t, None)
            self._tg_save_jobs()
            try:
                os.remove(p)
            except OSError:
                pass
            return False

        head = "\u2714 %s answered" % job["name"]
        for i, part in enumerate(chunks):
            self._tg_send(("%s\n\n%s" % (head, part)) if i == 0 else part,
                          row_id=job["row_id"], reply_to=job["msg_id"],
                          after=lambda _mid: part_done(True),
                          failed=lambda retry: part_done(False, retry),
                          dest=self._tg_job_dest(job))
        return True

    def _tg_task_fallback(self, row, status):
        """An agent that stopped without writing its answer still owes one.

        The file is the good path. This is what happens when the agent
        ignored the request, or was never asked: the tail of its screen,
        which is a redraw rather than an answer, said so plainly.
        """
        # Only "finished". "Needs you" is the agent asking a question in
        # the middle of the task, and clearing the job there throws away
        # the answer it writes once you have replied.
        if status != "ready":
            return
        waiting = self._tg_jobs()
        rid = getattr(row, "tg_id", None)
        # One task, not all of them: two tasks on one tab cannot both be
        # answered by one screen, and the older one is the one this
        # "finished" belongs to.
        for token, job in list(waiting.items()):
            if job["row_id"] != rid or job.get("sending"):
                continue
            if os.path.exists(self._tg_reply_path(token)):
                # Written, or being written. Let the settling path have
                # it rather than read half a file and delete it.
                self._tg_settle_watch(token)
                return
            waiting.pop(token, None)
            self._tg_save_jobs()
            if not self._load_settings().get("telegram_quote"):
                # the screen is only sent when quoting is on: it can hold
                # anything, keys included
                self._tg_send(
                    "%s finished without writing a reply. Its screen is in "
                    "the tab." % job["name"],
                    row_id=rid, reply_to=job["msg_id"],
                    dest=self._tg_job_dest(job))
                return
            lines = self._tg_quote_lines(
                self._term_tail_text(getattr(row, "term", None), 20), want=5)
            self._tg_send(
                "%s finished without writing a reply. Last of its screen:"
                "\n\n%s" % (job["name"], "\n".join(lines) or "(nothing)"),
                row_id=rid, reply_to=job["msg_id"],
                dest=self._tg_job_dest(job))
            return

    def _tg_scan_replies(self, *_a):
        """Deliver every answer that has landed."""
        for token in list(self._tg_jobs()):
            if os.path.exists(self._tg_reply_path(token)):
                self._tg_deliver_reply(token)
        return False

    def _tg_watch_replies(self):
        """Watch the answer folder, and clear out anything left over.

        A file written while the agent keeps working would otherwise wait
        for a status change that may be a long way off.
        """
        try:
            os.makedirs(TELEGRAM_REPLY_DIR, exist_ok=True)
            names = os.listdir(TELEGRAM_REPLY_DIR)
        except OSError as e:
            # e.g. a file where the folder should be: no answers by file,
            # but tabit still starts
            print(f"[telegram] reply folder: {e}", file=sys.stderr)
            return
        owed = self._tg_jobs()
        for name in names:
            # An answer written while tabit was restarting is still an
            # answer: the agent is in tmux and never stopped. Only files
            # nobody is waiting for go.
            if name.endswith(".md") and name[:-3] in owed:
                continue
            try:
                os.remove(os.path.join(TELEGRAM_REPLY_DIR, name))
            except OSError:
                pass
        # Anything already written goes out now rather than waiting for
        # a change event that has been and gone.
        GLib.idle_add(self._tg_scan_replies)
        gfile = Gio.File.new_for_path(TELEGRAM_REPLY_DIR)
        try:
            monitor = gfile.monitor_directory(Gio.FileMonitorFlags.NONE, None)
        except GLib.Error:
            return
        # GIO dispatches this on the default main context, so it lands
        # on the same loop as the status fallback. That is what keeps the
        # two delivery paths from racing each other over one file.
        monitor.connect("changed", self._on_tg_reply_dir_changed)
        self._tg_reply_monitor = monitor  # a dropped monitor stops firing

    # How long a file has to stop changing before it counts as written.
    # Two equal readings can both land inside one pause in the writing,
    # so it takes three -- about 1.2s of quiet.
    _TG_SETTLE_MS = 600
    _TG_SETTLE_TICKS = 2
    # How long after a failed send the answer is tried again.
    _TG_RETRY_SEC = 30

    def _on_tg_reply_dir_changed(self, _mon, gfile, _other, event):
        if event in (Gio.FileMonitorEvent.DELETED,
                     Gio.FileMonitorEvent.PRE_UNMOUNT,
                     Gio.FileMonitorEvent.UNMOUNTED):
            return
        name = os.path.basename(gfile.get_path() or "")
        if name.endswith(".md"):
            self._tg_settle_watch(name[:-3])

    def _tg_settle_watch(self, token):
        """Start watching a file's size until it stops changing.

        Not on the first sight of it. A file that has just appeared is
        usually empty, and an agent writing a long answer is still
        filling it; CHANGES_DONE_HINT is a hint by its own documentation
        and arrives when the backend feels like it. Size that has stopped
        moving is a fact this end can check.
        """
        pending = getattr(self, "_tg_settling", None)
        if pending is None:
            pending = self._tg_settling = {}
        if token in pending:
            return  # a tick is already running for it
        pending[token] = (-1, 0)
        GLib.timeout_add(self._TG_SETTLE_MS, self._tg_settle_tick, token)

    def _tg_settle_tick(self, token):
        pending = getattr(self, "_tg_settling", None) or {}
        if token not in self._tg_jobs():
            # Answered by the status path, or the task is long gone.
            pending.pop(token, None)
            return False
        try:
            size = os.path.getsize(self._tg_reply_path(token))
        except OSError:
            pending.pop(token, None)
            return False
        prev, stable = pending.get(token, (-1, 0))
        stable = stable + 1 if size > 0 and size == prev else 0
        if stable >= self._TG_SETTLE_TICKS:
            pending.pop(token, None)
            self._tg_deliver_reply(token)
            return False
        pending[token] = (size, stable)
        return True

    def _tg_name_dialog(self, row):
        """Turn Telegram tasks on for one tab, by giving it a short name.

        The name is the switch. A tab without one is not offered on the
        phone and is refused if something tries anyway, so there is one
        place to look for "can this be typed into from outside".
        """
        dialog = Gtk.Dialog(title="Telegram tasks", transient_for=self,
                            modal=True)
        dialog.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                           "Save", Gtk.ResponseType.OK)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6,
                      margin=12)
        box.pack_start(Gtk.Label(
            label="A short name for this tab on your phone.", xalign=0),
            False, False, 0)
        entry = Gtk.Entry(text=getattr(row, "tg_name", None) or "",
                          width_chars=20)
        entry.set_placeholder_text("acl")
        box.pack_start(entry, False, False, 0)
        warn = Gtk.Label(xalign=0)
        warn.get_style_context().add_class("session-sub")
        warn.set_line_wrap(True)
        warn.set_max_width_chars(46)
        warn.set_text(
            "With a name, anything you send this tab from Telegram is "
            "typed straight into it and run. Leave it empty to turn that "
            "off again.")
        box.pack_start(warn, False, False, 0)
        dialog.get_content_area().add(box)
        self._dialog_enter_is_ok(dialog)
        dialog.show_all()
        while True:
            if dialog.run() != Gtk.ResponseType.OK:
                break
            raw = entry.get_text().strip()
            if not raw:
                row.tg_name = None
                self._save_sessions_soon()
                break
            name = self._tg_clean_name(raw)
            if name is None:
                warn.set_text("One word, %d characters at most."
                              % self._TG_NAME_MAX)
                continue
            if not self._tg_name_free(name, keep=row):
                warn.set_text("Another tab is already called %s." % name)
                continue
            row.tg_name = name
            self._tg_row_id(row)
            self._save_sessions_soon()
            break
        dialog.destroy()

    # --- Telegram: listening ------------------------------------------

    _TG_POLL_TIMEOUT = 30
    # A long poll is supposed to block at the server for the whole
    # timeout. Anything that answers at once -- a proxy in the way, an
    # API that ignores the timeout -- turns this loop into a spin:
    # measured against a stub that answered immediately, 15,716 calls in
    # six seconds. This is the floor that cannot happen under.
    _TG_POLL_MIN = 2
    _TG_BOARD_GLYPH = {"blocked": "?", "ready": "\u2713", "working": "\u25b6",
                       "idle": "\u23f8", "exited": "\u2715",
                       "background": "\u21bb"}
    _TG_BOARD_ORDER = {"blocked": 0, "ready": 1, "background": 2,
                       "working": 3, "idle": 4}

    @classmethod
    def _tg_poll_gap(cls, spent):
        """How long to wait after a poll that came back in `spent`."""
        return max(0.0, cls._TG_POLL_MIN - max(0.0, spent))

    @staticmethod
    def _tg_load_state():
        try:
            with open(TELEGRAM_STATE_FILE) as f:
                data = json.load(f)
        except (OSError, ValueError):
            return {}
        return data if isinstance(data, dict) else {}

    # The poll thread writes the offset and the UI thread writes the
    # jobs, both as read-change-write of one file. Without this, each
    # can write back the other's old value: an old offset redelivers a
    # reply and types it in twice; an old job list loses a task.
    _TG_STATE_LOCK = threading.Lock()

    @classmethod
    def _tg_save_state(cls, **kw):
        """Write the state, all of it or none of it.

        Written in place, a crash halfway leaves JSON that will not
        parse, which reads back as no offset at all -- and Telegram then
        redelivers everything it has been holding.
        """
        with cls._TG_STATE_LOCK:
            cur = cls._tg_load_state()
            cur.update(kw)
            os.makedirs(CONFIG_DIR, exist_ok=True)
            tmp = TELEGRAM_STATE_FILE + ".new"
            with open(tmp, "w") as f:
                json.dump(cur, f, indent=2)
                f.flush()
                os.fsync(f.fileno())
            os.replace(tmp, TELEGRAM_STATE_FILE)

    _TG_MSG_MEMORY = 200

    @staticmethod
    def _tg_msg_key(dest, msg_id):
        # message ids are per chat and per bot: the same number in another
        # chat is another message, and must not reach this tab
        return "%s|%s|%s" % (dest[0], dest[1], msg_id)

    def _tg_remember_msg(self, msg_id, row_id, dest):
        """Tie a message to a tab, so a reply to it needs no address."""
        if not msg_id or not row_id:
            return
        seen = getattr(self, "_tg_msg_row", None)
        if seen is None:
            seen = self._tg_msg_row = {}
        seen[self._tg_msg_key(dest, msg_id)] = row_id
        # Bounded: a chat is a log, and only the recent end of it gets
        # replied to. Oldest first, which is insertion order here.
        while len(seen) > self._TG_MSG_MEMORY:
            seen.pop(next(iter(seen)))

    def _tg_replied_row_id(self, msg):
        """The tab a replied-to message was about, or None."""
        parent = (msg or {}).get("reply_to_message") or {}
        return getattr(self, "_tg_msg_row", {}).get(self._tg_msg_key(
            self._tg_dest_now(), parent.get("message_id")))

    @staticmethod
    def _tg_auth_ok(msg, chat_id):
        """Whether an update came from the one place allowed to talk.

        Both halves are checked. A chat id says where, not who, and the
        two are only the same number while this is a 1:1 chat -- which is
        why anything else is refused outright rather than filtered.
        """
        chat = (msg or {}).get("chat") or {}
        frm = (msg or {}).get("from") or {}
        if chat.get("type") != "private":
            return False
        if not chat_id:
            return False
        return (str(chat.get("id")) == str(chat_id)
                and str(frm.get("id")) == str(chat_id))

    @staticmethod
    def _tg_command(text):
        """The verb of a bot command, or None.

        Telegram sticks @botname on a command typed where more than one
        bot can hear it; a message forwarded from such a chat keeps it.
        """
        head = (text or "").strip().split(None, 1)[:1]
        if not head or not head[0].startswith("/"):
            return None
        return head[0][1:].split("@", 1)[0].lower()

    # The furniture an agent CLI keeps on screen. None of it is an
    # answer, and on a phone it is most of the message: measured on a
    # real reply, four of the six lines sent were the status bar, the
    # cost line, the user name and the permissions hint.
    _TG_CHROME = re.compile(
        r"bypass permissions"
        r"|shift\+tab"
        # The bar draws its separators with box characters, not pipes.
        r"|\b(?:Opus|Sonnet|Haiku|GPT|Gemini|Grok)\b.*[|\u2502\u2503]"
        r"|^\s*[\u2733*\u2726\u25c6]\s*\w+ for \d"
        r"|^\s*\u2502?\s*(?:esc|ctrl|tab)\b.*(?:to|for)\b"
        r"|reading it on my phone"
        r"|^Write your reply to \S*tg-replies/",
        re.IGNORECASE)

    @classmethod
    def _tg_quote_lines(cls, text, want=6):
        """The last few lines the agent actually printed.

        Most of a TUI screen is blank space, box drawing and the CLI's
        own status bar. What is worth carrying to a phone is the last
        handful of lines that say something -- and never the footer
        tabit itself typed in, which comes back as an echo.
        """
        out = []
        for line in reversed((text or "").splitlines()):
            stripped = line.strip()
            if not stripped or not any(c.isalnum() for c in stripped):
                continue
            if cls._TG_CHROME.search(stripped):
                continue
            # The CLI prints who you are under the bar. On its own line
            # it is furniture; inside a sentence it is not.
            if stripped == GLib.get_user_name():
                continue
            out.append(stripped)
            if len(out) >= want:
                break
        out.reverse()
        return out

    @classmethod
    def _tg_board_lines(cls, tabs):
        """The overview body: worst news first, then by name.

        `tabs` is (status, title) pairs, so the sorting and the wording
        can be checked without a window.
        """
        if not tabs:
            return ["No AI tabs."]
        ranked = sorted(
            tabs, key=lambda t: (cls._TG_BOARD_ORDER.get(t[0], 5), t[1]))
        return ["%s %-10s %s" % (cls._TG_BOARD_GLYPH.get(st, "\u00b7"),
                                st, title) for st, title in ranked]

    def _tg_board_text_full(self):
        """The overview, plus the short names a task can be aimed at."""
        text = self._tg_board_text()
        names = ["%s \u00b7 %s" % (n, t) for _i, n, t in self._tg_targets()]
        if names:
            text += "\n\nTakes tasks:\n" + "\n".join(names)
        return text

    def _tg_tabs(self):
        """Every AI tab as (status, title)."""
        out = []
        for row in self._session_rows():
            if not _is_ai_icon(getattr(row, "icon_name", None)):
                continue
            status = ("exited" if getattr(row, "dead", False)
                      else getattr(row, "agent_status", None) or "unknown")
            out.append((status, self._agent_notify_title(
                self._row_group_name(row), getattr(row, "title_text", None))))
        return out

    def _tg_board_text(self):
        return "tabit \u00b7 %s\n%s" % (
            time.strftime("%H:%M"), "\n".join(self._tg_board_lines(
                self._tg_tabs())))

    def _tg_push_text(self, row, title, status, conf):
        """The push. The agent's own words come only if asked for."""
        msg = self._tg_message(title, status)
        if not conf.get("telegram_quote"):
            return msg
        lines = self._tg_quote_lines(
            self._term_tail_text(getattr(row, "term", None), 12))
        return msg + "\n\n" + "\n".join(lines) if lines else msg

    def _tg_start_listening(self):
        """One long-poll thread for the life of the app.

        It re-reads the settings every time round, so turning the reply
        side on or off takes effect without a restart.
        """
        if getattr(self, "_tg_poll_thread", None) is not None:
            return
        self._tg_poll_thread = threading.Thread(
            target=self._tg_poll_worker, daemon=True)
        self._tg_poll_thread.start()

    def _tg_poll_worker(self):
        wait = 5
        while True:
            try:
                wait = self._tg_poll_once(wait)
            except Exception as exc:
                # A disk that filled up while writing the read offset
                # used to end this thread, and nothing restarts it: the
                # switch still reads as on and no message is ever
                # answered again until tabit is restarted.
                self._tg_last_error = self._tg_error_text(exc)
                time.sleep(5)

    def _tg_poll_once(self, wait):
        conf = self._load_settings()
        sec = self._tg_load_secrets()
        token = sec.get("bot_token") or ""
        chat = str(sec.get("chat_id") or "")
        if not (conf.get("telegram_enabled") and conf.get("telegram_reply")
                and token and chat):
            time.sleep(5)
            return wait
        dest = (chat, self._tg_bot_key(token))
        # update ids count per bot: another bot's offset would tell this
        # one to drop every update below it
        state = self._tg_load_state()
        offset = (state.get("offset", 0)
                  if state.get("offset_bot", dest[1]) == dest[1] else 0)
        started = time.monotonic()
        res, err = self._tg_call(
            token, "getUpdates",
            {"timeout": self._TG_POLL_TIMEOUT,
             "offset": offset,
             "allowed_updates": json.dumps(["message",
                                            "callback_query"])},
            timeout=self._TG_POLL_TIMEOUT + 10)
        if err is not None:
            self._tg_last_error = err
            time.sleep(wait)
            return min(60, wait * 2)
        wait = 5
        if self._tg_dest_now() != dest:
            return wait  # answered for a bot or chat that is no longer the one
        for upd in res or []:
            # Written before the message is acted on, so a message
            # that upsets us is lost rather than replayed for ever.
            self._tg_save_state(offset=int(upd.get("update_id", 0)) + 1,
                                offset_bot=dest[1])
            cb = upd.get("callback_query")
            if cb:
                # A press carries its own sender and the chat the
                # message sits in, so the same test fits both.
                stand_in = {"chat": (cb.get("message") or {}).get("chat"),
                            "from": cb.get("from")}
                if self._tg_auth_ok(stand_in, chat):
                    GLib.idle_add(self._tg_on_callback, cb.get("id"),
                                  cb.get("data") or "", dest)
                continue
            msg = upd.get("message") or {}
            if not self._tg_auth_ok(msg, chat):
                continue
            GLib.idle_add(self._tg_on_message, msg, dest)
        time.sleep(self._tg_poll_gap(time.monotonic() - started))
        return wait

    _TG_HELP = (
        "Write the task, send it, then tap the tab to send it to.\n"
        "Reply to one of my messages and it goes straight to that tab.\n"
        "Put a tab's short name on the first line to pick it up front.\n\n"
        "/status \u2014 every AI tab and what it is doing\n"
        "/help \u2014 this")

    @staticmethod
    def _tg_draft_token():
        return "%08x" % random.getrandbits(32)

    @staticmethod
    def _tg_keyboard(token, targets):
        """One row per tab, then Cancel.

        callback_data holds the draft token and the tab id and nothing
        else: it has 64 bytes to live in, and the task text belongs in
        tabit where it cannot be replayed by a stale button.
        """
        keys = [[{"text": ("Send to %s \u00b7 %s" % (name, title))[:56],
                  "callback_data": "s:%s:%s" % (token, rid)}]
                for rid, name, title in targets]
        keys.append([{"text": "Cancel", "callback_data": "x:%s" % token}])
        return {"inline_keyboard": keys}

    def _tg_hold(self, text, row_id=None):
        """Park a task until a button says which of `row_id` it goes to."""
        drafts = getattr(self, "_tg_drafts", None)
        if drafts is None:
            drafts = self._tg_drafts = {}
        token = self._tg_draft_token()
        # The tabs this draft was offered for. The button carries a tab
        # id, and without this the id in the press decides on its own --
        # a draft shown with one button could be sent anywhere.
        drafts[token] = {"text": text, "rows": list(row_id or [])}
        # A draft each: two tasks in flight must not share a target.
        while len(drafts) > 20:
            drafts.pop(next(iter(drafts)))
        return token

    @classmethod
    def _tg_confirm_text(cls, text, targets):
        head = ("Where should this go? Not sent yet."
                if len(targets) != 1 else
                "Send to %s \u00b7 %s?" % (targets[0][1], targets[0][2]))
        return "%s\n\n%s\n\nOne Enter goes on the end." % (
            head, cls._tg_short(text))

    def _tg_send_task(self, row, text, is_answer=False):
        """Type a task in and say so. Returns the trouble, or None.

        `is_answer` for a reply to something tabit said. An agent that
        asked a question wants an answer to it, not a new job: "y"
        followed by four lines about writing a reply file answers a
        prompt with noise, and that is the path people use from a phone.

        Structural, not status-based. Status is re-read from the screen
        every three seconds and a reply from a phone arrives whenever it
        arrives -- measured, an agent that was blocked when the push went
        out no longer read as blocked by the time the reply landed.
        """
        bad = self._tg_row_trouble(row)
        if bad is None and self._ai_waking(row):
            bad = "that tab is waking up: send it again in a moment"
        if bad is not None:
            return bad
        if not self._tg_safe_text(text).strip():
            # only control characters: typing nothing and then an Enter
            # would answer whatever prompt the agent is showing
            return "nothing to type in that message"
        token = self._tg_draft_token()
        ask = (bool(self._load_settings().get("telegram_ask_file", True))
               and not is_answer
               and getattr(row, "agent_status", None) != "blocked")
        # Before the task goes in, not when the receipt comes back. An
        # agent can finish before Telegram has answered, and a file that
        # lands with nothing waiting for it is an answer nobody collects.
        # Registered even when no file was asked for, because the
        # screen-tail fallback hangs off the same record.
        self._tg_await_reply(token, row, None)
        self._tg_inject(row, self._tg_task_text(text, token, ask))
        self._tg_send(
            "Sent to %s \u00b7 %s\n\n%s" % (
                row.tg_name, self._agent_notify_title(
                    self._row_group_name(row),
                    getattr(row, "title_text", None)),
                self._tg_short(text)),
            row_id=self._tg_row_id(row),
            # The answer hangs under this message, so one task reads as
            # one thread instead of a push that could be about anything.
            after=(lambda mid, t=token: self._tg_task_receipt(t, mid)))
        return None

    def _tg_task_receipt(self, token, msg_id):
        """The receipt arrived, so answers can now hang under it."""
        job = self._tg_jobs().get(token)
        if job is None:
            return False
        job["msg_id"] = msg_id
        self._tg_save_jobs()
        # It may already have been written while Telegram was thinking.
        self._tg_settle_watch(token)
        return False

    # A reply older than this is not typed in straight away: it answered
    # a screen that has long moved on (sent while replies were off, or
    # while the network was down). It gets the buttons like a new task.
    _TG_REPLY_FRESH = 600

    def _tg_on_message(self, msg, dest):
        """Answer one message. Runs on the UI thread: GTK is not shared."""
        # Re-read: this was handed over by a poll that may have been in
        # the air for half a minute, and the switch can have gone off in
        # that time. Off has to mean off, not off for the next one.
        conf = self._load_settings()
        if not (conf.get("telegram_enabled") and conf.get("telegram_reply")):
            return False
        if dest != self._tg_dest_now():
            return False  # the chat or bot changed since it was read
        text = (msg.get("text") or "").strip()
        if not text:
            return False

        # A reply names its tab, so it is already addressed: send it.
        # Checked before commands are: a task can start with a slash --
        # "/deploy", a path -- and reading that as a command answered
        # with the help text instead of sending anything.
        rid = self._tg_replied_row_id(msg)
        if rid and time.time() - msg.get("date", time.time()) > self._TG_REPLY_FRESH:
            rid = None
        if rid:
            bad = self._tg_send_task(self._tg_row_by_id(rid), text,
                                     is_answer=True)
            if bad:
                self._tg_send("Not sent \u2014 %s." % bad)
            return False

        cmd = self._tg_command(text)
        if cmd in ("status", "home", "start"):
            self._tg_send(self._tg_board_text_full())
            return False
        if cmd is not None:
            self._tg_send(self._TG_HELP)
            return False

        targets = self._tg_targets()
        if not targets:
            self._tg_send("No tab takes tasks from Telegram yet. Turn one "
                          "on in tabit: right-click the tab \u2192 "
                          "Telegram tasks\u2026")
            return False

        # A short name on its own first line narrows it to one button.
        # It never sends on its own: the tap is the submit, always.
        lines = text.split("\n")
        named = (self._tg_row_by_name(self._tg_clean_name(lines[0]))
                 if len(lines) > 1 else None)
        if named is not None and self._tg_row_trouble(named) is None:
            body = "\n".join(lines[1:]).strip()
            if body:
                text, targets = body, [t for t in targets
                                       if t[0] == self._tg_row_id(named)]

        token = self._tg_hold(text, [t[0] for t in targets])
        self._tg_send(self._tg_confirm_text(text, targets),
                      markup=self._tg_keyboard(token, targets))
        return False

    def _tg_on_callback(self, cb_id, data, dest):
        conf = self._load_settings()
        if not (conf.get("telegram_enabled") and conf.get("telegram_reply")):
            return False
        if dest != self._tg_dest_now():
            return False  # the chat or bot changed since it was read
        kind, _sep, rest = (data or "").partition(":")
        drafts = getattr(self, "_tg_drafts", None) or {}
        if kind == "x":
            drafts.pop(rest, None)
            self._tg_answer(cb_id, "Cancelled")
            return False
        if kind != "s":
            self._tg_answer(cb_id)
            return False
        token, _sep, rid = rest.partition(":")
        # Popped before anything is typed: Telegram redelivers an update
        # it thinks we missed, and a task must not arrive twice.
        draft = drafts.get(token)
        if draft is None:
            self._tg_answer(cb_id, "Already sent, or too old")
            return False
        if rid not in draft.get("rows", []):
            self._tg_answer(cb_id, "That tab was not offered for this")
            return False
        row = self._tg_row_by_id(rid)
        bad = self._tg_row_trouble(row)
        if bad:
            # Kept: the tab went away, the text did not. Another button
            # on the same message can still take it.
            self._tg_answer(cb_id, "Not sent \u2014 %s" % bad)
            self._tg_send("Not sent \u2014 %s." % bad)
            return False
        drafts.pop(token, None)  # before anything is typed: press once
        bad = self._tg_send_task(row, draft["text"])
        self._tg_answer(cb_id, bad and ("Not sent \u2014 %s" % bad) or "Sent")
        if bad:
            self._tg_send("Not sent \u2014 %s." % bad)
        return False

    def _tg_enqueue(self, method, params, row_id=None, after=None,
                    failed=None, dest=None):
        """Queue one Bot API call. Never blocks the UI thread.

        One worker for the whole queue rather than a thread per call: a
        network that has gone quiet would otherwise pile threads up at
        one per agent that stops.
        """
        q = getattr(self, "_tg_queue", None)
        if q is None:
            q = self._tg_queue = queue.Queue()
            threading.Thread(target=self._tg_worker, args=(q,),
                             daemon=True).start()
        # The chat this was meant for, fixed now rather than looked up
        # at send time: point tabit at another bot while something is
        # queued and it would go to whoever that is.
        # `dest` is an older fix of the same kind, from the task itself.
        q.put((method, params, row_id, after, dest or self._tg_dest_now(),
               failed))

    def _tg_send(self, text, markup=None, row_id=None, reply_to=None,
                 after=None, failed=None, dest=None):
        """Say something. `row_id` marks the message as being about that
        tab, so a reply to it needs no address. `reply_to` hangs it under
        an earlier message, which is what turns a pile of pushes into one
        thread per task. `after` runs with the message id once Telegram
        took it; `failed` runs if it never got there, with False when
        it must not be tried again (the bot or chat changed). `dest` is
        the (chat, bot key) it may go to; default is the one set now."""
        params = {"text": text, "disable_web_page_preview": "true"}
        if markup is not None:
            params["reply_markup"] = json.dumps(markup)
        if reply_to:
            params["reply_to_message_id"] = str(reply_to)
        self._tg_enqueue("sendMessage", params, row_id, after, failed, dest)

    def _tg_answer(self, cb_id, text=""):
        """Take the spinner off a button. Telegram leaves it turning
        until the bot says it got the press."""
        self._tg_enqueue("answerCallbackQuery",
                         {"callback_query_id": cb_id, "text": text})

    def _tg_worker(self, q):
        """Send queued calls until the app quits.

        A failure is kept for the settings page and nothing more. The
        sidebar and the popup are the record of what happened; this is a
        copy of it, and a copy that did not arrive is not worth stopping
        anything over.
        """
        while True:
            method, params, row_id, after, meant_for, failed = q.get()
            # Every way out below that did not send says so, or whoever
            # waits on it waits for ever.
            if not self._load_settings().get("telegram_enabled"):
                if callable(failed):
                    GLib.idle_add(failed, True)
                continue
            sec = self._tg_load_secrets()
            token = sec.get("bot_token") or ""
            chat = str(sec.get("chat_id") or "")
            if not token or not chat:
                self._tg_last_error = "No bot token or chat id set"
                if callable(failed):
                    GLib.idle_add(failed, True)
                continue
            if meant_for != (chat, self._tg_bot_key(token)):
                if callable(failed):
                    GLib.idle_add(failed, False)
                continue  # the bot or chat changed under it
            if method == "sendMessage":
                params = dict(params, chat_id=chat)
            res, err = self._tg_call(token, method, params)
            self._tg_last_error = err
            if not res:
                if callable(failed):
                    GLib.idle_add(failed, True)
                continue
            if row_id:
                # Hop to the main loop: the map is read there, and a dict
                # that grows from one thread while another walks it to
                # trim it is a RuntimeError waiting for a busy day.
                GLib.idle_add(self._tg_remember_msg,
                              res.get("message_id"), row_id, meant_for)
            if callable(after):
                GLib.idle_add(after, res.get("message_id"))

    def _agent_notify_fire(self, row, status):
        """The delay is up: notify, unless the reason has gone away."""
        row._notify_src = None
        if row.get_parent() is None:
            return False
        # Re-read it: the wobble this delay exists to absorb shows up as a
        # status that has moved on again.
        if getattr(row, "agent_status", None) != status:
            return False
        what = self._agent_notify_text(None, status)
        if what is None:
            return False
        conf = self._load_settings()
        title = self._agent_notify_title(
            self._row_group_name(row), getattr(row, "title_text", None))
        # Before the desktop-popup gate on purpose: the phone is a
        # separate audience, and this is past the settle delay and the
        # re-read above, so a detection wobble never reaches it.
        # A task in flight answers itself, in its own thread, and says
        # more than "Finished" does. Two messages for one event is how a
        # phone stops being worth looking at.
        # Only "finished". "Needs you" in the middle of a task is a
        # question nothing else will carry to the phone.
        owed = status == "ready" and any(
            j["row_id"] == getattr(row, "tg_id", None)
            for j in self._tg_jobs().values())
        if not owed and self._tg_should_send(conf, self.is_active(), status):
            # With the tab on it, swiping reply on the push answers the
            # agent. Without, the reply falls through to "which tab?" --
            # which is the whole point of the push, missed.
            self._tg_send(self._tg_push_text(row, title, status, conf),
                          row_id=self._tg_row_id(row))
        self._tg_task_fallback(row, status)
        if not conf.get("ai_notify", True):
            return False
        level = self._notify_urgency_name(conf.get("ai_notify_urgency"))
        # Nothing to tell someone who is already looking straight at it --
        # including someone who opened the tab while the delay ran.
        if self.is_active() and self.listbox.get_selected_row() is row:
            return False
        if level != "low":
            # The popup inside tabit goes up either way. In front it is
            # the whole notification, because a desktop one would be
            # talking over tabit's own window. Behind, it is what is
            # still there on coming back -- so it waits to be dismissed
            # whatever the urgency says, since a timer would run out
            # while nobody was looking. Quiet means the sidebar is enough.
            self._show_toast(row, status,
                             level == "critical" or not self.is_active())
        if self.is_active():
            return False
        if not HAS_NOTIFY:
            return False
        # Lazily, and here: notify_notification_show aborts the process
        # rather than failing when the library was never initialised.
        if not Notify.is_initted() and not Notify.init("tabit"):
            return False
        old = getattr(row, "_agent_note", None)
        if old is not None:
            try:
                old.close()
            except GLib.Error:
                pass
        try:
            note = Notify.Notification.new(title, what, "tabit")
            note.set_urgency(self._notify_urgency(level))
            # "default" is the action a notification server invokes when
            # the popup itself is clicked, rather than one of its
            # buttons, and it is not drawn as a button. Without it a
            # click on the body does nothing and the only way through is
            # to hit the button, which is the smaller target of the two.
            note.add_action("default", "Switch to it",
                            lambda *_a: self._notify_switch_to(row), None)
            note.add_action("switch", "Switch to it",
                            lambda *_a: self._notify_switch_to(row), None)
            note.show()
        except (GLib.Error, TypeError):
            return False
        # The callback only fires while the object is alive.
        row._agent_note = note
        return False

    @classmethod
    def _notify_urgency_name(cls, name):
        """Settings string -> one of the urgency names, critical by default.

        Separate from the libnotify constant because the in-app popup
        obeys the same setting and has to work without libnotify.
        """
        # settings.json is hand-editable, so anything can arrive here.
        want = name.strip().lower() if isinstance(name, str) else ""
        return want if want in cls._AGENT_NOTIFY_URGENCY else "critical"

    @classmethod
    def _notify_urgency(cls, name):
        """Settings string -> libnotify urgency, critical when unreadable."""
        want = cls._notify_urgency_name(name)
        return {
            "critical": Notify.Urgency.CRITICAL,
            "normal": Notify.Urgency.NORMAL,
            "low": Notify.Urgency.LOW,
        }[want]

    def _place_toast_box(self):
        """Park the stack at the foot of the tab list, whichever side it is on.

        It stops just above the AI status row rather than on it. The
        new-session buttons it does cover can wait; that row cannot,
        because it is what accounts for the agents with no card.
        """
        self._toast_stack.set_valign(Gtk.Align.END)
        self._toast_stack.set_halign(
            self._toast_align(self._effective_sidebar_position()))
        self._toast_stack.set_margin_bottom(10 + self._toast_bar_height())

    def _toast_bar_height(self):
        """How tall the AI status row is, or 0 when it is not showing."""
        bar = getattr(self, "ai_status_bar", None)
        if bar is None or not bar.get_visible():
            return 0
        return bar.get_allocated_height()

    def _toast_room(self):
        """Pixels the stack may use, the AI status row and margins taken off."""
        return max(0, self.get_allocated_height()
                   - self._toast_bar_height() - 20)

    @staticmethod
    def _toast_more_label(hidden, blocked, expanded):
        """What the control row says about the popups with no card.

        Words, never the glyphs the AI status row uses. That row counts
        every AI tab and this one counts unshown popups; two rows of
        `? N` ten pixels apart that disagree is a display that lies.

        The arrow points the way the list moves, not the way a menu
        would open: this stack is pinned to the foot of the tab list, so
        opening it grows upward and folding it drops back down.
        """
        if expanded:
            return "Collapse \u25be"
        if hidden <= 0:
            return ""
        text = "%d more" % hidden
        if blocked:
            text += " \u00b7 %d need input" % blocked
        return text + " \u25b4"

    @classmethod
    def _toast_list_height(cls, cards):
        """How tall that many cards stack up, gaps between them counted."""
        if cards <= 0:
            return 0
        return cards * cls._TOAST_CARD_H + (cards - 1) * cls._TOAST_GAP

    @classmethod
    def _toast_expanded_height(cls, room):
        """How tall the opened list may be, the control row taken off.

        Capped so that opening it covers a known piece of the terminal
        rather than as much as the window happens to allow, and floored
        at one card so a short window opens to something readable.
        """
        tall = min(cls._TOAST_EXPANDED_MAX, room)
        return max(cls._TOAST_CARD_H,
                   tall - cls._TOAST_CTRL_H - cls._TOAST_GAP)

    def _toast_shown(self):
        """The notifications with a card right now, oldest of them first."""
        notes = getattr(self, "_toast_notes", [])
        if getattr(self, "_toast_expanded", False):
            return list(notes)
        return notes[-self._TOAST_SHOWN:]

    def _show_toast(self, row, status, sticky):
        """Queue the notification drawn inside tabit, and draw it.

        It sits at the foot of the tab list, because it is about a tab.
        """
        # One popup per tab: a second one is the same tab asking twice.
        notes = [n for n in getattr(self, "_toast_notes", [])
                 if n["row"] is not row]
        notes.append({"row": row, "status": status, "at": time.time(),
                      "sticky": sticky,
                      "left": None if sticky else self._TOAST_SECONDS})
        self._toast_notes = notes
        self._render_toasts()
        if (notes[-1]["left"] is not None
                and getattr(self, "_toast_tick_src", None) is None):
            self._toast_tick_src = GLib.timeout_add_seconds(1,
                                                            self._toast_tick)

    def _clear_toasts(self):
        """Take every popup down at once, the waiting ones included."""
        self._toast_notes = []
        self._toast_expanded = False
        self._render_toasts()

    def _follow_toast_status(self, row, status):
        """Keep a popup saying what its tab says, or take it down.

        A popup records a moment, but it sits next to a tab list showing
        the present, and the two disagreeing is the popup being wrong:
        an agent that has gone back to work did not finish. Once the
        status is not one worth a popup at all, neither is the popup.
        """
        notes = getattr(self, "_toast_notes", None)
        if not notes:
            return
        note = next((n for n in notes if n["row"] is row), None)
        if note is None or note["status"] == status:
            return
        if status in self._AGENT_NOTIFY:
            note["status"] = status
        else:
            self._toast_notes = [n for n in notes if n is not note]
        self._render_toasts()

    def _clear_toasts_for(self, row):
        """Take down the popup about one tab, shown or waiting.

        Opening the tab answers the popup as well as clicking it does, and
        it has to leave the list rather than the box: a popup cleared from
        the screen alone would come back the moment a slot freed up.
        """
        notes = getattr(self, "_toast_notes", None)
        if not notes:
            return
        keep = [n for n in notes if n["row"] is not row]
        if len(keep) != len(notes):
            self._toast_notes = keep
            self._render_toasts()

    def _toast_tick(self):
        """Count down the popups that go away by themselves.

        Only while the card is on screen and tabit is in front, and never
        under the pointer: one that runs out where nobody could read it
        was never shown, and one that goes while being aimed at moves the
        next popup under the click.
        """
        notes = getattr(self, "_toast_notes", [])
        if not any(n["left"] is not None for n in notes):
            # Every popup left is one that waits to be dismissed, which
            # is the default; there is nothing for a clock to do.
            self._toast_tick_src = None
            return False
        if (self.is_active() and not self._toast_hovered()
                and not getattr(self, "_toast_expanded", False)):
            shown = {id(n) for n in self._toast_shown()}
            done = [n for n in notes
                    if not n["sticky"] and id(n) in shown
                    and self._toast_count_down(n)]
            if done:
                self._toast_notes = [n for n in notes if n not in done]
                self._render_toasts()
        return True

    @staticmethod
    def _toast_count_down(note):
        """One second off a popup's life; True once it is out."""
        note["left"] -= 1
        return note["left"] <= 0

    def _toast_hovered(self):
        """Is the pointer inside the stack?

        Asked of the pointer rather than tracked with enter and leave,
        because a redraw destroys the cards those would have fired on.
        """
        if not self._toast_stack.get_mapped():
            return False
        seat = Gdk.Display.get_default().get_default_seat()
        win = self.get_window()
        # A seat can be there with no pointer on it, and asking for the
        # position of None raises -- once a second, in a timer.
        dev = seat.get_pointer() if seat is not None else None
        if dev is None or win is None:
            return False
        got = win.get_device_position(dev)
        at = self._toast_stack.translate_coordinates(self, 0, 0)
        if at is None:
            return False
        alloc = self._toast_stack.get_allocation()
        return (at[0] <= got[1] < at[0] + alloc.width
                and at[1] <= got[2] < at[1] + alloc.height)

    def _on_toast_resize(self, *_a):
        """Redraw the opened list when the window changes what it may use.

        Only while it is open: folded, the stack is three cards whatever
        the window does, and re-rendering on every allocation would be
        work for nothing.
        """
        if not getattr(self, "_toast_expanded", False):
            return
        room = self._toast_room()
        if room == getattr(self, "_toast_room_seen", -1):
            return
        self._toast_room_seen = room
        # Out of the allocation pass: redrawing inside one re-enters it.
        GLib.idle_add(self._render_toasts)

    def _on_toast_more(self, _btn):
        """Open the whole list, or fold it back to the newest few."""
        self._toast_expanded = not getattr(self, "_toast_expanded", False)
        self._render_toasts()

    def _on_toast_click(self, note):
        """Go to the tab a popup is about."""
        self._notify_switch_to(note["row"])
        # Selecting a row already clears it, but not when it was the row
        # selected all along -- a tab in the pane behind the window.
        self._clear_toasts_for(note["row"])

    def _on_toast_drop(self, note):
        """Dismiss one popup without going to its tab."""
        self._toast_notes = [n for n in getattr(self, "_toast_notes", [])
                             if n is not note]
        self._render_toasts()

    def _on_toast_scroll(self, _w, event):
        """Hand the wheel to whatever the popup is covering.

        Measured: an overlay child takes the scroll whether or not it
        wants it, so a popup that did nothing with the event ate it. The
        event goes on as it arrived rather than moving a scrollbar --
        an agent usually has the alternate screen up, where scrolling is
        the program's decision and there is no scrollback position to
        move.

        Under the popup is the tab list on one side and a terminal on
        the other, because the stack is wider than a narrow list; both
        are worth scrolling, so the pointer decides which.
        """
        target = self._toast_scroll_target(event)
        if target is not None:
            target.event(event)
        return True

    def _toast_scroll_target(self, event):
        """The widget under the pointer that the wheel belongs to.

        Terminals first: where the stack overhangs one, that is what the
        wheel was aimed at. The tab list is the fallback, since the rest
        of the stack sits over it.
        """
        seen = []
        for row in (getattr(self, "_left_row", None),
                    getattr(self, "_right_row", None),
                    self.listbox.get_selected_row()):
            term = getattr(row, "term", None) if row is not None else None
            if term is not None and term not in seen:
                seen.append(term)
        seen.append(getattr(self, "sidebar_scroll", None))
        for widget in seen:
            if widget is None or not widget.get_mapped():
                continue
            win = widget.get_window()
            if win is None:
                continue
            _, ox, oy = win.get_origin()
            alloc = widget.get_allocation()
            if (ox <= event.x_root < ox + alloc.width
                    and oy <= event.y_root < oy + alloc.height):
                return widget
        return None

    def _toast_card(self, note, forward_scroll):
        """One popup, shaped like the tab row it is about.

        A Box around two buttons rather than one button holding another:
        the surface has to be something that reserves its CSS padding,
        which an EventBox does not -- measured, a 32px label in one asks
        for 32px and draws 50px, and the window edge cuts off the rest.
        """
        row, status = note["row"], note["status"]
        card = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
        card.get_style_context().add_class("ai-toast")
        card.get_style_context().add_class("ai-toast-" + status)

        open_btn = Gtk.Button()
        open_btn.set_relief(Gtk.ReliefStyle.NONE)
        open_btn.get_style_context().add_class("ai-toast-open")
        open_btn.connect("clicked", lambda *_a: self._on_toast_click(note))
        open_btn.set_tooltip_text(self._AGENT_NOTIFY[status])
        card.pack_start(open_btn, True, True, 0)

        body = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        open_btn.add(body)
        # The same two marks the tab row carries: the group's colour, and
        # the status glyph. Both classes are the sidebar's own, so neither
        # colour is written down twice.
        bar = Gtk.Box()
        bar.set_size_request(4, -1)
        bar.get_style_context().add_class("group-bar")
        if getattr(row, "group_color", None):
            bar.get_style_context().add_class("grp-" + row.group_color)
        body.pack_start(bar, False, False, 0)
        glyph = Gtk.Label(label=self._AGENT_STATUS_GLYPHS.get(status, "\u00b7"))
        glyph.get_style_context().add_class("agent-status-glyph")
        glyph.get_style_context().add_class(self._AGENT_CSS.get(status, status))
        # A fixed column, or the text beside it starts at a different
        # place in each popup, because ? and the check are not one width.
        glyph.set_size_request(16, -1)
        glyph.set_xalign(0.5)
        body.pack_start(glyph, False, False, 0)

        text = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=0)
        body.pack_start(text, True, True, 0)
        # Group over tab name, as the sidebar stacks them, rather than
        # joined by a separator: only the tab name can run long, so only
        # the tab name needs to be the one that shortens.
        head = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        text.pack_start(head, False, False, 0)
        group = self._row_group_name(row)
        if group:
            grp_lbl = Gtk.Label(label=group, xalign=0.0)
            grp_lbl.get_style_context().add_class("ai-toast-group")
            head.pack_start(grp_lbl, False, False, 0)
        state = Gtk.Label(label=self._AI_AGG_TIPS.get(status, ""), xalign=1.0)
        state.get_style_context().add_class("ai-toast-state")
        head.pack_start(state, True, True, 0)
        title = Gtk.Label(
            label=getattr(row, "title_text", None) or "AI session", xalign=0.0)
        title.get_style_context().add_class("ai-toast-title")
        title.set_ellipsize(Pango.EllipsizeMode.END)
        title.set_max_width_chars(30)
        line = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        line.pack_start(title, True, True, 0)
        # When it happened, which a popup left up over a lunch break needs
        # and a fresh one costs nothing. Same clock as the sidebar's.
        when = Gtk.Label(label=time.strftime("%H:%M", time.localtime(note["at"])),
                         xalign=1.0)
        when.get_style_context().add_class("ai-toast-time")
        line.pack_start(when, False, False, 0)
        text.pack_start(line, False, False, 0)

        shut = Gtk.Button.new_from_icon_name("window-close-symbolic",
                                             Gtk.IconSize.MENU)
        shut.set_relief(Gtk.ReliefStyle.NONE)
        shut.set_valign(Gtk.Align.CENTER)
        shut.get_style_context().add_class("ai-toast-close")
        shut.set_tooltip_text("Dismiss")
        shut.connect("clicked", lambda *_a: self._on_toast_drop(note))
        card.pack_start(shut, False, False, 0)

        if forward_scroll:
            for btn in (open_btn, shut):
                btn.add_events(Gdk.EventMask.SCROLL_MASK
                               | Gdk.EventMask.SMOOTH_SCROLL_MASK)
                btn.connect("scroll-event", self._on_toast_scroll)
        return card

    def _render_toasts(self):
        """Draw the stack from the list of notifications, which is the truth.

        Rebuilt rather than patched: the cards and the ones still waiting
        are one ordered list, so there is no second container to keep in
        step with it.
        """
        notes = getattr(self, "_toast_notes", [])
        for kid in self._toast_box.get_children():
            self._toast_box.remove(kid)
            kid.destroy()
        if not notes:
            self._toast_expanded = False
            self._toast_stack.set_no_show_all(True)
            self._toast_stack.hide()
            return
        if len(notes) <= self._TOAST_SHOWN:
            # They all have cards, so there is no list to be open.
            self._toast_expanded = False
        expanded = getattr(self, "_toast_expanded", False)
        self._toast_room_seen = self._toast_room()
        shown = self._toast_shown()
        hidden = len(notes) - len(shown)

        # One question, asked once: is the opened list long enough to
        # scroll itself? Both the cards' handling of the wheel and the
        # overlay's pass-through hang off the answer, and keying them on
        # `expanded` instead left the wheel dead whenever the opened
        # list happened to fit -- measured.
        cap = self._toast_expanded_height(self._toast_room())
        scrolling = expanded and self._toast_list_height(len(shown)) > cap

        inner = Gtk.Box(orientation=Gtk.Orientation.VERTICAL,
                        spacing=self._TOAST_GAP)
        for note in shown:
            # Inside a scroller the wheel belongs to the list; otherwise
            # the cards hand it on to what they are covering.
            inner.pack_start(self._toast_card(note, not scrolling),
                             False, False, 0)
        if scrolling:
            # Only once the list outgrows its ceiling. A scroller asked
            # to hold a shorter list keeps the box open at the ceiling
            # anyway, and that empty strip is what lifts the stack off
            # the foot of the tab list -- measured, it took 1px of the
            # 313 it asked for and left the rest blank. The height is
            # worked out rather than asked for: a card that has not been
            # shown yet reports a size it does not keep.
            scroller = Gtk.ScrolledWindow()
            scroller.set_policy(Gtk.PolicyType.NEVER,
                                Gtk.PolicyType.AUTOMATIC)
            scroller.set_size_request(-1, cap)
            scroller.add(inner)
            self._toast_box.pack_start(scroller, False, False, 0)
        else:
            self._toast_box.pack_start(inner, False, False, 0)

        # By identity: two notifications can hold equal dicts.
        on_screen = {id(n) for n in shown}
        blocked = sum(1 for n in notes
                      if n["status"] == "blocked" and id(n) not in on_screen)
        more = self._toast_more_label(hidden, blocked, expanded)
        self._toast_more.set_label(more)
        self._toast_more.set_no_show_all(not more)
        # Clear all only once there is more than one to clear.
        self._toast_clear.set_no_show_all(len(notes) < 2)

        self._place_toast_box()
        self._toast_stack.set_no_show_all(False)
        self._toast_stack.show_all()
        if not more:
            self._toast_more.hide()
        if len(notes) < 2:
            self._toast_clear.hide()
        # The stack hangs over the terminal, so the gaps between cards let
        # the wheel and the click through; expanded, the list needs them.
        self._toast_overlay.set_overlay_pass_through(
            self._toast_stack, not scrolling)

    def _raise_time(self):
        """A timestamp a window manager will act on.

        Gdk.CURRENT_TIME is zero, which reads as "no timestamp at all",
        and a raise with no timestamp is what focus-stealing prevention
        exists to refuse: GNOME puts up its own "window is ready"
        notification instead, so the notification has to be clicked
        twice. The X server's own clock is a timestamp it accepts.
        """
        win = self.get_window()
        if GdkX11 is not None and isinstance(win, GdkX11.X11Window):
            try:
                return GdkX11.x11_get_server_time(win)
            except (GLib.Error, TypeError):
                pass
        return Gdk.CURRENT_TIME

    def _notify_switch_to(self, row):
        """Bring tabit forward on that tab, from a notification button."""
        if row.get_parent() is None:
            return
        self.present_with_time(self._raise_time())
        # Selecting expands a collapsed group and scrolls (_on_row_selected).
        self.listbox.select_row(row)
        GLib.timeout_add(50, self._scroll_to_row, row)

    def _set_agent_status(self, row, status, notify=True):
        """Update sidebar status icon/glyph for an AI tab."""
        img = getattr(row, "agent_status_lbl", None)
        glyph = getattr(row, "agent_status_glyph", None)
        if img is None:
            return
        status = status or "unknown"
        visible_now = (
            (img.get_visible() if img is not None else False)
            or (glyph.get_visible() if glyph is not None else False)
        )
        items = self._agent_hook_bg_items(row) if status == "idle" else None
        bg = self._agent_hook_bg(row) if status == "background" else (
            ["server %s: %s" % (", ".join(f":{p}" for p in it["ports"]), it["label"])
             for it in items if isinstance(it, dict) and it.get("server")]
            if isinstance(items, list) else []
        )
        if getattr(row, "agent_status", None) == status and visible_now:
            if bg != getattr(row, "_agent_bg", []):     # other work or servers run now
                row._agent_bg = bg
                tip = (self._agent_bg_tip(bg) if status == "background"
                       else "⏸ Idle — waiting for prompt" + (
                           "\n" + "\n".join("• " + x for x in bg) if bg else ""))
                for w in (img, glyph):
                    if w is not None and w.get_visible():
                        w.set_tooltip_text(tip)
                self._set_row_agent_tip(row, tip)
            return
        row._agent_bg = bg
        prev_status = getattr(row, "agent_status", None)
        row.agent_status = status
        if status == "working" and prev_status != "working":
            row._tg_box_back = None         # a turn began: the box went with it (_tg_paste)
        if status in ("working", "blocked"):
            row._last_busy = time.time()    # which tab sleeps first
        if notify:
            self._notify_agent_status(row, prev_status, status)
        self._follow_toast_status(row, status)
        css_class = ("done" if status in ("done", "exited")
                     else self._AGENT_CSS.get(status, status))
        tips = {
            "working": "▶ Working",
            "idle": "⏸ Idle — waiting for prompt",
            "blocked": "? Needs input / approval",
            "ready": "✓ Done — open tab to review",
            "exited": "✕ Process exited",
            "done": "✕ Process exited",
            "unknown": "Status unknown",
        }
        tip = self._agent_bg_tip(bg) if status == "background" else (
            tips["idle"] + ("\n" + "\n".join("• " + x for x in bg) if bg else "")
            if status == "idle" else tips.get(status, status)
        )

        # play/pause: themed media icons; ?/check/cross: bold glyphs.
        # Only ONE may be visible — keep the other no_show_all so listbox
        # show_all() / relayout cannot revive both at once.
        use_glyph = status in self._AGENT_STATUS_GLYPHS and glyph is not None
        if use_glyph:
            img.set_no_show_all(True)
            img.hide()
            gctx = glyph.get_style_context()
            for s in ("working", "blocked", "idle", "ready", "subagents",
                      "done", "exited", "unknown"):
                gctx.remove_class(s)
            gctx.add_class(css_class)
            glyph.set_markup(
                f'<span font_weight="ultrabold" size="large">'
                f'{GLib.markup_escape_text(self._AGENT_STATUS_GLYPHS[status])}'
                f'</span>'
            )
            glyph.set_tooltip_text(tip)
            glyph.set_no_show_all(False)
            glyph.show()
        else:
            if glyph is not None:
                glyph.set_no_show_all(True)
                glyph.hide()
            ctx = img.get_style_context()
            for s in ("working", "blocked", "idle", "ready", "subagents",
                      "done", "exited", "unknown"):
                ctx.remove_class(s)
            ctx.add_class(css_class)
            icon = self._agent_status_icon_name(
                "exited" if status == "done" else status)
            img.set_from_icon_name(icon, Gtk.IconSize.MENU)
            img.set_pixel_size(15)
            img.set_tooltip_text(tip)
            img.set_no_show_all(False)
            img.show()

        # generic unread dot is redundant for AI status
        if getattr(row, "dot", None) is not None:
            row.dot.set_no_show_all(True)
            row.dot.hide()
        self._set_row_agent_tip(row, tip)
        self._schedule_ai_summary_refresh()

    @staticmethod
    def _agent_bg_tip(bg):
        return "\n".join(["↻ Replied — background work still running"] + ["• " + x for x in bg])

    @staticmethod
    def _set_row_agent_tip(row, tip):
        base = row.get_tooltip_text() or row.session_label or ""
        if " · agent:" in base:
            base = base.split(" · agent:")[0]
        row.set_tooltip_text(f"{base} · agent: {tip}")

    def _close_session(self, row):
        if row.get_parent() is None:
            return
        # Group headers are not sessions: the close shortcut can fire while one
        # is selected, and _session_rows() (headers excluded) would not find it.
        if getattr(row, "kind", None) == "group_header":
            return
        if not self._confirm_close_row(row):
            return
        # Active single-tab close: tear down that tab's tmux session (if any).
        # App window close does not go through here — see _on_delete_event.
        self._kill_row_tmux_session(row)
        was_selected = self.listbox.get_selected_row() is row
        was_right = self._right_row is row
        rows = self._session_rows()
        idx = rows.index(row)
        # drop this row's pending timers so none fires on a dead widget
        for attr in ("_preview_src", "_tune_src", "_yaml_src", "_goto_src",
                     "_notify_src"):
            src = getattr(row, attr, None)
            if src:
                GLib.source_remove(src)
                setattr(row, attr, None)
        # Both halves of the notification are about a tab that will not
        # be there to open: the in-app popup, which would otherwise sit
        # in the stack counting toward `N more`, and the desktop one,
        # whose Switch button would do nothing.
        self._clear_toasts_for(row)
        note = getattr(row, "_agent_note", None)
        if note is not None:
            try:
                note.close()
            except GLib.Error:
                pass
            row._agent_note = None
        row.preview_on = False
        row.yaml_on = False
        self._destroy_note_webview(row)
        self._marked.discard(row)
        self.listbox.remove(row)
        page = getattr(row, "page", None)
        if page is not None:
            parent = page.get_parent()
            if parent is not None:
                parent.remove(page)
            page.destroy()  # term: SIGHUP child; note: destroys view
        if was_right:
            self._right_row = None
            self._hide_right_pane()
            self._refresh_pane_badges()
            self._save_split_settings()
        self._relayout()  # drop empty group headers, re-cluster
        self._save_sessions()
        rows = self._session_rows()
        if not rows:
            Gtk.main_quit()
        elif was_selected:
            # focus the next tab (same index after remove); if we closed
            # the last one, fall back to the new last
            nxt = rows[min(idx, len(rows) - 1)]
            if nxt is self._right_row and len(rows) > 1:
                # left must not be empty of a primary; pick another
                for cand in rows:
                    if cand is not self._right_row:
                        nxt = cand
                        break
            self.listbox.select_row(nxt)

    def _focus_row_content(self, row):
        # defer to idle: a mouse click grabs focus to the row afterwards, so
        # grabbing now would not stick. Skip while a rename popover is open.
        def grab():
            if row is None or row.get_parent() is None:
                return False
            if getattr(self, "_rename_pop", None) is not None:
                return False  # renaming: keep focus in the rename entry
            if getattr(row, "kind", None) == "note":
                if row.view is not None and not row.view.has_focus():
                    row.view.grab_focus()
            elif row.term is not None and not row.term.has_focus():
                row.term.grab_focus()
            return False

        GLib.idle_add(grab)

    def _on_row_selected(self, _listbox, row):
        # Sync list highlight only (e.g. after Ctrl+Tab pane switch)
        if getattr(self, "_list_sync_only", False):
            if row is not None:
                # Focusing the pane a tab is in reaches it as surely as
                # clicking its row does, so its popup is answered too.
                self._clear_toasts_for(row)
                GLib.timeout_add(50, self._scroll_to_row, row)
            return
        self._clear_marks()  # a plain tab switch drops any Ctrl+click marks
        if row is None:
            return
        if getattr(row, "kind", None) == "group_header":
            # Focus header for rename / Enter expand — do not open group here
            self.listbox.grab_focus()
            GLib.timeout_add(50, self._scroll_to_row, row)
            return
        self._start_tab_dwell(row)  # only real tab switches reach here
        if getattr(row, "_asleep", False):
            if getattr(row, "dead", False):
                self._ai_wake(row)
            else:
                row._wake_on_exit = True    # still on its way to sleep
        # Which pane receives this tab: keyboard nav sets _nav_pane; otherwise
        # follow current focus when split (right focus → update right, etc.).
        nav_pane = getattr(self, "_nav_pane", None)
        if nav_pane in ("left", "right"):
            pane = nav_pane
        elif self._split_on and self._focus_pane == "right":
            pane = "right"
        else:
            pane = "left"

        g = getattr(row, "group_color", None)
        # Only expand collapsed groups when the user actually selects a member
        # (click / Page nav onto a session — never when landing on the header)
        if (g and g in self._collapsed_groups
                and not getattr(self, "_restoring_sessions", False)):
            self._collapsed_groups.discard(g)
            self._save_collapsed_groups()
            self._apply_group_collapse()
        else:
            self._apply_group_collapse()
        row.dot.hide()

        if pane == "right" and self._split_on:
            if self._right_row is row:
                self._mark_ai_viewed(row)
                self.set_title(f"{row.session_label} — tabit")
                self._set_focus_pane("right")
                self._focus_row_content(row)
            else:
                self._pin_row_to_right(row)
            GLib.timeout_add(50, self._scroll_to_row, row)
            return

        # Left-focused click on the right-pinned tab: focus right, keep split
        if (self._right_row is row and self._split_on
                and not getattr(self, "_nav_pane", None)):
            self._mark_ai_viewed(row)
            self.set_title(f"{row.session_label} — tabit")
            self._set_focus_pane("right")
            self._focus_row_content(row)
            GLib.timeout_add(50, self._scroll_to_row, row)
            return

        self._show_row_in_pane(row, "left")
        self.set_title(f"{row.session_label} — tabit")
        self._mark_ai_viewed(row)
        self._set_focus_pane("left")
        self._focus_row_content(row)
        GLib.timeout_add(50, self._scroll_to_row, row)

    # --- left | right content split ---------------------------------------

    def _make_pane_header(self, side_tag, tip_name):
        """Compact bar: 'R · tab' [x] — tag on the left, close on the right.

        When this pane is the middle column (the tab list parked on an edge),
        the bar is also the grip that nudges the pane sideways — see
        _make_list_header for the same job on the list itself.
        """
        # EventBox to take button and motion events; the CSS class stays on
        # this node, so `.pane-header` styling is unchanged.
        hdr = Gtk.EventBox()
        hdr.get_style_context().add_class("pane-header")
        hdr.set_no_show_all(True)
        hdr.hide()
        box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
        hdr.add(box)
        lbl = Gtk.Label(xalign=0)
        lbl.set_ellipsize(Pango.EllipsizeMode.END)
        lbl.set_markup(
            f"<b>{GLib.markup_escape_text(side_tag)}</b>")
        box.pack_start(lbl, True, True, 0)
        close = Gtk.Button.new_from_icon_name(
            "window-close-symbolic", Gtk.IconSize.MENU)
        close.set_relief(Gtk.ReliefStyle.NONE)
        close.set_focus_on_click(False)
        close.set_tooltip_text(
            "Close left pane (keep right fullscreen)"
            if side_tag == "L"
            else "Close right pane (keep left fullscreen)")
        close.get_style_context().add_class("pane-close")
        pane = "left" if side_tag == "L" else "right"
        close.connect("clicked", lambda *_a, p=pane: self._close_content_pane(p))
        box.pack_end(close, False, False, 0)
        self._connect_grip(hdr, pane)
        hdr._side_name = side_tag
        hdr._tip_name = tip_name
        hdr._close_btn = close
        hdr.set_tooltip_text(tip_name)
        return hdr, lbl

    def _pane_header_widgets(self, pane):
        if pane == "right":
            return self._right_pane_header, self._right_pane_label
        return self._left_pane_header, self._left_pane_label

    def _pane_session_title(self, row):
        if row is None:
            return ""
        return (getattr(row, "title_text", None)
                or getattr(row, "session_label", None)
                or "")

    def _update_pane_headers(self):
        """Show Left/Right chrome when split; highlight the focused side."""
        split = bool(self._split_on and self._right_row is not None)
        for pane, row in (
                ("left", getattr(self, "_left_row", None)),
                ("right", self._right_row)):
            hdr, lbl = self._pane_header_widgets(pane)
            if hdr is None:
                continue
            side = getattr(hdr, "_side_name", pane.capitalize())
            if not split:
                hdr.set_no_show_all(True)
                hdr.hide()
                continue
            title = self._pane_session_title(row)
            focus = (self._focus_pane == pane)
            mark = " ●" if focus else ""
            text = f"{side}{mark}"
            if title:
                text = f"{text}  ·  {title}"
            lbl.set_markup(
                f"<b>{GLib.markup_escape_text(text)}</b>")
            ctx = hdr.get_style_context()
            if focus:
                ctx.add_class("pane-header-focused")
            else:
                ctx.remove_class("pane-header-focused")
            hdr.set_no_show_all(False)
            hdr.show_all()
        # Frame edge: dim ring when split, bright when focused
        for pane, frame in (
                ("left", self._left_frame), ("right", self._right_frame)):
            if frame is None:
                continue
            ctx = frame.get_style_context()
            if split:
                ctx.add_class("pane-split")
            else:
                ctx.remove_class("pane-split")

    def _set_row_pane_badge(self, row, side):
        """Show L/R after the tab icon, or hide. side is 'L', 'R', or None."""
        badge = getattr(row, "pin_badge", None) if row is not None else None
        if badge is None:
            return
        ctx = badge.get_style_context()
        for c in ("pin-L", "pin-R"):
            ctx.remove_class(c)
        if side not in ("L", "R"):
            badge.set_text("")
            badge.set_tooltip_text("")
            badge.set_no_show_all(True)
            badge.hide()
            return
        badge.set_text(side)
        badge.set_tooltip_text(
            "In left pane" if side == "L" else "In right pane")
        ctx.add_class("pin-" + side)
        badge.set_no_show_all(False)
        badge.show()

    def _refresh_pane_badges(self):
        """Mark list rows with L/R for the sessions currently in each pane."""
        left = getattr(self, "_left_row", None) if self._split_on else None
        right = self._right_row if self._split_on else None
        # When not split, only left content is shown — no L/R chrome on list
        for r in self._session_rows():
            if self._split_on and r is right:
                self._set_row_pane_badge(r, "R")
            elif self._split_on and r is left:
                self._set_row_pane_badge(r, "L")
            else:
                self._set_row_pane_badge(r, None)

    def _set_row_pin_badge(self, row, on):
        """Legacy no-op name; always recompute L/R from pane state."""
        self._refresh_pane_badges()

    def _frame_for_pane(self, pane):
        return self._right_frame if pane == "right" else self._left_frame

    def _frame_page_children(self, frame):
        """Session pages in a frame (skip pane header bars)."""
        headers = {
            getattr(self, "_left_pane_header", None),
            getattr(self, "_right_pane_header", None),
        }
        return [c for c in frame.get_children() if c not in headers]

    def _detach_page(self, page):
        if page is None:
            return
        parent = page.get_parent()
        if parent is not None:
            parent.remove(page)

    def _show_row_in_pane(self, row, pane):
        """Put row.page as the content child of left or right frame."""
        if row is None or getattr(row, "page", None) is None:
            return
        if pane not in ("left", "right"):
            pane = "left"
        frame = self._frame_for_pane(pane)
        page = row.page
        page.set_hexpand(True)
        page.set_vexpand(True)
        page.set_halign(Gtk.Align.FILL)
        page.set_valign(Gtk.Align.FILL)
        # Clear other *pages* out of this frame (keep header)
        for child in self._frame_page_children(frame):
            if child is not page:
                frame.remove(child)
        parent = page.get_parent()
        if parent is frame:
            row._pane = pane
            if pane == "left":
                self._left_row = row
            elif pane == "right":
                self._right_row = row
            self._update_pane_headers()
            self._refresh_pane_badges()
            self._schedule_term_resize()
            self._sync_note_webviews()
            return
        if parent is not None:
            parent.remove(page)
        # If this page was the other pane's content, clear that pointer
        if pane == "left" and self._right_row is row:
            self._right_row = None
        if pane == "right" and getattr(self, "_left_row", None) is row:
            self._left_row = None
        frame.pack_start(page, True, True, 0)
        page.show_all()
        frame.show_all()
        row._pane = pane
        if pane == "left":
            self._left_row = row
        elif pane == "right":
            self._right_row = row
        self._update_pane_headers()
        self._refresh_pane_badges()
        self._schedule_term_resize()
        self._sync_note_webviews()

    def _swap_panes(self):
        """Exchange the sessions shown in left and right panes."""
        if not self._split_on:
            return False
        left = getattr(self, "_left_row", None)
        right = self._right_row
        if left is None or right is None:
            return False
        if getattr(left, "page", None) is None or getattr(right, "page", None) is None:
            return False
        # Detach both first so reparent never sees dual occupancy
        self._detach_page(left.page)
        self._detach_page(right.page)
        self._left_row = None
        self._right_row = None
        # Swap: old right → left, old left → right
        self._show_row_in_pane(right, "left")
        self._show_row_in_pane(left, "right")
        # Keep focus on the same physical side (content under the cursor swaps)
        if self._focus_pane == "right":
            self._set_focus_pane("right")
            self._focus_row_content(self._right_row)
            self._sync_list_selection(self._right_row)
        else:
            self._set_focus_pane("left")
            self._focus_row_content(self._left_row)
            self._sync_list_selection(self._left_row)
        if self._left_row is not None:
            self.set_title(f"{self._left_row.session_label} — tabit")
        self._refresh_pane_badges()
        self._save_split_settings()
        return True

    def _mark_ai_viewed(self, row):
        """Clear sticky ✔ when the session is shown in either pane."""
        if row is None or not _is_ai_icon(getattr(row, "icon_name", None)):
            return
        # Shown is shown, however it got there: a popup about a tab now
        # on screen has been answered. This is the one place every pane
        # that displays a tab passes through, so pinning one to the
        # right pane is covered too -- that path never reaches the
        # row-selection handler.
        self._clear_toasts_for(row)
        as_ = self._agent_status_mod()
        disp = getattr(row, "_agent_display", None)
        if as_ is not None and disp is not None:
            row._agent_display = as_.note_tab_selected(disp)
        else:
            row._agent_had_busy_turn = False
            row._agent_unseen_output = False
        self._update_agent_status(row)

    def _schedule_term_resize(self):
        """After paned drag / split toggle, force VTE to recompute columns."""
        src = getattr(self, "_term_resize_src", None)
        if src is not None:
            GLib.source_remove(src)
            self._term_resize_src = None

        def fire():
            self._term_resize_src = None
            self._refresh_visible_terms_size()
            return False

        self._term_resize_src = GLib.idle_add(fire)

    def _refresh_visible_terms_size(self):
        """Force VTE grid to match the frame allocation."""
        for frame in (self._left_frame, self._right_frame):
            try:
                frame.queue_resize()
            except Exception:
                pass
            for page in self._frame_page_children(frame):
                try:
                    page.set_hexpand(True)
                    page.set_vexpand(True)
                    page.queue_resize()
                except Exception:
                    pass
        for row in self._session_rows():
            term = getattr(row, "term", None)
            page = getattr(row, "page", None)
            if term is None or page is None:
                continue
            if page.get_parent() not in (self._left_frame, self._right_frame):
                continue
            try:
                term.set_size_request(1, 1)
                try:
                    term.set_rewrap_on_resize(True)
                except Exception:
                    pass
                term.queue_resize()
                alloc = term.get_allocation()
                cw = term.get_char_width()
                ch = term.get_char_height()
                if (alloc.width > 10 and alloc.height > 10
                        and cw > 0 and ch > 0):
                    cols = max(2, (alloc.width - 2) // cw)
                    rows = max(1, (alloc.height - 2) // ch)
                    term.set_size(cols, rows)
                term.queue_draw()
            except Exception:
                pass
        try:
            self.split_paned.queue_resize()
        except Exception:
            pass

    def _show_right_pane(self):
        self._split_on = True
        self._right_frame.set_no_show_all(False)
        self._right_frame.set_hexpand(True)
        self._right_frame.set_vexpand(True)
        self._apply_sidebar_layout()
        self._update_pane_headers()
        self._refresh_pane_badges()
        GLib.timeout_add(50, lambda: (self._refresh_visible_terms_size() or False))
        GLib.timeout_add(150, lambda: (self._refresh_visible_terms_size() or False))

    def _hide_right_pane(self):
        self._split_on = False
        # Detach right *pages* only (keep header widget)
        for child in self._frame_page_children(self._right_frame):
            self._right_frame.remove(child)
        self._right_frame.set_no_show_all(True)
        self._right_frame.hide()
        self._set_focus_pane("left")
        self._apply_sidebar_layout()
        self._update_pane_headers()
        self._refresh_pane_badges()
        self._schedule_term_resize()
        self._sync_note_webviews()

    def _unsplit(self, focus_row=None):
        """Drop right pane; show focus_row (or current left/selection) on left."""
        right = self._right_row
        if right is not None:
            self._right_row = None
        self._hide_right_pane()
        self._refresh_pane_badges()
        self._save_split_settings()
        target = focus_row
        if target is None or target.get_parent() is None:
            target = getattr(self, "_left_row", None) or self.listbox.get_selected_row()
        if (target is not None
                and getattr(target, "kind", None) != "group_header"
                and getattr(target, "page", None) is not None):
            self._show_row_in_pane(target, "left")
            self.set_title(f"{target.session_label} — tabit")
            self._mark_ai_viewed(target)
            self._set_focus_pane("left")
            self._focus_row_content(target)

    def _pin_row_to_right(self, row):
        """Pin session to the secondary (right) pane; open split if needed."""
        if row is None or getattr(row, "kind", None) == "group_header":
            return False
        if getattr(row, "page", None) is None:
            return False
        sessions = self._session_rows()
        others = [r for r in sessions if r is not row]
        if not others:
            return False
        if self._right_row is row:
            self._set_focus_pane("right")
            self._focus_row_content(row)
            return True
        # Keep the existing left session whenever possible. Old bug: when list
        # selection was already `row` (nav onto right), we fell through to
        # others[0] and reset the left pane to the first tab every time.
        left = getattr(self, "_left_row", None)
        if left is row or left is None or left.get_parent() is None:
            left_cand = next((r for r in others if r is not row), None)
            if left_cand is None:
                return False
            saved_nav = getattr(self, "_nav_pane", None)
            self._nav_pane = "left"
            try:
                self._show_row_in_pane(left_cand, "left")
            finally:
                self._nav_pane = saved_nav
        else:
            # Ensure left page is still attached (may have been unparented)
            if getattr(left, "page", None) is not None:
                if left.page.get_parent() is not self._left_frame:
                    self._show_row_in_pane(left, "left")

        self._show_right_pane()
        self._show_row_in_pane(row, "right")
        self._right_row = row
        self._mark_ai_viewed(row)
        self._set_focus_pane("right")
        self._focus_row_content(row)
        self._refresh_pane_badges()
        self._save_split_settings()
        return True

    def _toggle_split(self):
        if self._split_on and self._right_row is not None:
            self._unsplit(focus_row=self.listbox.get_selected_row())
            return True
        # Open split: pin the next session after selection (or first other)
        row = self.listbox.get_selected_row()
        if row is None or getattr(row, "kind", None) == "group_header":
            sessions = self._session_rows()
            if len(sessions) < 2:
                return False
            return self._pin_row_to_right(sessions[1])
        sessions = self._session_rows()
        if len(sessions) < 2:
            return False
        try:
            i = sessions.index(row)
        except ValueError:
            i = 0
        other = sessions[(i + 1) % len(sessions)]
        if other is row:
            return False
        return self._pin_row_to_right(other)

    def _sync_list_selection(self, row):
        """Move list highlight to row without changing pane contents."""
        if row is None or row.get_parent() is None:
            return
        self._list_sync_only = True
        try:
            if self.listbox.get_selected_row() is not row:
                self.listbox.select_row(row)
            GLib.timeout_add(50, self._scroll_to_row, row)
        finally:
            self._list_sync_only = False

    # --- last-tab jump -----------------------------------------------------

    @staticmethod
    def _held_mods():
        """Modifiers physically down now, however we lost the events.

        Read live rather than assuming Ctrl: the navigation shortcuts are
        user-editable, so the key being held through a gesture is whatever
        keys.json binds them to.
        """
        try:
            km = Gdk.Keymap.get_for_display(Gdk.Display.get_default())
            return km.get_modifier_state() & MOD_MASK
        except Exception:
            return 0

    @staticmethod
    def _live_row(row):
        """The row, or None once its tab has been closed."""
        return row if row is not None and row.get_parent() is not None else None

    def _cancel_tab_dwell(self):
        if self._dwell_src is not None:
            GLib.source_remove(self._dwell_src)
            self._dwell_src = None
        self._dwell_row = None
        self._dwell_mods = 0
        self._dwell_elapsed = False

    def _start_tab_dwell(self, row):
        """Begin timing whether this tab is being stayed on."""
        self._cancel_tab_dwell()
        if row is None or row is self._dwelt_row:
            return  # already the settled tab; nothing to promote
        self._dwell_row = row
        # Whatever is held right now is this gesture's modifier, so holding
        # it through several presses stays one gesture whatever it is bound to.
        self._dwell_mods = self._held_mods()
        self._dwell_src = GLib.timeout_add(TAB_DWELL_MS, self._tab_dwell_done)

    def _tab_dwell_done(self):
        self._dwell_src = None
        self._dwell_elapsed = True
        self._commit_tab_dwell()
        return False

    def _commit_tab_dwell(self, ignore_mods=False):
        """Promote the candidate once both the timer and the keys are done.

        ignore_mods ends the gesture regardless: a key held while the window
        is losing focus is released somewhere else, so the release event
        never arrives here and the candidate would wait for ever.
        """
        row = self._live_row(self._dwell_row)
        if row is None or not self._dwell_elapsed:
            if self._dwell_row is not None and row is None:
                self._cancel_tab_dwell()  # the candidate tab was closed
            return
        if not ignore_mods and self._dwell_mods and (
                self._held_mods() & self._dwell_mods):
            return  # mid-gesture; _on_window_key_release will call back
        # A closed tab cannot be jumped to, so it must not displace the one
        # before it as the target.
        self._prev_dwelt_row = (self._live_row(self._dwelt_row)
                                or self._live_row(self._prev_dwelt_row))
        self._dwelt_row = row
        self._cancel_tab_dwell()

    def _on_window_focus_out(self, _w, _event):
        self._commit_tab_dwell(ignore_mods=True)
        return False

    _MOD_KEY_NAMES = ("control_l", "control_r", "shift_l", "shift_r",
                      "alt_l", "alt_r", "super_l", "super_r",
                      "meta_l", "meta_r")

    def _on_window_key_release(self, _w, event):
        """Letting go of a modifier can end a navigation gesture."""
        name = (Gdk.keyval_name(event.keyval) or "").lower()
        if name in self._MOD_KEY_NAMES:
            self._commit_tab_dwell()
        return False

    def _jump_to_last_tab(self):
        """Ctrl+Tab with no split: back to the last tab stayed on."""
        if self._dwell_row is not None:
            # Still waiting out its dwell, so this is the tab being shown:
            # go back to the last committed one, not the one before that.
            target, came_from = self._dwelt_row, self._dwell_row
        else:
            target, came_from = self._prev_dwelt_row, self._dwelt_row
        row = self._live_row(target)
        if row is None:
            self._prev_dwelt_row = self._live_row(self._prev_dwelt_row)
            return False
        # The jump is itself the switch, so swap now rather than wait out a
        # dwell — pressing again has to come straight back.
        self._dwelt_row = row
        self._prev_dwelt_row = self._live_row(came_from)
        self._cancel_tab_dwell()
        self.listbox.select_row(row)
        GLib.timeout_add(50, self._scroll_to_row, row)
        return True

    def _focus_other_pane(self):
        if not self._split_on or self._right_row is None:
            return False
        if self._focus_pane == "left":
            self._set_focus_pane("right")
            self._focus_row_content(self._right_row)
            self._sync_list_selection(self._right_row)
        else:
            left = getattr(self, "_left_row", None)
            if left is None:
                sel = self.listbox.get_selected_row()
                if sel is not None and getattr(sel, "kind", None) != "group_header":
                    left = sel
            self._set_focus_pane("left")
            if left is not None:
                self._focus_row_content(left)
                self._sync_list_selection(left)
        return True

    def _navigate_session(self, delta):
        """Ctrl+PageUp/Down: walk visible list (sessions + group headers).

        - Group headers are selectable (rename / Enter to expand-collapse).
        - Session rows update the *focused* pane (left or right).
        - Anchor is the focused pane's session (or list selection on a header),
          not whatever tab the other pane last selected in the list.
        """
        pane = ("right" if (self._split_on and self._focus_pane == "right")
                else "left")
        other = None
        if self._split_on:
            other = (self._right_row if pane == "left"
                     else getattr(self, "_left_row", None))

        # Anchor: prefer list selection when it is a group header (so we can
        # step from header → next tab). Otherwise use the pane's remembered row.
        sel = self.listbox.get_selected_row()
        if sel is not None and getattr(sel, "kind", None) == "group_header":
            current = sel
        elif pane == "right":
            current = self._right_row or sel
        else:
            current = getattr(self, "_left_row", None) or sel

        all_items = sorted(
            self.listbox.get_children(),
            key=lambda r: getattr(r, "_order", 9999))
        rows = [r for r in all_items
                if r.get_visible() or r is current]
        if not rows:
            return True

        if current in rows:
            i = rows.index(current)
        else:
            i = 0 if delta > 0 else len(rows) - 1

        n = len(rows)
        target = None
        for step in range(1, n + 1):
            j = (i + delta * step) % n
            cand = rows[j]
            if getattr(cand, "kind", None) == "group_header":
                target = cand
                break
            if cand is other:
                continue  # skip session shown in the other pane
            target = cand
            break
        if target is None:
            return True

        if getattr(target, "kind", None) == "group_header":
            # Land on header only — no expand, no pane change
            self._nav_pane = None
            if self.listbox.get_selected_row() is not target:
                self.listbox.select_row(target)
            else:
                self.listbox.grab_focus()
                GLib.timeout_add(50, self._scroll_to_row, target)
            return True

        self._nav_pane = pane
        try:
            prev_sel = self.listbox.get_selected_row()
            self.listbox.select_row(target)
            if prev_sel is target:
                self._on_row_selected(self.listbox, target)
        finally:
            self._nav_pane = None
        return True

    def _close_content_pane(self, pane):
        """Header [x]: close that pane of the split (session tabs stay in list)."""
        if not self._split_on:
            return
        if pane == "right":
            # Keep left fullscreen
            keep = getattr(self, "_left_row", None) or self.listbox.get_selected_row()
            if keep is self._right_row:
                keep = next(
                    (r for r in self._session_rows() if r is not self._right_row),
                    keep)
            self._unsplit(focus_row=keep)
            return
        if pane == "left":
            # Promote right → left fullscreen
            right = self._right_row
            if right is None:
                return
            self._unsplit(focus_row=right)
            if right.get_parent() is not None:
                self.listbox.select_row(right)
            return

    def _set_focus_pane(self, which):
        prev = getattr(self, "_focus_pane", "left")
        self._focus_pane = which if which in ("left", "right") else "left"
        lf = getattr(self, "_left_frame", None)
        rf = getattr(self, "_right_frame", None)
        if lf is not None:
            ctx = lf.get_style_context()
            if self._focus_pane == "left":
                ctx.add_class("pane-focused")
            else:
                ctx.remove_class("pane-focused")
        if rf is not None:
            ctx = rf.get_style_context()
            if self._focus_pane == "right" and self._split_on:
                ctx.add_class("pane-focused")
            else:
                ctx.remove_class("pane-focused")
        self._update_pane_headers()
        # Keep tab list selection on the session shown in the focused pane
        if (self._split_on and prev != self._focus_pane
                and not getattr(self, "_list_sync_only", False)
                and not getattr(self, "_nav_pane", None)):
            if self._focus_pane == "right" and self._right_row is not None:
                self._sync_list_selection(self._right_row)
            elif self._focus_pane == "left":
                left = getattr(self, "_left_row", None)
                if left is not None:
                    self._sync_list_selection(left)

    def _on_window_set_focus(self, _win, widget):
        if widget is None:
            return
        w = widget
        for _ in range(24):
            if w is None:
                break
            if w is self._right_frame:
                self._set_focus_pane("right")
                return
            if w is self._left_frame:
                self._set_focus_pane("left")
                return
            try:
                w = w.get_parent()
            except Exception:
                break

    def _on_split_paned_released(self, *_a):
        if self._split_on:
            self._save_split_settings()
        return False

    def _on_sidebar_paned_released(self, *_a):
        self._save_sidebar_geometry()
        return False

    def _effective_sidebar_position(self):
        """left | right | center — center only when content split is active."""
        pos = getattr(self, "_sidebar_position", None) or "left"
        if pos not in ("left", "right", "center"):
            pos = "left"
        if pos == "center" and not self._split_on:
            return "left"
        return pos

    @staticmethod
    def _handle_size(paned):
        """Width of a paned divider, so positions can be added up exactly.

        Measure the real gap when the paned is already on screen — the
        handle-size style property reports the thin default and would make
        every re-apply lose a pixel off the tab list.
        """
        try:
            gap = paned.get_allocated_width() - sum(
                c.get_allocated_width() for c in paned.get_children())
            if 0 < gap < 40:
                return gap
        except Exception:
            pass
        try:
            return int(paned.style_get_property("handle-size") or 5)
        except Exception:
            return 5

    @staticmethod
    def _clear_paned(paned):
        if paned is None:
            return
        for child in list(paned.get_children()):
            paned.remove(child)

    def _unparent_layout_widgets(self):
        for w in (
            getattr(self, "sidebar", None),
            getattr(self, "_left_frame", None),
            getattr(self, "_right_frame", None),
            getattr(self, "split_paned", None),
            getattr(self, "_center_paned", None),
        ):
            if w is None:
                continue
            parent = w.get_parent()
            if parent is not None:
                parent.remove(w)

    def _apply_sidebar_layout(self):
        """Repack sidebar + content for left / right / center placement.

        Single pane: left or right only (center falls back to left).
        Split: left = list|L|R, right = L|R|list, center = L|list|R.
        """
        if not getattr(self, "_paned", None) or not getattr(self, "sidebar", None):
            return
        pos = self._effective_sidebar_position()
        sw = int(self._load_settings().get("sidebar_width", SIDEBAR_WIDTH) or SIDEBAR_WIDTH)
        sw = max(140, min(600, sw))
        split_pos = int(self._load_settings().get("split_pos") or 0)

        self._unparent_layout_widgets()
        self._clear_paned(self._paned)
        self._clear_paned(self.split_paned)
        self._clear_paned(self._center_paned)

        sctx = self.sidebar.get_style_context()
        for c in ("sidebar-on-right", "sidebar-on-center"):
            sctx.remove_class(c)
        if pos == "right":
            sctx.add_class("sidebar-on-right")
        elif pos == "center":
            sctx.add_class("sidebar-on-center")

        # Outer paned is a content divider only in center split (L | list+R).
        # Otherwise it is the list edge — keep the thin default handle.
        pctx = self._paned.get_style_context()
        if self._split_on and pos == "center":
            pctx.add_class("content-split")
            self._paned.set_wide_handle(True)
        else:
            pctx.remove_class("content-split")
            self._paned.set_wide_handle(False)

        if self._split_on:
            self._right_frame.set_no_show_all(False)
            self._right_frame.show()
            if pos == "center":
                # (L | list) | R. Nesting matters: a Gtk.Paned keeps child1's
                # width and lets child2 take the change, so the tab list (child2
                # of the inner paned, child1 side of the outer handle) is the
                # only column both handles touch. Dragging one handle then moves
                # that boundary alone — the far pane keeps its width, and the L
                # and R window edges never move.
                self._center_paned.pack1(self._left_frame, False, False)
                self._center_paned.pack2(self.sidebar, True, False)
                self._paned.pack1(self._center_paned, False, False)
                self._paned.pack2(self._right_frame, True, False)
            elif pos == "right":
                # (L | R) | list — the list edge is R's boundary, so R takes
                # the change and L keeps its width (same rule as center).
                self.split_paned.pack1(self._left_frame, False, False)
                self.split_paned.pack2(self._right_frame, True, False)
                self._paned.pack1(self.split_paned, True, False)
                self._paned.pack2(self.sidebar, False, False)
            else:
                # list | (L | R) — here the list edge is L's boundary
                self.split_paned.pack1(self._left_frame, True, False)
                self.split_paned.pack2(self._right_frame, False, False)
                self._paned.pack1(self.sidebar, False, False)
                self._paned.pack2(self.split_paned, True, False)
        else:
            # single content: only left frame
            if pos == "right":
                self._paned.pack1(self._left_frame, True, False)
                self._paned.pack2(self.sidebar, False, False)
            else:
                self._paned.pack1(self.sidebar, False, False)
                self._paned.pack2(self._left_frame, True, False)

        self._paned.show_all()
        if self._split_on:
            self._update_pane_headers()
        else:
            self._right_frame.hide()

        def place():
            try:
                total = max(1, self._paned.get_allocated_width())
            except Exception:
                total = 1100
            if self._split_on and pos == "center":
                # (L | list) | R: inner divider = left width, outer = L + list
                content = max(200, total - sw)
                left_w = split_pos if 40 < split_pos < content - 40 else content // 2
                self._center_paned.set_position(left_w)
                self._paned.set_position(
                    left_w + sw + self._handle_size(self._center_paned))
            elif self._split_on and pos == "right":
                content = max(200, total - sw)
                self._paned.set_position(content)
                self.split_paned.set_position(
                    split_pos if 40 < split_pos < content - 40 else content // 2)
            elif self._split_on:  # left
                self._paned.set_position(sw)
                content = max(200, total - sw)
                self.split_paned.set_position(
                    split_pos if 40 < split_pos < content - 40 else content // 2)
            elif pos == "right":
                self._paned.set_position(max(200, total - sw))
            else:
                self._paned.set_position(sw)
            self._schedule_term_resize()
            return False

        GLib.idle_add(place)
        GLib.timeout_add(80, place)

    def _on_outer_position(self, *_a):
        self._clamp_center_split()
        self._schedule_term_resize()

    def _make_list_header(self, text):
        """The tab list title, doubling as the grip for moving the list."""
        hdr = Gtk.EventBox()
        hdr.add(self._section(text))
        self._connect_grip(hdr, "list")
        self._list_header = hdr
        return hdr

    def _connect_grip(self, widget, which):
        """Make a header bar drag its column sideways when it is the middle one."""
        widget.add_events(Gdk.EventMask.BUTTON_PRESS_MASK
                          | Gdk.EventMask.BUTTON_RELEASE_MASK
                          | Gdk.EventMask.BUTTON1_MOTION_MASK
                          | Gdk.EventMask.ENTER_NOTIFY_MASK
                          | Gdk.EventMask.LEAVE_NOTIFY_MASK)
        widget.connect("button-press-event", self._on_grip_press, which)
        widget.connect("motion-notify-event", self._on_grip_motion, which)
        widget.connect("button-release-event", self._on_grip_release, which)
        widget.connect("enter-notify-event", self._on_grip_cross, which, True)
        widget.connect("leave-notify-event", self._on_grip_cross, which, False)

    def _middle_column(self):
        """Which of the three columns sits between the other two.

        Only that one can be nudged sideways — the outer two are pinned to the
        window edges. Returns "list", "left", "right", or None when the split
        is off and there is no middle at all.
        """
        if not self._split_on or self._right_row is None:
            return None
        pos = self._effective_sidebar_position()
        if pos == "center":
            return "list"          # left pane | list | right pane
        if pos == "left":
            return "left"          # list | left pane | right pane
        return "right"             # left pane | right pane | list

    def _on_grip_press(self, _w, event, which):
        if event.button != 1 or self._middle_column() != which:
            return False
        width = (self.sidebar if which == "list"
                 else self._left_frame if which == "left"
                 else self._right_frame).get_allocated_width()
        self._grip_drag = {
            "which": which, "x0": event.x_root, "moved": False, "width": width,
            "outer0": self._paned.get_position(),
            "inner0": self._center_paned.get_position(),
            "split0": self.split_paned.get_position(),
            "flags": None,
        }
        if which != "list":
            # A sliding pane sets the split position on every step, so stop the
            # paned from re-distributing that value when its own width changes
            # — with child1 resizable GTK adds the delta on top and the middle
            # pane drifts instead of keeping its width.
            self._grip_drag["flags"] = self._split_resize_flags()
            self._split_resize_flags(False, True)
        return False

    def _split_resize_flags(self, c1=None, c2=None):
        """Read (no args) or set which content-split child follows a width change."""
        kids = self.split_paned.get_children()
        if len(kids) != 2:
            return None
        if c1 is None:
            return (self.split_paned.child_get_property(kids[0], "resize"),
                    self.split_paned.child_get_property(kids[1], "resize"))
        self.split_paned.child_set_property(kids[0], "resize", c1)
        self.split_paned.child_set_property(kids[1], "resize", c2)
        return None

    def _on_grip_motion(self, _w, event, which):
        d = getattr(self, "_grip_drag", None)
        if not d or d["which"] != which:
            return False
        dx = int(event.x_root - d["x0"])
        if not d["moved"]:
            if abs(dx) < 3:  # let a plain click stay a click
                return False
            d["moved"] = True
        self._slide_middle(d, dx)
        return True

    def _on_grip_release(self, _w, _event, which):
        d = getattr(self, "_grip_drag", None)
        self._grip_drag = None
        if not d:
            return False
        if d["flags"]:
            self._split_resize_flags(*d["flags"])
        if d["which"] != which or not d["moved"]:
            return False
        self._save_sidebar_geometry()
        self._save_split_settings()
        self._schedule_term_resize()
        return True

    def _on_grip_cross(self, widget, _event, which, entering):
        """Resize cursor only while this header really is the middle column."""
        active = bool(entering) and self._middle_column() == which
        gwin = widget.get_window()
        if gwin is not None:
            cursor = None
            if active:
                try:
                    cursor = Gdk.Cursor.new_from_name(gwin.get_display(),
                                                      "col-resize")
                except Exception:
                    cursor = None
            gwin.set_cursor(cursor)
        if which == "list":
            widget.set_tooltip_text(
                "Drag sideways to move the tab list" if active else None)
        return False

    def _slide_middle(self, d, dx):
        """Move the middle column by dx, keeping its width.

        Both of its dividers move together, so the two neighbours trade width
        and the outer edges stay put. Stops as soon as either neighbour is at
        its minimum — the same rule the divider drags follow.
        """
        total = self._paned.get_allocated_width()
        ho = self._handle_size(self._paned)
        left_min = self._left_frame.get_preferred_width()[0]
        right_min = self._right_frame.get_preferred_width()[0]
        list_min = self.sidebar.get_preferred_width()[0]
        if d["which"] == "list":
            # left pane | [list] | right pane — inner divider is the left width
            hi = self._handle_size(self._center_paned)
            room = total - ho - hi - d["width"] - right_min
            if room < left_min:
                return
            left = max(left_min, min(d["inner0"] + dx, room))
            # Inner first: the outer clamp reads the new left width from it.
            self._center_paned.set_position(left)
            self._paned.set_position(left + hi + d["width"])
            return
        hs = self._handle_size(self.split_paned)
        if d["which"] == "left":
            # list | [left pane] | right pane — outer divider is the list width
            room = total - ho - hs - d["width"] - right_min
            if room < list_min:
                return
            list_w = max(list_min, min(d["outer0"] + dx, room))
            self._paned.set_position(list_w)
            self.split_paned.set_position(d["split0"])   # keep the pane width
        else:
            # left pane | [right pane] | list — split divider is the left width
            room = total - ho - hs - d["width"] - list_min
            if room < left_min:
                return
            left = max(left_min, min(d["split0"] + dx, room))
            self.split_paned.set_position(left)
            self._paned.set_position(left + hs + d["width"])

    def _clamp_center_split(self):
        """Stop the list|right handle where the tab list reaches its minimum.

        Gtk.Paned would keep going and take the rest out of the left pane, so
        hold the divider at the point where the list can shrink no further —
        a handle never moves the boundary on the far side of the list.
        """
        if self._clamping or not self._split_on:
            return
        if self._effective_sidebar_position() != "center":
            return
        try:
            left_w = self._center_paned.get_position()
            list_min = self.sidebar.get_preferred_width()[0]
            floor = left_w + self._handle_size(self._center_paned) + list_min
            if self._paned.get_position() >= floor:
                return
            # A window too narrow for the whole floor is GTK's call, not ours
            room = (self._paned.get_allocated_width()
                    - self._handle_size(self._paned)
                    - self._right_frame.get_preferred_width()[0])
            if floor > room:
                return
        except Exception:
            return
        self._clamping = True
        try:
            self._paned.set_position(floor)
        finally:
            self._clamping = False

    def _center_widths(self):
        """Left pane and tab list widths for the centered split, from the real
        allocation. Reading the paned position instead would save whatever it
        held before the first layout pass — the split can be switched on before
        the panes are placed, and that stale number came back as the width."""
        try:
            lw = self._left_frame.get_allocated_width()
            sb = self.sidebar.get_allocated_width()
        except Exception:
            return {}
        if lw < 40 or sb < 40:
            return {}  # not laid out yet; keep what is on disk
        return {"split_pos": lw, "sidebar_width": max(140, sb)}

    def _save_sidebar_geometry(self):
        """Persist sidebar width depending on list placement."""
        try:
            total = self._paned.get_allocated_width()
            pos = self._paned.get_position()
        except Exception:
            return
        layout = self._effective_sidebar_position()
        data = {}
        if layout == "left":
            data["sidebar_width"] = max(140, pos)
        elif layout == "right":
            data["sidebar_width"] = max(140, total - pos)
        elif layout == "center":
            data.update(self._center_widths())
        if self._split_on and layout in ("left", "right"):
            try:
                data["split_pos"] = max(80, self.split_paned.get_position())
            except Exception:
                pass
        if data:
            self._save_settings(data)

    def _save_split_settings(self):
        right = self._right_row
        data = {
            "split_enabled": bool(self._split_on and right is not None),
            "split_pos": int(self.split_paned.get_position())
            if self._split_on and self._effective_sidebar_position() != "center"
            else int(self._load_settings().get("split_pos") or 0),
            "split_right_label": (
                getattr(right, "title_text", "") or "") if right else "",
            "split_right_sub": (
                getattr(right, "sub_text", "") or "") if right else "",
            "split_right_icon": (
                getattr(right, "icon_name", "") or "") if right else "",
        }
        if self._split_on and self._effective_sidebar_position() == "center":
            data.update(self._center_widths())
        self._save_settings(data)

    def _restore_split_from_settings(self):
        s = self._load_settings()
        if not s.get("split_enabled"):
            return False
        lab = s.get("split_right_label") or ""
        sub = s.get("split_right_sub") or ""
        icon = s.get("split_right_icon") or ""
        match = None
        for r in self._session_rows():
            if (getattr(r, "title_text", None) or "") != lab:
                continue
            if icon and getattr(r, "icon_name", None) != icon:
                continue
            if sub and (getattr(r, "sub_text", None) or "") != sub:
                continue
            match = r
            break
        if match is None:
            return False
        selected = self.listbox.get_selected_row()
        if selected is match:
            # ensure primary is someone else
            for r in self._session_rows():
                if r is not match:
                    self.listbox.select_row(r)
                    break
        self._pin_row_to_right(match)
        return False  # idle_add once

    def _scroll_to_row(self, row):
        if row is None or not hasattr(self, "sidebar_scroll"):
            return False
        if row.get_parent() is None:
            return False
        adj = self.sidebar_scroll.get_vadjustment()
        if not adj:
            return False
        alloc = row.get_allocation()
        row_y = alloc.y
        row_h = alloc.height
        if row_h <= 1:
            return False
        value = adj.get_value()
        page_size = adj.get_page_size()
        if page_size <= 1:
            return False
        if row_y < value:
            adj.set_value(max(0, row_y - 4))
        elif row_y + row_h > value + page_size:
            adj.set_value(min(adj.get_upper() - page_size, row_y + row_h - page_size + 4))
        return False

    def _toggle_mark(self, row):
        ctx = row.get_style_context()
        if row in self._marked:
            self._marked.discard(row)
            ctx.remove_class("marked")
        else:
            self._marked.add(row)
            ctx.add_class("marked")

    def _clear_marks(self):
        for r in self._marked:
            r.get_style_context().remove_class("marked")
        self._marked.clear()

    def _group_marked(self):
        rows = [r for r in self._marked if r.get_parent() is not None]
        if not rows:
            return
        # reuse an existing group color among the marked rows, else a new one
        color = next((r.group_color for r in rows
                      if getattr(r, "group_color", None)), None) \
            or self._new_group_color()
        for r in rows:
            self._apply_group(r, color)
        self._clear_marks()
        self._relayout()
        self._save_sessions()

    def _on_tab_button(self, _hit, event, row):
        """EventBox on each tab: Ctrl+click mark, Alt+click pin right,
        double-click rename, right-click menu."""
        if (event.button == 1 and event.type == Gdk.EventType.BUTTON_PRESS
                and (event.state & Gdk.ModifierType.CONTROL_MASK)):
            self._toggle_mark(row)  # multi-select for a group action
            return True
        # Alt+click: pin to right pane (Ctrl is already used for multi-mark)
        if (event.button == 1 and event.type == Gdk.EventType.BUTTON_PRESS
                and (event.state & Gdk.ModifierType.MOD1_MASK)
                and getattr(row, "kind", None) != "group_header"):
            self._pin_row_to_right(row)
            return True
        if event.button == 1 and event.type == Gdk.EventType.DOUBLE_BUTTON_PRESS:
            self.listbox.select_row(row)
            # defer so ListBox finishes its own click handling first
            GLib.idle_add(self._rename_session, row)
            return True
        if event.button == 3 and event.type == Gdk.EventType.BUTTON_PRESS:
            menu = Gtk.Menu()
            if self._marked:
                # act on the Ctrl+clicked selection, keep the marks intact
                if row not in self._marked:
                    self._toggle_mark(row)
                n = len(self._marked)
                grp = Gtk.MenuItem(label=f"Add {n} selected tabs to a group")
                grp.connect("activate", lambda *_: self._group_marked())
                menu.append(grp)
                clr = Gtk.MenuItem(label="Clear selection")
                clr.connect("activate", lambda *_: self._clear_marks())
                menu.append(clr)
            else:
                self.listbox.select_row(row)
                item = Gtk.MenuItem(label="Rename…")
                item.connect("activate", lambda *_: self._rename_session(row))
                menu.append(item)
                if getattr(row, "kind", None) != "group_header":
                    if self._right_row is row:
                        unpin = Gtk.MenuItem(label="Close right pane")
                        unpin.connect(
                            "activate",
                            lambda *_: self._unsplit(
                                focus_row=self.listbox.get_selected_row()))
                        menu.append(unpin)
                    else:
                        pin = Gtk.MenuItem(label="Open in right pane")
                        pin.connect(
                            "activate",
                            lambda *_, r=row: self._pin_row_to_right(r))
                        menu.append(pin)
                    if (self._split_on and self._right_row is not None
                            and getattr(self, "_left_row", None) is not None):
                        swap = Gtk.MenuItem(label="Swap left/right panes")
                        swap.connect(
                            "activate", lambda *_: self._swap_panes())
                        menu.append(swap)
                if _is_ai_icon(getattr(row, "icon_name", None)):
                    if getattr(row, "dead", False):
                        wake_it = Gtk.MenuItem(label="Resume tab")
                        wake_it.connect("activate",
                                        lambda *_, r=row: self._ai_wake(r))
                        menu.append(wake_it)
                    bg_items = self._agent_hook_bg_items(row)
                    if bg_items:
                        bg_menu = Gtk.Menu()
                        bg_root = Gtk.MenuItem(label="Background tasks (%d)" % len(bg_items))
                        bg_root.set_submenu(bg_menu)
                        for it in bg_items:
                            desc = it.get("description") or it.get("command") or it.get("label") or it["id"]
                            if len(desc) > 55:
                                desc = desc[:54] + "…"
                            if it.get("stoppable"):
                                tag = ("server " + ",".join(f":{p}" for p in it["ports"])
                                       if it.get("server") else it.get("type", "shell"))
                                item = Gtk.MenuItem(label=f"Stop · {tag} · {desc}")
                                tid = it["id"]
                                item.connect("activate",
                                             lambda *_, r=row, t=tid: self._stop_row_bg_task(r, t))
                            else:
                                item = Gtk.MenuItem(label=it.get("label") or desc)
                                item.set_sensitive(False)
                            bg_menu.append(item)
                        menu.append(bg_root)
                    tg_it = Gtk.MenuItem(
                        label="Telegram tasks…"
                        if not getattr(row, "tg_name", None)
                        else "Telegram tasks: %s…" % row.tg_name)
                    tg_it.connect("activate",
                                  lambda *_, r=row: self._tg_name_dialog(r))
                    menu.append(tg_it)
                group_item = Gtk.MenuItem(label="Group color")
                submenu = Gtk.Menu()
                used_colors = {getattr(r, "group_color", None) for r in self._session_rows()
                               if getattr(r, "group_color", None)}

                none_label = "✓ None" if getattr(row, "group_color", None) is None else "None"
                none_it = Gtk.MenuItem(label=none_label)
                none_it.connect("activate",
                                lambda *_: self._set_group(row, None))
                submenu.append(none_it)

                cur_color = getattr(row, "group_color", None)

                def add_color_item(target_menu, color):
                    gname = self._group_names.get(color, "")
                    base = _group_color_label(color)
                    label_text = base
                    if gname and gname.lower() != base.lower():
                        label_text = f"{base} ({gname})"
                    if color in used_colors:
                        label_text += "  [In use]"
                    if color == cur_color:
                        label_text = "✓ " + label_text
                    it = Gtk.MenuItem(label=label_text)
                    it.get_style_context().add_class("grp-menu-item")
                    it.get_style_context().add_class("grp-" + color)
                    it.connect("activate",
                               lambda _i, c=color: self._set_group(row, c))
                    target_menu.append(it)

                for color in GROUP_BASE_COLORS:
                    add_color_item(submenu, color)
                for color in GROUP_RGB_COLORS:
                    if color in used_colors or color == cur_color:
                        add_color_item(submenu, color)
                more_rgb = [c for c in GROUP_RGB_COLORS if c not in used_colors and c != cur_color]
                if more_rgb:
                    more_item = Gtk.MenuItem(label=f"More colors ({len(more_rgb)})")
                    more_sub = Gtk.Menu()
                    for color in more_rgb:
                        add_color_item(more_sub, color)
                    more_item.set_submenu(more_sub)
                    submenu.append(more_item)
                group_item.set_submenu(submenu)
                menu.append(group_item)
            menu.show_all()
            menu.popup_at_pointer(event)
            return True
        return False

    def _apply_group(self, row, color):
        """Set the row's group-color stripe (no persistence)."""
        ctx = row.group_bar.get_style_context()
        for c in GROUP_COLORS:
            ctx.remove_class("grp-" + c)
        row.group_color = color if color in GROUP_COLORS else None
        if row.group_color:
            ctx.add_class("grp-" + row.group_color)

    def _set_group(self, row, color):
        self._apply_group(row, color)
        if color in self._collapsed_groups:
            self._collapsed_groups.discard(color)
            self._save_collapsed_groups()
        self._relayout()
        self._save_sessions()

    def _cycle_group_color(self, row):
        """Cycle/change group color for either a tab or an entire group header while preserving group names."""
        if row is None:
            return

        kind = getattr(row, "kind", None)
        if kind == "group_header":
            old_color = getattr(row, "group_color", "red")
            new_color = self._new_group_color()
            if new_color == old_color:
                idx = GROUP_COLORS.index(old_color) if old_color in GROUP_COLORS else 0
                new_color = GROUP_COLORS[(idx + 1) % len(GROUP_COLORS)]

            # Preserve user-defined custom group name across color change
            if old_color in self._group_names:
                name = self._group_names.pop(old_color)
                self._group_names[new_color] = name
                self._save_group_names()

            # Preserve collapse state
            if old_color in self._collapsed_groups:
                self._collapsed_groups.remove(old_color)
                self._collapsed_groups.add(new_color)
                self._save_collapsed_groups()

            # Update color for all tab members of this group
            for r in self._session_rows():
                if getattr(r, "group_color", None) == old_color:
                    self._apply_group(r, new_color)

            self._relayout()
            self._save_sessions()

            # Refocus the updated group header row
            new_hdr = next((r for r in self.listbox.get_children()
                            if getattr(r, "kind", None) == "group_header" and getattr(r, "group_color", None) == new_color), None)
            if new_hdr:
                self.listbox.select_row(new_hdr)
                self._focus_row_content(new_hdr)
        else:
            old_color = getattr(row, "group_color", None)
            new_color = self._new_group_color()
            if new_color == old_color and old_color is not None:
                idx = GROUP_COLORS.index(old_color) if old_color in GROUP_COLORS else 0
                new_color = GROUP_COLORS[(idx + 1) % len(GROUP_COLORS)]

            # If this tab is the sole member of a named group, carry the name & collapse state over to the new color
            if old_color and old_color in self._group_names:
                old_members = [r for r in self._session_rows() if getattr(r, "group_color", None) == old_color]
                if len(old_members) == 1 and old_members[0] is row:
                    name = self._group_names.pop(old_color)
                    self._group_names[new_color] = name
                    self._save_group_names()

                    if old_color in self._collapsed_groups:
                        self._collapsed_groups.remove(old_color)
                        self._collapsed_groups.add(new_color)
                        self._save_collapsed_groups()

            self._set_group(row, new_color)
            self.listbox.select_row(row)
            self._focus_row_content(row)

    def _set_tab_name(self, row, name):
        """Show `name` as the tab's title (a note keeps its unsaved mark)."""
        if getattr(row, "kind", None) == "note":
            dirty = row.buffer.get_modified()
            row.title_text = name + (" *" if dirty else "")
            row.title_label.set_text(row.title_text)
        else:
            row.title_text = name
            row.title_label.set_text(name)
        shown = row.title_label.get_text()
        row.session_label = (f"{shown} {row.sub_text}"
                             if row.sub_text else shown)
        if self.listbox.get_selected_row() is row:
            self.set_title(f"{row.session_label} — tabit")

    def _rename_session(self, row=None):
        """Rename in a popover bubble anchored to the right of the tab."""
        row = row or self.listbox.get_selected_row()
        if row is None:
            return False
        initial = row.title_text
        if getattr(row, "kind", None) == "note" and initial.endswith(" *"):
            initial = initial[:-2]
        # one popover at a time
        old = getattr(self, "_rename_pop", None)
        if old is not None:
            old.popdown()

        pop = Gtk.Popover.new(row)
        pop.set_position(Gtk.PositionType.RIGHT)
        pop.set_modal(True)

        is_ai = _is_ai_icon(getattr(row, "icon_name", None))
        # Ask the argv, do not pattern-match it: a plain AI tab reads
        # `cd <path> || exit 1; exec cli`, so testing for " || " ticked the box
        # on every AI tab. Stripping the tries changes the argv only when the
        # tab really has them.
        has_resume = bool(
            is_ai and getattr(row, "argv", None) and len(row.argv) == 3
            and (self._ai_argv_plain(row.argv) != row.argv
                 # a new codex / agy tab whose id is not known yet
                 or getattr(row, "ai_hunt", False)))
        cur_session = (self._ai_tmux_unwrap(row.argv)[1]
                       if is_ai and getattr(row, "argv", None) else None)
        in_tmux = cur_session is not None

        vbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6, margin=8)
        hbox = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        entry = Gtk.Entry(text=initial, width_chars=18)
        ok = Gtk.Button(label="OK")
        ok.get_style_context().add_class("suggested-action")
        hbox.pack_start(entry, True, True, 0)
        hbox.pack_start(ok, False, False, 0)
        vbox.pack_start(hbox, True, True, 0)

        resume_chk = tmux_chk = acct_combo = None
        if is_ai:
            resume_chk = Gtk.CheckButton(label="Resume when tabit reopens")
            resume_chk.set_active(has_resume)
            resume_chk.set_tooltip_text(
                "Ticked: after tabit restarts, this tab continues its "
                "session. Unticked: it starts a new one.\n"
                "In tmux, a still-running agent is always reattached.")
            vbox.pack_start(resume_chk, False, False, 0)
            tmux_chk = Gtk.CheckButton(label="Run inside tmux session")
            tmux_chk.set_active(in_tmux)
            tmux_chk.set_tooltip_text(
                "Takes effect the next time this tab starts — the process "
                "running now stays where it is.\n"
                "Unticking leaves an existing tmux session running; close it "
                "from + tmux.")
            vbox.pack_start(tmux_chk, False, False, 0)
            # a Claude or Codex tab: go on with the same conversation under another login
            got_cli = self._ai_cli_path_of(getattr(row, "argv", None) or [])
            prog = os.path.basename(got_cli[0].rstrip("/")) if got_cli else ""
            accounts = self._ai_accounts(prog) if prog in ("claude", "codex") else []
            if accounts:
                acct_combo = Gtk.ComboBoxText()
                acct_combo.append("", "Account: Default")
                for acct_name, _c in accounts:
                    acct_combo.append(acct_name, f"Account: {acct_name}")
                acct_combo.set_active_id(self._ai_account_of(got_cli[0]) or "")
                acct_combo.set_tooltip_text(
                    f"Another account goes on with this conversation in this "
                    f"tab, now: {prog} restarts and resumes the same session.\n"
                    f"Not while {prog.capitalize()} is working or asking something.")
                vbox.pack_start(acct_combo, False, False, 0)

        # Group assignment inside Rename Popover
        cur_c = getattr(row, "group_color", None)
        color_box, selected_group = self._build_color_swatch_grid(cur_c, include_none=True)
        vbox.pack_start(color_box, False, False, 0)

        pop.add(vbox)
        vbox.show_all()
        self._rename_pop = pop

        def apply(*_a):
            name = entry.get_text().strip()
            target_color = selected_group[0]
            if getattr(row, "group_color", None) != target_color:
                self._set_group(row, target_color)
            # Only touch argv when a box actually changed: rebuilding from the
            # CLI list would throw away a session id chosen in +AI.
            want_tmux = tmux_chk.get_active() if tmux_chk is not None else False
            if (is_ai and resume_chk is not None
                    and (resume_chk.get_active() != has_resume
                         or want_tmux != in_tmux)
                    and getattr(row, "argv", None) and len(row.argv) == 3):
                # Edit the command itself, not the tmux wrapper around it
                inner_argv, _sess = self._ai_tmux_unwrap(row.argv)
                got = self._ai_cli_path_of(inner_argv)
                if got is not None:
                    cli_val, path_val = got

                    if resume_chk.get_active():
                        # keep whatever the tab already had (a session id from
                        # +AI survives here) when only the tmux box moved
                        if has_resume:
                            tries = self._ai_tries_of(inner_argv[2])
                        elif os.path.basename(
                                cli_val.rstrip("/")) in AI_SESSION_FILES:
                            # Same as a new tab: a plain start until the
                            # hunt knows its id, not another tab's session.
                            tries = []
                        else:
                            tries = None
                            for e in self._load_ai_clis():
                                if e["cli"] == cli_val:
                                    tries = e.get("try") or []
                                    break
                            if tries is None:
                                tries = list(DEFAULT_AI_TRY)
                    else:
                        tries = []

                    new_argv = self._ai_argv(
                        cli_val, path_val, tries,
                        bypass=self._ai_has_bypass(row.argv),
                        model=self._ai_model_of(row.argv),
                        effort=self._ai_effort_of(row.argv))
                    if want_tmux:
                        new_argv = self._ai_tmux_argv(
                            new_argv,
                            cur_session
                            or self._ai_tmux_session(
                                cli_val, path_val,
                                unique=not resume_chk.get_active()))
                    row.argv = new_argv
                    row.ai_hunt = resume_chk.get_active()
                    self._set_row_icon(
                        row, ICON_AI_TMUX if want_tmux else ICON_AI)
                    shown_path = self._ai_sub(path_val, cli_val)
                    if shown_path:
                        row.sub_text = shown_path
                        row.subtitle.set_text(shown_path)
                        row.subtitle.set_no_show_all(False)
                        row.subtitle.show()

            if acct_combo is not None:
                want = acct_combo.get_active_id() or ""
                now_cli = (self._ai_cli_path_of(row.argv) or ("",))[0]
                if want != (self._ai_account_of(now_cli) or ""):
                    why = self._ai_switch_account(row, want)
                    if why:
                        self._note_msg(Gtk.MessageType.WARNING,
                                       "Account not switched", why)
            if name:
                self._set_tab_name(row, name)
            self._save_sessions()
            pop.popdown()

        def on_key(_w, event):
            name = (Gdk.keyval_name(event.keyval) or "").lower()
            if name in ("return", "kp_enter"):
                apply()
                return True
            if name == "escape":
                pop.popdown()
                return True
            return False

        def on_closed(*_a):
            self._rename_pop = None
            if self.listbox.get_selected_row() is row:
                self._focus_row_content(row)

        entry.connect("activate", apply)
        entry.connect("key-press-event", on_key)
        ok.connect("clicked", apply)
        pop.connect("closed", on_closed)
        pop.popup()
        entry.grab_focus()
        entry.select_region(0, -1)
        return False  # for idle_add

    # --- add buttons --------------------------------------------------------

    def _focused_cwd(self):
        """Path of the currently selected tab: a terminal's live cwd, or a
        saved note's folder. None if unknown."""
        row = self.listbox.get_selected_row()
        if row is None:
            return None
        if getattr(row, "kind", None) == "term":
            return self._term_cwd(row)
        if getattr(row, "file_path", None):
            return os.path.dirname(row.file_path)
        return None

    def _on_add_shell(self, _btn):
        cwd = None
        if self._load_settings().get("shell_inherit_cwd", False):
            cwd = self._focused_cwd()
        self._add_session("shell", [os.environ.get("SHELL", "/bin/bash")],
                          "utilities-terminal-symbolic", cwd=cwd,
                          track_cwd=True)

    def _on_add_note(self, _btn):
        if self._raise_open_dialog("note"):
            return
        dialog = Gtk.Dialog(title="Open", transient_for=self, modal=True)
        self._register_dialog("note", dialog)
        dialog.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                           "Blank note", Gtk.ResponseType.YES,
                           "Open file…", Gtk.ResponseType.OK)
        dialog.set_default_response(Gtk.ResponseType.YES)
        lab = Gtk.Label(
            label="Blank buffer to type in, or open a file to read.",
            margin=12, xalign=0)
        dialog.get_content_area().add(lab)
        def _on_note_choice_resp(dlg, resp):
            self._open_dialogs.discard(dlg)
            dlg.destroy()
            if resp == Gtk.ResponseType.YES:
                self._add_note_session()
            elif resp == Gtk.ResponseType.OK:
                chooser = Gtk.FileChooserDialog(
                    title="Open note", parent=self,
                    action=Gtk.FileChooserAction.OPEN,
                    modal=True)
                self._open_dialogs.add(chooser)
                chooser.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                                    "Open", Gtk.ResponseType.OK)
                def _on_chooser_resp(ch, ch_resp):
                    self._open_dialogs.discard(ch)
                    fn = ch.get_filename() if ch_resp == Gtk.ResponseType.OK else None
                    ch.destroy()
                    if fn and os.path.isfile(fn) and self._note_file_too_big(fn):
                        self._open_big_file(fn)
                    elif fn is not None:
                        self._add_note_session(path=fn)
                chooser.connect("response", _on_chooser_resp)
                chooser.show_all()

        dialog.connect("response", _on_note_choice_resp)
        dialog.show_all()

    @staticmethod
    def _note_file_too_big(path):
        """True if the file is too big / long-lined for GtkSourceView."""
        try:
            if os.path.getsize(path) > NOTE_MAX_OPEN_SIZE:
                return True
            with open(path, "rb") as f:
                # Not getsize alone: a /proc file reports 0 and reads 15MB.
                data = f.read(NOTE_MAX_OPEN_SIZE + 1)
            if len(data) > NOTE_MAX_OPEN_SIZE:
                return True
            return max((len(ln) for ln in data.split(b"\n")),
                       default=0) > NOTE_MAX_OPEN_LINE
        except OSError:
            return False

    @staticmethod
    def _b64_decode_file(path):
        """If the file is valid base64, return the decoded bytes, else None."""
        try:
            if os.path.getsize(path) > 50_000_000:
                return None
            with open(path, "rb") as f:
                compact = b"".join(f.read().split())  # drop any whitespace
            if not compact or len(compact) % 4 != 0:
                return None
            return base64.b64decode(compact, validate=True)
        except (OSError, ValueError):
            return None

    def _open_big_file(self, path):
        """Large / long-line file: open it in a terminal editor (viewport
        based, handles it) instead of freezing GtkSourceView. If it is base64,
        also offer to decode it."""
        size_mb = os.path.getsize(path) / 1_000_000
        editor = os.environ.get("EDITOR") or "vi"
        decoded = self._b64_decode_file(path)
        dialog = Gtk.MessageDialog(
            transient_for=self, modal=True,
            message_type=Gtk.MessageType.QUESTION,
            buttons=Gtk.ButtonsType.NONE,
            text=f"“{os.path.basename(path)}” is large "
                 f"({size_mb:.1f} MB) or has very long lines.")
        self._open_dialogs.add(dialog)
        dialog.format_secondary_text(
            f"The note editor would freeze on it. Open it in {editor} "
            "(terminal)" + (", or decode it?" if decoded is not None
                            else " instead?"))
        dialog.add_button("Cancel", Gtk.ResponseType.CANCEL)
        dialog.add_button("Open in editor anyway", Gtk.ResponseType.REJECT)
        if decoded is not None:
            dialog.add_button("Base64 decode", 2)
        dialog.add_button(f"Open in {editor}", Gtk.ResponseType.OK)
        dialog.set_default_response(Gtk.ResponseType.OK)

        def _on_big_file_resp(dlg, resp):
            self._open_dialogs.discard(dlg)
            dlg.destroy()
            if resp == Gtk.ResponseType.OK:            # edit with $EDITOR
                q = shlex.quote(path)
                self._add_session(os.path.basename(path),
                                  ["/bin/sh", "-c", f"exec {editor} {q}"],
                                  "utilities-terminal-symbolic", sub=editor)
            elif resp == Gtk.ResponseType.REJECT:      # force into the note editor
                self._add_note_session(path=path)
            elif resp == 2 and decoded is not None:    # base64 decode
                self._open_decoded(decoded, os.path.basename(path))

        dialog.connect("response", _on_big_file_resp)
        dialog.show_all()

    def _open_decoded(self, data, name):
        try:
            text = data.decode("utf-8")
        except UnicodeDecodeError:
            self._note_msg(Gtk.MessageType.WARNING,
                           "Decoded content is binary",
                           "It is not UTF-8 text, so it can't open as a note.")
            return
        longest = max((len(ln) for ln in text.splitlines()), default=len(text))
        if longest > NOTE_MAX_OPEN_LINE or len(text) > NOTE_MAX_OPEN_SIZE:
            self._note_result_to_editor(text, None)  # still too big → save+vi
        else:
            self._add_note_session(content=text, label=f"{name} (decoded)",
                                   sub="decoded")

    @staticmethod
    def _serial_argv(backend, dev, rate, port=""):
        if backend in ("ssh", "telnet"):
            try:
                parts = shlex.split(dev)  # host, or "user@host [args]"
            except ValueError:
                parts = dev.split()
            if backend == "ssh":  # ssh takes the port with -p
                return ["ssh"] + (["-p", port] if port else []) + parts
            return ["telnet"] + parts + ([port] if port else [])  # telnet: host port
        if backend == "screen":
            return [SCREEN_SH_PATH, dev, rate]
        if backend == "kermit":
            argv = ["kermit", "-l", dev, "-b", rate]
            if os.path.isfile(KERMRC):
                argv += ["-y", KERMRC]
            return argv + ["-c", "-E"]
        return ["picocom", "-b", rate, dev]

    @staticmethod
    def _serial_spec(tool, target, rate):
        """Label, argv and icon for one serial tab. A string is the error."""
        if not isinstance(tool, str) or tool not in SERIAL_BACKENDS:
            return "pick a serial tool"
        if not isinstance(target, str):
            target = ""
        if not isinstance(rate, str):
            rate = ""
        target, rate = target.strip(), rate.strip()
        if (len(target) > 500 or len(rate) > 40 or "\n" in target
                or "\n" in rate or "\x00" in target or "\x00" in rate):
            return "that value is too long"
        if tool in SERIAL_NET_BACKENDS:
            if not target:
                return "give a host"
            label = (target.split() or [target])[0]
            sub = f"{tool}:{rate}" if rate else tool
            return {"label": label,
                    "argv": Tabit._serial_argv(tool, target, "", rate),
                    "icon": "network-transmit-receive-symbolic", "sub": sub}
        if not target:
            return "give a device path"
        baud = rate or DEFAULT_BAUD
        label = os.path.basename(target) or target
        sub = f"{tool}:{baud}" if tool != "screen" else baud
        return {"label": label, "argv": Tabit._serial_argv(tool, target, baud),
                "icon": "network-wired-symbolic", "sub": sub}

    @staticmethod
    def _connect_text(value, limit):
        if not isinstance(value, str):
            raise ValueError("long")
        if "\n" in value or "\x00" in value or len(value.strip()) > limit:
            raise ValueError("long")
        return value.strip()

    @staticmethod
    def _connect_phone_values(body, last):
        """Connect fields from the phone. A blank secret keeps the saved one.

        The page never receives the password, passcode or gateway password,
        so an empty box means "use what is already saved", not "clear it".
        """
        last = last if isinstance(last, dict) else {}

        def text(key, limit, default=""):
            if key not in body or body.get(key) in (None, ""):
                return default
            return Tabit._connect_text(body.get(key), limit)

        def secret(key, limit):
            sent = text(key, limit, "")
            if sent:
                return sent
            old = last.get(key)
            return old.strip() if isinstance(old, str) else ""

        def flag(key, default):
            if key not in body:
                return default
            if not isinstance(body[key], bool):
                raise ValueError(key)
            return body[key]

        sn = text("sn", 80, "")
        if not sn:
            raise ValueError("sn")
        dtype = text("device_type", 20, "auto") or "auto"
        if dtype not in Tabit._ssh_tool_device_types():
            raise ValueError("device_type")
        return {
            "sn": sn,
            "env": text("env", 40, "") or "prod",
            "email": text("email", 200, ""),
            "password": secret("password", 500),
            "ticket": secret("ticket", 200),
            "org": text("org", 200, ""),
            "network": text("network", 200, ""),
            "device_type": dtype,
            "no_cache": flag("no_cache", False),
            "use_tmux": flag("use_tmux", True),
            "reconnect": flag("reconnect", False),
            "gateway_pass": secret("gateway_pass", 500),
            "magic_words": text("magic_words", 500, ""),
            "agent": text("agent", 120, ""),
        }

    @staticmethod
    def _connect_phone_error(key):
        return {
            "sn": "give a serial number",
            "device_type": "unknown device type",
            "long": "a connect field is too long",
            "use_tmux": "use_tmux must be true or false",
            "no_cache": "no_cache must be true or false",
            "reconnect": "reconnect must be true or false",
        }.get(key, "check the connect fields")

    @staticmethod
    def _connect_remember(fields):
        """What the next Connect dialog shows. Not the agent, not reconnect."""
        return {k: fields[k] for k in (
            "sn", "env", "email", "password", "ticket", "org", "network",
            "device_type", "no_cache", "use_tmux", "gateway_pass", "magic_words")}

    @staticmethod
    def _connect_launch(fields):
        """argv, label, icon and tmux session for one Connect tab.

        `reconnect` is not part of argv. The stored command is replayed on
        every restart, and a kill in it would reconnect the device each time.
        """
        sn = fields["sn"]
        env = fields["env"]
        agent = fields.get("agent") or ""
        raw = ["python3", SSH_TOOL_CONNECT_PY, "--sn", sn,
               "--email", fields["email"], "--password", fields["password"]]
        if env and env != "prod":
            raw.extend(["--env", env])
        if fields.get("ticket"):
            raw.extend(["--ticket", fields["ticket"]])
        if fields.get("org"):
            raw.extend(["--org", fields["org"]])
        if fields.get("network"):
            raw.extend(["--network", fields["network"]])
        if fields.get("device_type") and fields["device_type"] != "auto":
            raw.extend(["--device-type", fields["device_type"]])
        if fields.get("no_cache"):
            raw.append("--no-cache")
        if fields.get("gateway_pass"):
            raw.extend(["--gateway-pass", fields["gateway_pass"]])
        if fields.get("magic_words"):
            raw.extend(["--magic-words", fields["magic_words"]])
        if agent:
            raw.extend(["--agent", agent])
        label = f"{sn} → {agent} (connect)" if agent else f"{sn} (connect)"
        if fields.get("use_tmux"):
            session = f"conn-{sn.lower()}"
            if agent:
                session += f"-{agent.lower().replace(':', '').replace('.', '-')}"
            cmd_str = " ".join(shlex.quote(arg) for arg in raw)
            return {"argv": Tabit._connect_tmux_argv(session, cmd_str),
                    "label": label, "icon": ICON_CONNECT_TMUX,
                    "sub": f"cloud ({env}) [tmux]", "session": session, "raw": raw}
        return {"argv": raw, "label": label, "icon": ICON_CONNECT,
                "sub": f"cloud ({env})", "session": None, "raw": raw}

    def _start_connect(self, fields):
        """Remember the form and open the Connect tab. Returns the row."""
        self._save_connect_last(self._connect_remember(fields))
        spec = self._connect_launch(fields)
        if fields["use_tmux"]:
            _tmux_apply_user_conf()
            if fields["reconnect"] and spec["session"]:
                # One-off: drop the stale session now. Not stored in argv.
                _tmux_kill_session(spec["session"])
        return self._add_session(label=spec["label"], argv=spec["argv"],
                                 icon_name=spec["icon"], sub=spec["sub"],
                                 cwd=SSH_TOOL_DIR)

    @staticmethod
    def _connect_public(last, envs, types=CONNECT_DEVICE_TYPES):
        """Connect defaults for the phone. Secret values stay here."""
        last = last if isinstance(last, dict) else {}

        def s(key):
            v = last.get(key)
            return v.strip() if isinstance(v, str) else ""

        dtype = s("device_type") or "auto"
        if dtype not in types:
            dtype = "auto"
        return {
            "envs": list(envs),
            "types": list(types),
            "sn": s("sn"),
            "env": s("env") or "prod",
            "email": s("email"),
            "org": s("org"),
            "network": s("network"),
            "device_type": dtype,
            "magic_words": s("magic_words"),
            "no_cache": bool(last.get("no_cache", False)),
            "use_tmux": bool(last.get("use_tmux", True)),
            "saved_password": bool(s("password")),
            "saved_ticket": bool(s("ticket")),
            "saved_gateway_pass": bool(s("gateway_pass")),
        }

    @staticmethod
    def _remote_new_options():
        devices = sorted(set(glob.glob("/dev/ttyUSB*") + glob.glob("/dev/ttyACM*")))
        out = {"devices": devices, "baud": DEFAULT_BAUD,
               "tools": list(SERIAL_BACKENDS), "connect": bool(HAS_SSH_TOOL)}
        if out["connect"]:
            out["connect_form"] = Tabit._connect_public(
                Tabit._load_connect_last(), Tabit._ssh_tool_envs(),
                Tabit._ssh_tool_device_types())
        return out

    @staticmethod
    def _dialog_enter_is_ok(dialog, response=Gtk.ResponseType.OK):
        """Enter in any field acts like the default Open/OK/Run button."""
        dialog.set_default_response(response)
        ok = dialog.get_widget_for_response(response)
        if ok is not None:
            ok.set_can_default(True)
            dialog.set_default(ok)

        def wire(widget):
            if isinstance(widget, Gtk.Entry):
                widget.set_activates_default(True)
            elif isinstance(widget, Gtk.ComboBox):
                child = widget.get_child()
                if isinstance(child, Gtk.Entry):
                    child.set_activates_default(True)
            if isinstance(widget, Gtk.Container):
                for child in widget.get_children():
                    wire(child)

        wire(dialog.get_content_area())

        def on_key(_w, event):
            name = (Gdk.keyval_name(event.keyval) or "").lower()
            if name not in ("return", "kp_enter"):
                return False
            focus = dialog.get_focus()
            # leave multiline editors alone
            if isinstance(focus, Gtk.TextView):
                return False
            dialog.response(response)
            return True

        dialog.connect("key-press-event", on_key)

    def _on_add_serial(self, _btn):
        if self._raise_open_dialog("serial"):
            return
        dialog = Gtk.Dialog(title="New serial session", transient_for=self,
                            modal=True)
        self._register_dialog("serial", dialog)
        grid = Gtk.Grid(row_spacing=6, column_spacing=6, margin=12)
        # serial: a /dev dropdown; ssh/telnet: a plain host entry (no dropdown)
        combo = Gtk.ComboBoxText.new_with_entry()
        for dev in sorted(glob.glob("/dev/ttyUSB*") + glob.glob("/dev/ttyACM*")):
            combo.append_text(dev)
        combo.set_active(0)
        host = Gtk.Entry()
        host.set_placeholder_text("user@host")
        target_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL)
        target_box.pack_start(combo, True, True, 0)
        target_box.pack_start(host, True, True, 0)
        # Under the dropdown rather than inside it: what is selected there
        # is used as the device path, so it has to stay the path alone.
        dev_note = Gtk.Label(xalign=0)
        dev_note.get_style_context().add_class("session-sub")
        dev_note.set_ellipsize(Pango.EllipsizeMode.END)
        dev_note.set_no_show_all(True)
        target_col = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
        target_col.pack_start(target_box, False, False, 0)
        target_col.pack_start(dev_note, False, False, 0)

        baud = Gtk.Entry(text=DEFAULT_BAUD)
        port = Gtk.Entry()
        port.set_placeholder_text("port (optional)")
        field2_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL)
        field2_box.pack_start(baud, True, True, 0)
        field2_box.pack_start(port, True, True, 0)

        backend = Gtk.ComboBoxText()
        for name in SERIAL_BACKENDS:
            backend.append_text(name)
        backend.set_active(0)  # screen
        target_label = Gtk.Label(label="Device", xalign=0)
        field2_label = Gtk.Label(label="Baud", xalign=0)
        for w in (target_box, field2_box, backend):
            w.set_hexpand(True)  # fill the width so there's no right-side gap
        grid.attach(target_label, 0, 0, 1, 1)
        grid.attach(target_col, 1, 0, 1, 1)
        grid.attach(field2_label, 0, 1, 1, 1)
        grid.attach(field2_box, 1, 1, 1, 1)
        grid.attach(Gtk.Label(label="Tool", xalign=0), 0, 2, 1, 1)
        grid.attach(backend, 1, 2, 1, 1)
        # buttons directly under the fields (not the far-right action area)
        btns = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        btns.set_halign(Gtk.Align.END)
        btns.set_margin_top(6)
        cancel_b = Gtk.Button(label="Cancel")
        open_b = Gtk.Button(label="Open")
        cancel_b.connect("clicked",
                         lambda *_: dialog.response(Gtk.ResponseType.CANCEL))
        open_b.connect("clicked",
                       lambda *_: dialog.response(Gtk.ResponseType.OK))
        btns.pack_start(cancel_b, False, False, 0)
        btns.pack_start(open_b, False, False, 0)

        # existing screen sessions: kill a stale one, then Open makes a fresh
        screens_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4,
                              margin_top=8)

        def refresh_screens():
            for c in screens_box.get_children():
                screens_box.remove(c)
            sess = self._screen_sessions()
            tabs = self._session_tab_map()
            hdr = Gtk.Label(
                label="Running screens (kill to reopen fresh):" if sess
                else "No running screen sessions", xalign=0)
            hdr.get_style_context().add_class("session-sub")
            screens_box.pack_start(hdr, False, False, 0)
            for name, attached in sess:
                r = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
                lbl = Gtk.Label(label=name, xalign=0)
                lbl.set_hexpand(True)
                lbl.set_ellipsize(Pango.EllipsizeMode.END)
                kill = Gtk.Button.new_from_icon_name("user-trash-symbolic",
                                                     Gtk.IconSize.MENU)
                kill.set_relief(Gtk.ReliefStyle.NONE)
                kill.set_tooltip_text("Kill this screen session")
                kill.connect("clicked", lambda _b, n=name: do_kill(n))
                r.pack_start(lbl, True, True, 0)
                # `screen -ls` says whether a session is attached, but not
                # by what; a tab of ours is the half worth naming.
                tag = self._session_open_tag("screen", name, attached, tabs)
                if tag is not None:
                    r.pack_start(tag, False, False, 0)
                r.pack_start(kill, False, False, 0)
                screens_box.pack_start(r, False, False, 0)
            screens_box.show_all()

        def do_kill(name):
            if not self._confirm_kill(dialog, f"Kill screen session “{name}”?"):
                return
            subprocess.run(["screen", "-S", name, "-X", "quit"],
                           capture_output=True)
            subprocess.run(["screen", "-wipe"], capture_output=True)
            refresh_screens()
            # The tab on that session is still alive this instant: its
            # child-exited handler cannot run until this one returns.
            # Come back once it has, so the device note below stops
            # naming a tab that no longer holds the line.
            GLib.timeout_add(400, after_kill)

        def after_kill():
            if dialog.get_mapped():
                refresh_screens()
                refresh_dev_note()
            return False

        grid.attach(screens_box, 0, 3, 2, 1)
        grid.attach(btns, 0, 4, 2, 1)
        open_b.set_can_default(True)
        dialog.set_default(open_b)
        dialog.get_content_area().add(grid)
        refresh_screens()

        def refresh_dev_note(*_a):
            """Name the tab already holding the selected device, if one is."""
            if backend.get_active_text() in SERIAL_NET_BACKENDS:
                dev_note.hide()
                return
            dev = (combo.get_active_text()
                   or combo.get_child().get_text() or "").strip()
            where = self._device_tab_name(dev)
            if where is None:
                dev_note.hide()
                return
            dev_note.set_text("\u25cf %s already has this device" % where)
            dev_note.show()

        # Both, deliberately: the dropdown fires for a pick and the entry
        # for typing, and a pick fires both. Running twice costs a walk
        # over the tab list; missing one leaves the note stale.
        combo.connect("changed", refresh_dev_note)
        combo.get_child().connect("changed", refresh_dev_note)
        refresh_dev_note()

        def on_backend_changed(*_a):
            refresh_dev_note()
            net = backend.get_active_text() in SERIAL_NET_BACKENDS
            target_label.set_text("Host" if net else "Device")
            field2_label.set_text("Port" if net else "Baud")
            combo.set_visible(not net)
            host.set_visible(net)
            baud.set_visible(not net)
            port.set_visible(net)
            # session list only makes sense for the "screen" backend
            screens_box.set_visible(backend.get_active_text() == "screen")

        backend.connect("changed", on_backend_changed)
        self._dialog_enter_is_ok(dialog)

        def _on_serial_response(dlg, resp):
            if resp == Gtk.ResponseType.OK:
                tool = backend.get_active_text() or SERIAL_BACKENDS[0]
                net = tool in SERIAL_NET_BACKENDS
                if net:
                    dev = (host.get_text() or "").strip()
                    rate = (port.get_text() or "").strip()
                    if not dev:
                        self._note_msg(
                            Gtk.MessageType.WARNING,
                            "Please enter a host",
                            "Host is required for ssh/telnet serial sessions.",
                            parent=dlg)
                        return
                else:
                    dev = (combo.get_active_text() or combo.get_child().get_text() or "").strip()
                    rate = (baud.get_text() or "").strip()
                    if not dev:
                        self._note_msg(
                            Gtk.MessageType.WARNING,
                            "No serial device selected",
                            "No /dev/ttyUSB* or /dev/ttyACM* found. "
                            "Plug in a device or type a device path.",
                            parent=dlg)
                        return
                spec = self._serial_spec(tool, dev, rate)
                if isinstance(spec, str):
                    self._note_msg(Gtk.MessageType.WARNING, "Cannot open serial",
                                   spec, parent=dlg)
                    return
                self._add_session(spec["label"], spec["argv"], spec["icon"],
                                  sub=spec["sub"])
            self._open_dialogs.discard(dlg)
            dlg.destroy()

        dialog.connect("response", _on_serial_response)
        dialog.show_all()
        on_backend_changed()  # after show_all so hide() sticks

    @staticmethod
    def _ssh_tool_has_pexpect():
        """True if system python3 can import pexpect (required by connect.py)."""
        try:
            subprocess.check_call(
                ["python3", "-c", "import pexpect"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                timeout=5)
            return True
        except (OSError, subprocess.SubprocessError):
            return False

    def _connect_pexpect_missing_msg(self, parent=None):
        self._note_msg(
            Gtk.MessageType.WARNING,
            "Connect needs pexpect",
            "Install it with:  sudo apt install python3-pexpect\n"
            "(or: pip install pexpect)",
            parent=parent)

    @staticmethod
    def _ssh_tool_envs():
        """Canonical --env names from ssh_tool (connect.py --list-envs)."""
        try:
            out = subprocess.check_output(
                ["python3", SSH_TOOL_CONNECT_PY, "--list-envs"],
                cwd=SSH_TOOL_DIR, text=True, timeout=8)
            envs = [ln.strip() for ln in out.splitlines() if ln.strip()]
            if envs:
                return envs
        except (OSError, subprocess.SubprocessError):
            pass
        return ["prod"]

    @staticmethod
    def _ssh_tool_device_types():
        """--device-type names from ssh_tool (connect.py --list-device-types)."""
        try:
            out = subprocess.check_output(
                ["python3", SSH_TOOL_CONNECT_PY, "--list-device-types"],
                cwd=SSH_TOOL_DIR, text=True, timeout=8, stderr=subprocess.DEVNULL)
            types = [ln.strip() for ln in out.splitlines() if ln.strip()]
            if types:
                return types
        except (OSError, subprocess.SubprocessError):
            pass
        return list(CONNECT_DEVICE_TYPES)

    @staticmethod
    def _load_connect_last():
        try:
            with open(CONNECT_LAST_FILE) as f:
                data = json.load(f)
                if isinstance(data, dict):
                    return data
        except (OSError, ValueError):
            pass
        return {}

    @staticmethod
    def _save_connect_last(data):
        try:
            _write_json(CONNECT_LAST_FILE, data, mode=0o600)   # holds passwords
        except OSError:
            pass

    def _on_add_connect(self, _btn):
        if not HAS_SSH_TOOL:
            return

        if self._raise_open_dialog("connect"):
            return
        last = self._load_connect_last()
        dialog = Gtk.Dialog(title="New Cloud Connect session", transient_for=self, modal=True)
        self._register_dialog("connect", dialog)
        grid = Gtk.Grid(row_spacing=8, column_spacing=10, margin=12)

        # 1. Device SN (required)
        sn_entry = Gtk.Entry(text=last.get("sn", ""), width_chars=24)
        sn_entry.set_placeholder_text("e.g. 2340X421DCGQ")
        sn_entry.set_hexpand(True)

        # 2. Target Environment
        env_combo = Gtk.ComboBoxText()
        envs = self._ssh_tool_envs()
        cur_env = last.get("env", "prod")
        active_env_idx = 0
        for i, e in enumerate(envs):
            env_combo.append_text(e)
            if e == cur_env:
                active_env_idx = i
        env_combo.set_active(active_env_idx)
        env_combo.set_hexpand(True)

        # 3. Authentication: Email & Password
        email_entry = Gtk.Entry(text=last.get("email", ""), width_chars=24)
        email_entry.set_placeholder_text("Email (e.g. user@senao.com)")
        email_entry.set_hexpand(True)

        pwd_entry = Gtk.Entry(text=last.get("password", ""), width_chars=24)
        pwd_entry.set_visibility(False)
        pwd_entry.set_placeholder_text("Password")
        pwd_entry.set_hexpand(True)

        # 4. Passcode (optional)
        ticket_entry = Gtk.Entry(text=last.get("ticket", ""), width_chars=24)
        ticket_entry.set_placeholder_text("Passcode (optional)")
        ticket_entry.set_hexpand(True)

        # 5. Organization (optional)
        org_entry = Gtk.Entry(text=last.get("org", ""), width_chars=24)
        org_entry.set_placeholder_text("Org name or ID (optional)")
        org_entry.set_hexpand(True)

        # 6. Network (optional)
        net_entry = Gtk.Entry(text=last.get("network", ""), width_chars=24)
        net_entry.set_placeholder_text("Network name or ID (optional)")
        net_entry.set_hexpand(True)

        # 7. Device Type (auto / ap / gateway / camera)
        dtype_combo = Gtk.ComboBoxText()
        dtypes = self._ssh_tool_device_types()
        cur_dtype = last.get("device_type", "auto")
        active_dtype_idx = 0
        for i, dt in enumerate(dtypes):
            dtype_combo.append_text(dt)
            if dt == cur_dtype:
                active_dtype_idx = i
        dtype_combo.set_active(active_dtype_idx)
        dtype_combo.set_hexpand(True)

        # 8. Gateway Root Password (optional)
        # 8. Gateway Root Password (optional)
        gw_pass_entry = Gtk.Entry(text=last.get("gateway_pass", ""), width_chars=24)
        gw_pass_entry.set_visibility(False)
        gw_pass_entry.set_placeholder_text("Gateway root password (optional)")
        gw_pass_entry.set_hexpand(True)

        # 9. SSH Magic Words (optional)
        magic_words_entry = Gtk.Entry(text=last.get("magic_words", ""), width_chars=24)
        magic_words_entry.set_placeholder_text("e.g. word1,word2 (comma-separated)")
        magic_words_entry.set_hexpand(True)

        # 9b. EHR mesh agent (optional): SN is the controller, hop into this agent
        # Not remembered (like reconnect): a stale value would silently hop
        # into an agent the next time you only want the controller.
        agent_entry = Gtk.Entry(width_chars=24)
        agent_entry.set_placeholder_text("EHR agent SN/MAC/IP or auto (optional)")
        agent_entry.set_tooltip_text("EHR mesh only: Serial Number is the controller; "
                                     "after connecting, hop into this agent (--agent)")
        agent_entry.set_hexpand(True)

        # 10. Bypass Cache (--no-cache)
        nocache_chk = Gtk.CheckButton(label="Bypass device cache (--no-cache)")
        nocache_chk.set_active(bool(last.get("no_cache", False)))
        nocache_chk.set_tooltip_text("Bypass local device_cache.json and do a full cloud org scan")

        # 11. Run inside tmux session (enables AI collaboration)
        use_tmux_chk = Gtk.CheckButton(label="Run inside tmux session (AI collaboration)")
        use_tmux_chk.set_active(bool(last.get("use_tmux", True)))

        # 12. Force reconnect (kills existing tmux session)
        reconnect_chk = Gtk.CheckButton(label="Force reconnect (kills existing tmux session)")
        reconnect_chk.set_active(bool(last.get("reconnect", False)))

        # Layout
        grid.attach(Gtk.Label(label="Serial Number", xalign=0), 0, 0, 1, 1)
        grid.attach(sn_entry, 1, 0, 1, 1)

        grid.attach(Gtk.Label(label="Environment", xalign=0), 0, 1, 1, 1)
        grid.attach(env_combo, 1, 1, 1, 1)

        grid.attach(Gtk.Label(label="Email", xalign=0), 0, 2, 1, 1)
        grid.attach(email_entry, 1, 2, 1, 1)

        grid.attach(Gtk.Label(label="Password", xalign=0), 0, 3, 1, 1)
        grid.attach(pwd_entry, 1, 3, 1, 1)

        grid.attach(Gtk.Label(label="Passcode", xalign=0), 0, 4, 1, 1)
        grid.attach(ticket_entry, 1, 4, 1, 1)

        grid.attach(Gtk.Label(label="Organization", xalign=0), 0, 5, 1, 1)
        grid.attach(org_entry, 1, 5, 1, 1)

        grid.attach(Gtk.Label(label="Network", xalign=0), 0, 6, 1, 1)
        grid.attach(net_entry, 1, 6, 1, 1)

        grid.attach(Gtk.Label(label="Device Type", xalign=0), 0, 7, 1, 1)
        grid.attach(dtype_combo, 1, 7, 1, 1)

        grid.attach(Gtk.Label(label="Gateway Pass", xalign=0), 0, 8, 1, 1)
        grid.attach(gw_pass_entry, 1, 8, 1, 1)

        grid.attach(Gtk.Label(label="Magic Words", xalign=0), 0, 9, 1, 1)
        grid.attach(magic_words_entry, 1, 9, 1, 1)

        grid.attach(Gtk.Label(label="EHR Agent", xalign=0), 0, 10, 1, 1)
        grid.attach(agent_entry, 1, 10, 1, 1)

        grid.attach(nocache_chk, 1, 11, 1, 1)
        grid.attach(use_tmux_chk, 1, 12, 1, 1)
        grid.attach(reconnect_chk, 1, 13, 1, 1)

        # Buttons
        btns = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        btns.set_halign(Gtk.Align.END)
        btns.set_margin_top(6)
        cancel_b = Gtk.Button(label="Cancel")
        connect_b = Gtk.Button(label="Connect")
        connect_b.get_style_context().add_class("suggested-action")
        cancel_b.connect("clicked", lambda *_: dialog.response(Gtk.ResponseType.CANCEL))
        connect_b.connect("clicked", lambda *_: dialog.response(Gtk.ResponseType.OK))
        btns.pack_start(cancel_b, False, False, 0)
        btns.pack_start(connect_b, False, False, 0)
        grid.attach(btns, 0, 14, 2, 1)

        dialog.get_content_area().add(grid)
        dialog.show_all()

        def on_key(_w, event):
            key_name = (Gdk.keyval_name(event.keyval) or "").lower()
            if key_name in ("return", "kp_enter"):
                dialog.response(Gtk.ResponseType.OK)
                return True
            elif key_name == "escape":
                dialog.response(Gtk.ResponseType.CANCEL)
                return True
            return False

        dialog.connect("key-press-event", on_key)

        def _on_connect_response(dlg, resp):
            if resp == Gtk.ResponseType.OK:
                sn = sn_entry.get_text().strip()
                if not sn:
                    self._note_msg(
                        Gtk.MessageType.WARNING,
                        "Please enter a serial number",
                        "Device SN is required to open a Connect session.",
                        parent=dlg)
                    return
                if not self._ssh_tool_has_pexpect():
                    self._connect_pexpect_missing_msg(parent=dlg)
                    return
                env_val = envs[env_combo.get_active()]
                email_val = email_entry.get_text().strip()
                pwd_val = pwd_entry.get_text().strip()
                ticket_val = ticket_entry.get_text().strip()
                org_val = org_entry.get_text().strip()
                net_val = net_entry.get_text().strip()
                dtype_val = dtypes[dtype_combo.get_active()]
                nocache_val = nocache_chk.get_active()
                use_tmux_val = use_tmux_chk.get_active()
                reconnect_val = reconnect_chk.get_active()
                gw_pass_val = gw_pass_entry.get_text().strip()
                magic_words_val = magic_words_entry.get_text().strip()
                agent_val = agent_entry.get_text().strip()

                # "reconnect" is a one-off, so it is not remembered. "agent"
                # is not remembered either: a stale value would hop into an
                # agent the next time you only want the controller.
                self._start_connect({
                    "sn": sn,
                    "env": env_val,
                    "email": email_val,
                    "password": pwd_val,
                    "ticket": ticket_val,
                    "org": org_val,
                    "network": net_val,
                    "device_type": dtype_val,
                    "no_cache": nocache_val,
                    "use_tmux": use_tmux_val,
                    "reconnect": reconnect_val,
                    "gateway_pass": gw_pass_val,
                    "magic_words": magic_words_val,
                    "agent": agent_val,
                })

            self._open_dialogs.discard(dlg)
            dlg.destroy()

        dialog.connect("response", _on_connect_response)
        dialog.show_all()

    _REMOTE_TAB_TYPES = {
        ICON_AI: "ai", ICON_AI_TMUX: "ai",
        "utilities-terminal-symbolic": "shell",
        "network-wired-symbolic": "serial",
        ICON_NOTE: "note", ICON_COMMAND: "command", ICON_TMUX: "tmux",
        ICON_CONNECT: "connect", ICON_CONNECT_TMUX: "connect",
    }

    def _remote_snapshot(self):
        """Every group and tab, in sidebar order, with AI tab status."""
        tabs, groups = [], {}
        for row in self._session_rows():
            color = getattr(row, "group_color", None) or ""
            tab = {"id": self._tg_row_id(row),
                   "title": getattr(row, "title_text", None) or "",
                   "sub": getattr(row, "sub_text", None) or "",
                   "type": self._REMOTE_TAB_TYPES.get(
                       getattr(row, "icon_name", None), "other"),
                   "group": color,
                   "exited": bool(getattr(row, "dead", False))}
            if tab["type"] == "ai":
                tab["ai_status"] = ("exited" if tab["exited"] else
                                    getattr(row, "agent_status", None)
                                    or "unknown")
                got = self._ai_cli_path_of(getattr(row, "argv", None))
                if got and self._ai_is_claude(got[0]):
                    tab["account"] = self._claude_account_of(got[0]) or ""
            if getattr(row, "kind", None) == "term":
                tab["can_send"] = self._remote_tab_trouble(row) is None
            if (tab["type"] == "note" and self._remote_files_on
                    and getattr(row, "file_path", None)):
                tab["path"] = row.file_path
            tabs.append(tab)
            if color and color not in groups:
                groups[color] = {"color": color,
                                 "name": self._row_group_name(row),
                                 "collapsed": color in self._collapsed_groups,
                                 "tabs": []}
            if color:
                groups[color]["tabs"].append(tab["id"])
        return {"time": int(time.time()), "version": APP_VERSION,
                "send": self._remote_send_on, "files": self._remote_files_on,
                "connect": bool(HAS_SSH_TOOL),
                "colors": list(GROUP_COLORS),
                "color_hex": dict(GROUP_RGB_COLORS),
                "clis": [e["cli"] for e in self._load_ai_clis()]
                if self._remote_send_on else [],
                "accounts": [n for n, _c in self._claude_accounts()]
                if self._remote_send_on else [],
                "groups": list(groups.values()), "tabs": tabs}

    # Keys a phone can press: enough to answer a prompt or drive a shell.
    _REMOTE_KEYS = {"enter": b"\r", "esc": b"\x1b", "up": b"\x1bOA",
                    "down": b"\x1bOB", "right": b"\x1bOC", "left": b"\x1bOD",
                    "tab": b"\t", "backspace": b"\x7f", "space": b" ",
                    "ctrl-c": b"\x03", "ctrl-d": b"\x04", "ctrl-z": b"\x1a",
                    "ctrl-l": b"\x0c", "ctrl-u": b"\x15",
                    "pgup": b"\x1b[5~", "pgdn": b"\x1b[6~", "home": b"\x1bOH", "end": b"\x1bOF",
                    **{str(d): str(d).encode() for d in range(1, 10)},
                    "y": b"y", "n": b"n"}
    # Arrows, Home and End depend on the terminal's mode: a pager (less,
    # git show) asks for ESC O A and ignores ESC [ A. On a tab shown at the
    # desk they go in as a real key press, so VTE sends what the program
    # asked for. A tab not shown has no window for a key press (tabit takes
    # its page out), so it gets the bytes above: ESC O, which a pager wants
    # and a shell (readline, zsh), tmux and the AI CLIs take as well.
    _REMOTE_ARROWS = {"up": Gdk.KEY_Up, "down": Gdk.KEY_Down,
                      "left": Gdk.KEY_Left, "right": Gdk.KEY_Right,
                      "pgup": Gdk.KEY_Page_Up, "pgdn": Gdk.KEY_Page_Down,
                      "home": Gdk.KEY_Home, "end": Gdk.KEY_End}

    @staticmethod
    def _press_key(term, keyval):
        """A key press and release on a VTE terminal, as from the keyboard.
        False when it could not be made (no window yet)."""
        win = term.get_window()
        if win is None:
            return False
        disp = term.get_display()
        ok, keys = Gdk.Keymap.get_for_display(disp).get_entries_for_keyval(keyval)
        seat = disp.get_default_seat()
        for typ in (Gdk.EventType.KEY_PRESS, Gdk.EventType.KEY_RELEASE):
            ev = Gdk.Event.new(typ)
            ev.key.window = win
            ev.key.send_event = True
            ev.key.keyval = keyval
            ev.key.state = 0
            ev.key.time = Gdk.CURRENT_TIME
            if ok and keys:
                ev.key.hardware_keycode = keys[0].keycode
                ev.key.group = keys[0].group
            if seat is not None:
                ev.set_device(seat.get_keyboard())
            term.event(ev)
        return True

    def _remote_manage(self, op, target, body):
        """GTK thread: tabs and groups from the page -> (code, body).

        op: new | close | group | move (target = tab id) | groupop (target =
        group colour). Same switch as typing: opening a shell from the
        phone is no more than typing into one.
        """
        if not self._remote_send_on:
            return 403, {"error": "managing tabs from the phone is off (Settings > Remote)"}
        # the desk keeps showing what it showed: opening a tab from the
        # phone selects it here (tabit's own habit), which nobody asked for
        prev = self.listbox.get_selected_row()
        prev_header = (prev.group_color
                       if getattr(prev, "kind", None) == "group_header" else None)
        self._remote_placing = True         # see _place_tab_row
        try:
            return self._remote_manage_op(op, target, body)
        finally:
            self._remote_placing = False
            if prev_header:                 # _relayout made a new header row
                prev = self._group_header_row(prev_header)
                if prev is None and op == "groupop" and target == prev_header:
                    prev = self._group_header_row(body.get("color"))   # recoloured
            if (prev is not None and prev.get_parent() is not None
                    and prev.get_visible()
                    and self.listbox.get_selected_row() is not prev):
                self.listbox.select_row(prev)

    def _remote_manage_op(self, op, target, body):
        if op == "new":
            return self._remote_new(body)
        if op == "groupop":
            return self._remote_group_op(target, body)
        row = self._tg_row_by_id(target)
        if row is None:
            return 404, {"error": "that tab is gone"}
        if op == "close":
            if len(self._session_rows()) == 1:
                # the last tab closes tabit, and the phone cannot start it again
                return 409, {"error": "that is the last tab; closing it quits tabit, do it in tabit"}
            kept = None
            if getattr(row, "kind", None) == "note" and row.buffer.get_modified():
                # the save question is a modal dialog here, which nobody at
                # the phone can answer: the page asks, then sends discard
                if (body or {}).get("discard") is not True:
                    return 409, {"error": "that note has unsaved changes", "unsaved": True}
                try:
                    kept = self._keep_closed_note(row)
                except OSError as e:
                    return 500, {"error": f"could not keep a copy, so it stays open: {e}"}
                row.buffer.set_modified(False)
            self._close_session(row)
            return 200, {"ok": True, "kept": kept} if kept else {"ok": True}
        if op == "group":
            color = body.get("color")
            if color is not None and (not isinstance(color, str) or color not in GROUP_COLOR_HEX):
                return 400, {"error": "unknown group colour"}
            self._remote_set_group(row, color)
            return 200, {"ok": True}
        if op == "rename":
            name = body.get("name")
            if not isinstance(name, str) or not 0 < len(name.strip()) <= 80:
                return 400, {"error": "name of 1 to 80 characters"}
            name = name.strip()
            if getattr(row, "kind", None) == "note" and name.endswith(" *"):
                name = name[:-2].rstrip()   # the unsaved mark, as the desk drops it
            if not name:
                return 400, {"error": "name of 1 to 80 characters"}
            self._set_tab_name(row, name)
            self._save_sessions()
            return 200, {"ok": True}
        if op == "move":
            delta = body.get("delta")
            if delta not in (-1, 1):
                return 400, {"error": "delta must be -1 or 1"}
            # same rules as Ctrl+Shift+PageUp/Down, but a collapsed group
            # the desk folded stays folded
            g = getattr(row, "group_color", None)
            folded = g in self._collapsed_groups
            self._move_session(delta, row=row)
            if folded and g not in self._collapsed_groups and any(
                    getattr(r, "group_color", None) == g for r in self._session_rows()):
                self._set_group_collapsed(g, True)
            self._save_sessions_soon()
            return 200, {"ok": True}
        if op == "account":
            name = body.get("account")
            if not isinstance(name, str):
                return 400, {"error": "account must be a name, or \"\" for Default"}
            why = self._ai_switch_account(row, name)
            return (409, {"error": why}) if why else (200, {"ok": True})
        return 404, {"error": "unknown action"}

    def _remote_new(self, body):
        kind = body.get("kind")
        name = body.get("name")
        if isinstance(name, str) and name.strip():
            name = name.strip()
            if len(name) > 80:
                return 400, {"error": "name of 1 to 80 characters"}
        else:
            name = None
        raw_color = body.get("group")
        if raw_color is not None and not isinstance(raw_color, str):
            return 400, {"error": "unknown group colour"}
        color = raw_color or ""
        gname = body.get("group_name")
        if gname is not None:
            if not isinstance(gname, str) or len(gname.strip()) > 40:
                return 400, {"error": "group name up to 40 characters"}
            gname = gname.strip()
            if gname:
                if color not in GROUP_COLOR_HEX:
                    return 400, {"error": "unknown group colour"}
                if any(getattr(r, "group_color", None) == color for r in self._session_rows()):
                    return 409, {"error": "that colour already has a group"}
        row = None
        where = ""
        if kind in ("shell", "command", "ai"):
            cwd = os.path.expanduser((body.get("cwd") or "").strip() or "~")
            if not os.path.isdir(cwd):
                return 400, {"error": f"no such folder: {cwd}"}
            where = cwd
            if kind == "shell":
                row = self._add_session("shell", [os.environ.get("SHELL", "/bin/bash")],
                                        "utilities-terminal-symbolic", cwd=cwd,
                                        track_cwd=True)
            elif kind == "command":
                # still accepted so a page cached before this change works
                cmd = (body.get("command") or "").strip()
                if not cmd or len(cmd) > 2000:
                    return 400, {"error": "give a command (up to 2000 characters)"}
                parts = cmd.split(maxsplit=1)
                row = self._add_session(parts[0], ["/bin/sh", "-c", cmd], ICON_COMMAND,
                                        sub=parts[1] if len(parts) > 1 else None, cwd=cwd)
            else:
                # what "+ AI" does with its defaults: a fresh session, resumed
                # after a restart, inside tmux; bypass as Settings says
                tool = body.get("cli")
                entry = next((e for e in self._load_ai_clis() if e["cli"] == tool), None)
                if entry is None:
                    return 400, {"error": "pick an AI from tabit's list"}
                # a Claude or Codex account runs as its own program, as in +AI
                prog = os.path.basename(str(tool).rstrip("/"))
                account = body.get("account") if prog in ("claude", "codex") else None
                # one exact conversation to go on with (a Tabit Chat moving to
                # a tab, or one picked in the new chat form)
                resume = body.get("resume") if prog in ("claude", "codex", "grok", "agy") else None
                if resume is not None and not (isinstance(resume, str)
                                               and re.fullmatch(r"[0-9a-f-]{36}", resume)):
                    return 400, {"error": "resume is a session id"}
                if resume and self._ai_is_claude(tool) and (self._ai_session_open_elsewhere(resume)
                                                            or resume in self._ai_tab_session_ids()):
                    return 409, {"error": "that conversation is open in another Claude"}
                if resume and not self._ai_is_claude(tool) and resume in self._ai_session_ids_in_use():
                    return 409, {"error": "that conversation is open in another tab"}
                # a model and thinking effort picked in the new chat form; the
                # chat checked them against what the AI offers
                model, effort = body.get("model") or "", body.get("effort") or ""
                if not all(isinstance(v, str) and re.fullmatch(r"[\w.-]{0,80}", v) for v in (model, effort)):
                    return 400, {"error": "model and effort are names"}
                if (model or effort) and prog not in ("claude", "codex", "agy"):
                    return 400, {"error": f"a {prog} tab's model is set in the tab"}
                run = tool
                if account:
                    run = dict(self._ai_accounts(prog)).get(account)
                    if run is None:
                        return 400, {"error": f"no {prog.capitalize()} account “{account}”"}
                launch, argv, icon = self._ai_launch_pair(
                    run, cwd, list(entry.get("try") or []),
                    bypass=(bool(self._load_settings().get("ai_claude_bypass"))
                            or (body.get("bypass") is True and getattr(self, "_from_chat", False)))
                           and self._ai_is_claude(tool),
                    tmux=True, continue_now=bool(resume), resume_later=True,
                    resume_id=resume or None, model=model, effort=effort,
                    new_sid=(str(uuid.uuid4()) if not resume and self._ai_takes_new_id(run) else None))
                row = self._add_session(f"{tool} · {account}" if account else tool,
                                        argv, icon, sub=self._ai_sub(cwd, run),
                                        cwd=cwd, launch_argv=launch)
                if row is not None:
                    row.ai_hunt = True
        elif kind == "serial":
            spec = self._serial_spec(
                body.get("tool") if isinstance(body.get("tool"), str) else "screen",
                body.get("target") if isinstance(body.get("target"), str) else "",
                body.get("rate") if isinstance(body.get("rate"), str) else "")
            if isinstance(spec, str):
                return 400, {"error": spec}
            row = self._add_session(spec["label"], spec["argv"], spec["icon"],
                                    sub=spec["sub"])
            where = spec["label"]
        elif kind == "connect":
            if not HAS_SSH_TOOL:
                return 400, {"error": "connect is not on this machine"}
            try:
                fields = self._connect_phone_values(body, self._load_connect_last())
            except ValueError as exc:
                return 400, {"error": self._connect_phone_error(str(exc))}
            if not self._ssh_tool_has_pexpect():
                return 400, {"error": "connect needs pexpect"}
            row = self._start_connect(fields)
            where = fields["sn"]
        else:
            return 400, {"error": "kind must be shell, ai, serial or connect"}
        if row is None:
            return 500, {"error": "tabit could not open it"}
        if color in GROUP_COLOR_HEX:
            if gname:
                self._group_names[color] = gname
                self._save_group_names()
            self._remote_set_group(row, color)
        if name:
            self._set_tab_name(row, name)
        self._save_sessions_soon()
        print(f"[remote] new {kind} tab in {where}", file=sys.stderr)
        return 200, {"id": self._tg_row_id(row)}

    def _remote_set_group(self, row, color):
        """_set_group without unfolding: a group the desk folded stays so."""
        self._apply_group(row, color)
        self._relayout()
        self._save_sessions()

    def _remote_group_op(self, color, body):
        rows = self._session_rows()
        used = {getattr(r, "group_color", None) for r in rows}
        if not isinstance(color, str) or color not in GROUP_COLOR_HEX:
            return 404, {"error": "no such group"}
        # every check before the first change: no half-done answer
        name = body.get("name")
        if "name" in body and (not isinstance(name, str) or len(name.strip()) > 40):
            return 400, {"error": "name up to 40 characters"}
        new = body.get("color", color)
        if not isinstance(new, str) or new not in GROUP_COLOR_HEX:
            return 400, {"error": "unknown group colour"}
        if new != color and new in used:
            return 409, {"error": "that colour has a group"}
        if body.get("loose"):
            # the tabs without a group become one, in this free colour
            loose = [r for r in rows if not getattr(r, "group_color", None)]
            if color in used:
                return 409, {"error": "that colour has a group"}
            if not loose:
                return 404, {"error": "no tabs without a group"}
            for r in loose:
                self._apply_group(r, color)
            self._relayout()
            self._save_sessions()
        elif color not in used:
            return 404, {"error": "no such group"}
        if new != color:
            self._recolor_group(color, new)
            color = new
            self._save_group_names()
            self._relayout()
        if "name" in body:
            if name.strip():
                self._group_names[color] = name.strip()
            else:
                self._group_names.pop(color, None)
            self._save_group_names()
            self._relayout()
        if "collapsed" in body:
            self._set_group_collapsed(color, bool(body["collapsed"]))
        if body.get("delta") in (-1, 1):
            # _move_block, not _move_group: that one moves the desk's selection
            self._move_block(lambda b: b[0] == "group" and b[1] == color, body["delta"])
            self._save_sessions_soon()
        if body.get("ungroup"):
            self._ungroup(color)
        return 200, {"ok": True}

    def _remote_ack(self, row):
        """The phone opened or answered this tab: its "ready" has been seen.

        Once, like a click on the tab; not for as long as it stays open --
        a phone left on a tab is easily not being looked at, and a finish
        should still show as ready there.
        """
        if getattr(row, "agent_status", None) != "ready":
            return
        # Mark it seen outright. Re-running the detector once (what a
        # desktop click amounts to, but a click keeps the tab selected for
        # many ticks) is not enough: one tick that cannot read the screen
        # leaves ready stuck. A new ready needs a new busy turn.
        as_ = self._agent_status_mod()
        disp = getattr(row, "_agent_display", None)
        if as_ is not None and disp is not None:
            from dataclasses import replace as _dc_replace
            row._agent_display = _dc_replace(disp, ui="idle", had_busy_turn=False)
        self._set_agent_status(row, "idle")

    def _remote_ack_id(self, rid):
        """GTK thread: POST /api/tabs/<id>/ack, the page opened this tab."""
        if not self._remote_send_on:
            return 403, {"error": "AI tab screens are off (Settings > Remote)"}
        row = self._tg_row_by_id(rid)
        if row is None:
            return 404, {"error": "that tab is gone"}
        self._remote_ack(row)
        return 200, {"ok": True}

    @staticmethod
    def _remote_wanted_room(cols, rows):
        """(cols, rows) the phone asked for, or None when it did not."""
        try:
            cols, rows = int(cols), int(rows)
        except (TypeError, ValueError):
            return None
        if 24 <= cols <= 120 and 12 <= rows <= 80:
            return (cols, rows)
        return None

    @staticmethod
    def _remote_room_to_save(cols, rows):
        """Size to put back when the phone leaves this tab.

        42×40 was a phone size that drew a narrow column and a blank
        strip on the right. A background tab had VTE's 80×24 before that.
        """
        if (cols, rows) == (42, 40):
            return (80, 24)
        return (cols, rows)

    @staticmethod
    def _remote_agent_room(cols, rows, on_desktop, want, phone_owned):
        """(cols, rows) to apply, or None to leave the pane alone.

        The phone measures how many cells fit its screen at the text size
        it is using. Only a pane still at VTE's 80×24, the old 42×40, or
        a size this phone already applied, takes that. A desktop-sized
        pane is not squeezed, and the pane on the desktop stays the window.
        """
        if on_desktop or want is None or cols < 2 or rows < 2:
            return None
        if not (phone_owned or (cols, rows) in ((80, 24), (42, 40))):
            return None
        if abs(cols - want[0]) <= 1 and abs(rows - want[1]) <= 1:
            return None
        return want

    def _remote_drop_phone_room(self, row):
        src = getattr(row, "_remote_phone_src", None)
        if src:
            GLib.source_remove(src)
            row._remote_phone_src = None
        row._remote_phone_gen = getattr(row, "_remote_phone_gen", 0) + 1
        row._remote_saved_room = None
        row._remote_phone_room = None

    def _remote_restore_one(self, row):
        """Put back the size this tab had before the phone resized it."""
        saved = getattr(row, "_remote_saved_room", None)
        if not saved:
            return
        page = getattr(row, "page", None)
        frames = (getattr(self, "_left_frame", None), getattr(self, "_right_frame", None))
        if page is not None and page.get_parent() in frames:
            self._remote_drop_phone_room(row)
            return
        term = getattr(row, "term", None)
        if term is not None:
            try:
                term.set_size(*saved)
            except Exception:
                pass
        self._remote_drop_phone_room(row)

    def _remote_restore_phone_rooms(self, keep):
        for row in self._session_rows():
            if row is keep or not getattr(row, "_remote_saved_room", None):
                continue
            self._remote_restore_one(row)

    def _remote_arm_restore(self, row):
        """If the phone stops asking, give the tab its old size back."""
        old = getattr(row, "_remote_phone_src", None)
        if old:
            GLib.source_remove(old)
        row._remote_phone_gen = getattr(row, "_remote_phone_gen", 0) + 1
        gen = row._remote_phone_gen

        def fire(r=row, g=gen):
            r._remote_phone_src = None
            if getattr(r, "_remote_phone_gen", None) != g:
                return False
            self._remote_restore_one(r)
            return False

        row._remote_phone_src = GLib.timeout_add(45000, fire)

    def _remote_grow_agent(self, row, term, want):
        self._remote_restore_phone_rooms(row)
        page = getattr(row, "page", None)
        frames = (getattr(self, "_left_frame", None), getattr(self, "_right_frame", None))
        on_desktop = page is not None and page.get_parent() in frames
        try:
            cols = int(term.get_column_count())
            rows = int(term.get_row_count())
        except Exception:
            return
        if on_desktop:
            # the widget may already be larger than the pty (the size never
            # got applied). Catch up. Don't invent a phone size over a
            # window the user is looking at.
            self._remote_drop_phone_room(row)
            try:
                alloc = term.get_allocation()
                cw, ch = term.get_char_width(), term.get_char_height()
                if alloc.width > 40 and alloc.height > 40 and cw > 0 and ch > 0:
                    want_c = max(2, (alloc.width - 2) // int(cw))
                    want_r = max(1, (alloc.height - 2) // int(ch))
                    if want_r > rows + 2 or want_c > cols + 2:
                        term.set_size(want_c, want_r)
            except Exception:
                pass
            return
        room = self._remote_agent_room(
            cols, rows, False, want,
            getattr(row, "_remote_phone_room", None) is not None)
        if room:
            if not getattr(row, "_remote_saved_room", None):
                row._remote_saved_room = self._remote_room_to_save(cols, rows)
            try:
                term.set_size(*room)
            except Exception:
                return
            row._remote_phone_room = room
        # still on this tab: don't put the old size back while it polls
        if want is not None and getattr(row, "_remote_phone_room", None) is not None:
            self._remote_arm_restore(row)

    def _remote_screen(self, rid, color=False, back=0, want=None):
        """The last screenful of an AI tab, for a phone to read (GTK thread).
        back: that many lines more above it, from the tab's scrollback.

        Returns (code, body, tmux session or None). With color and a tmux
        session, the handler thread swaps in the coloured pane: tmux is run
        there, never on the GTK thread, so a slow tmux cannot freeze tabit.
        """
        if not self._remote_send_on:
            # the screen can hold anything; it comes with the typing switch
            return 403, {"error": "AI tab screens are off (Settings > Remote)"}, None
        row = self._tg_row_by_id(rid)
        if row is None or getattr(row, "kind", None) != "term":
            return 404, {"error": "no such terminal tab"}, None
        term = getattr(row, "term", None)
        tmux = self._row_tmux_session(row) if color else None
        # a fullscreen agent left at VTE's 80×24 default has room for only
        # a few lines on a phone. When the phone says how many cells fit
        # its screen, give the pane that size. A fixed 42 columns filled
        # the height and left a blank strip down the right.
        if tmux and term is not None and _is_ai_icon(getattr(row, "icon_name", None)):
            self._remote_grow_agent(row, term, want)
        # a pager (git log, less) draws over its own screen and scrolls back
        # by redrawing it; the lines above are what it scrolled away, out of
        # order once it goes back. Only its screen, then, and no scrollback.
        pager = self._term_pager_rows(term) if not tmux else 0
        if pager:
            back = 0
        tail = max(60, pager)       # a pager's whole screen, on a tall tab too
        coloured = self._term_tail_ansi(term, tail) if color and not tmux else None
        if coloured and back > 0:
            # older lines without colours: reading them with colours cost
            # about a second per 3000 lines on the GTK thread, while the
            # page asks again every few seconds
            above, nohist = self._term_history_text(term, 60, back)
            coloured = (above + coloured[0], above + coloured[1])
        else:
            nohist = self._term_history_ends(term, 60)
        if coloured:
            lines, ansi = coloured
            ansi = ansi + [""] * (len(lines) - len(ansi))     # line for line, to cut both alike
        else:
            lines = self._term_tail_text(term, tail).rstrip().splitlines()[-tail:]
        if pager:
            lines = lines[-pager:]
            if coloured:
                ansi = ansi[-pager:]
            nohist = True
        out = {"id": rid, "title": getattr(row, "title_text", "") or "",
               "ai_status": getattr(row, "agent_status", None) or "unknown",
               "lines": lines}
        out.update(self._remote_cursor(term, lines))
        if coloured:
            # the colours tabit shows, and as much of the scrollback above
            # as asked for, until it runs out
            ansi += [""] * (len(lines) - len(ansi))     # the cursor's blank line
            out.pop("lines")
            out.update(ansi="".join(a + "\n" for a in ansi), nohist=nohist,
                       cols=max(1, int(term.get_column_count())))
        return 200, out, tmux

    _PAGERS = ("less", "more", "most", "man")

    @classmethod
    def _term_pager_rows(cls, term):
        """The screen's height when a pager runs in front in this tab (git
        log runs less as its child), else 0. Only the foreground job counts:
        a pager stopped in the background draws nothing."""
        try:
            fg = os.tcgetpgrp(term.get_pty().get_fd())
        except (AttributeError, OSError, TypeError, ValueError):
            return 0
        todo, looked = [fg], 0
        try:        # `cat f | less`: the pager is the leader's sibling, a child of the shell
            with open("/proc/%d/stat" % fg) as f:
                ppid = int(f.read().rpartition(")")[2].split()[1])
            with open("/proc/%d/task/%d/children" % (ppid, ppid)) as f:
                todo += [int(c) for c in f.read().split() if int(c) != fg]
        except (OSError, ValueError, IndexError):
            pass
        while todo and looked < 16:
            pid = todo.pop()
            looked += 1
            try:
                with open("/proc/%d/stat" % pid) as f:
                    stat = f.read()
                if int(stat.rpartition(")")[2].split()[2]) != fg:
                    continue
                if stat[stat.index("(") + 1:stat.rindex(")")] in cls._PAGERS:
                    return max(1, int(term.get_row_count()))
                with open("/proc/%d/task/%d/children" % (pid, pid)) as f:
                    todo += [int(c) for c in f.read().split()]
            except (OSError, ValueError):
                continue
        return 0

    @staticmethod
    def _term_history_text(term, below, back):
        """(lines, at the top): up to `back` rows of a plain tab's
        scrollback above its last `below` lines, as text, and whether they
        reach the top of the scrollback."""
        try:
            _col, crow = (int(v) for v in term.get_cursor_position())
            first = int(term.get_vadjustment().get_lower())
            end_col = max(0, int(term.get_column_count()) - 1)
            end = crow - below          # the row above the coloured part
            start = max(first, end - back + 1)
            if end < start:
                return [], True
            text = _vte_text_range(term, start, 0, end, end_col)
        except Exception:
            return [], True
        lines = (text or "").split("\n")
        if lines and lines[-1] == "":
            lines.pop()                 # the last row's own line end
        return lines, start <= first

    @staticmethod
    def _term_history_ends(term, wanted):
        """True when the last `wanted` lines already reach the top of the
        tab's scrollback: there is nothing more to load above."""
        try:
            _col, crow = (int(v) for v in term.get_cursor_position())
            first = int(term.get_vadjustment().get_lower())
        except Exception:
            return True
        return crow - wanted + 1 <= first

    @staticmethod
    def _term_tail_ansi(term, max_lines=60):
        """The recent text of a plain tab with its colours, as tabit draws
        them: (lines, the same lines with SGR colour codes), or None.
        The rows are those _term_tail_text reads."""
        try:
            _col, crow = (int(v) for v in term.get_cursor_position())
            end_col = max(0, int(term.get_column_count()) - 1)
            start = max(0, crow - max_lines + 1)
            end = crow + max(16, int(term.get_row_count()))
            text, attrs = term.get_text_range(start, 0, end, end_col, None)
        except Exception:
            return None
        if not text or not attrs:
            return None
        if len(attrs) != len(text):
            # VTE gives one per UTF-8 byte: keep each character's first
            if len(attrs) != len(text.encode("utf-8")):
                return None
            at, i = [], 0
            for ch in text:
                at.append(attrs[i])
                i += len(ch.encode("utf-8"))
            attrs = at
        rgb = lambda c: (c.red >> 8, c.green >> 8, c.blue >> 8)
        # the commonest colours are the default ones: no code for them
        count = {}
        for a in attrs:
            for k in (("f",) + rgb(a.fore), ("b",) + rgb(a.back)):
                count[k] = count.get(k, 0) + 1
        fg0 = max((k for k in count if k[0] == "f"), key=count.get, default=None)
        bg0 = max((k for k in count if k[0] == "b"), key=count.get, default=None)
        plain, ansi, cur, now = [""], [""], [], None
        for ch, a in zip(text, attrs):
            if ch == "\n":
                if now:
                    ansi[-1] += "\x1b[0m"
                    now = None
                plain.append("")
                ansi.append("")
                continue
            f, b = ("f",) + rgb(a.fore), ("b",) + rgb(a.back)
            sgr = ([] if f == fg0 else ["38;2;%d;%d;%d" % f[1:]]) + \
                  ([] if b == bg0 else ["48;2;%d;%d;%d" % b[1:]])
            sgr = ";".join(sgr) or None
            if sgr != now:
                ansi[-1] += "\x1b[0m" if sgr is None else "\x1b[0;%sm" % sgr
                now = sgr
            plain[-1] += ch
            ansi[-1] += ch
        if now:
            ansi[-1] += "\x1b[0m"
        while plain and not plain[-1].strip():          # as text.rstrip()
            plain.pop()
            ansi.pop()
        return plain[-max_lines:], ansi[-max_lines:]

    @staticmethod
    def _remote_cursor(term, lines):
        """The cursor for a plain tab's text, as the phone page reads it:
        cursor [col, 0] on the line `rows` from the end. When the cursor
        row is blank and the last one, an empty line is added for it."""
        try:
            col, crow = (int(v) for v in term.get_cursor_position())
            end_col = max(0, int(term.get_column_count()) - 1)
            end_row = crow + max(16, int(term.get_row_count()))
            text = _vte_text_range(term, crow, 0, end_row, end_col)
        except Exception:
            return {}
        if text is None:                    # could not read: no cursor, not a wrong one
            return {}
        # VTE gives a long line that wrapped as one line, so the cursor's
        # column counts from the start of that line, not of the screen row
        try:
            r = crow
            while r > 0 and r > crow - 50:
                pair = _vte_text_range(term, r - 1, 0, r, end_col)
                if pair is None or "\n" in pair:
                    break
                r -= 1
            col += (crow - r) * (end_col + 1)
        except Exception:
            pass
        rows = text.splitlines()
        while rows and not rows[-1].strip():
            rows.pop()
        if not rows:                        # on a blank last line
            lines.append("")
        return {"cursor": [col, 0], "rows": max(1, len(rows))}

    @staticmethod
    def _tmux_pane_ansi(name, back=0):
        """`capture-pane -e` (text + SGR codes only), the pane size and the
        cursor, or None.

        back: also this many lines of scrollback above the visible pane
        (agents draw inline, so their old output is in tmux's history).
        """
        sock = _tmux_sock(name)
        try:
            size = subprocess.run(
                ["tmux", *sock, "display-message", "-p", "-t", _tmux_exact(name),
                 "#{pane_width} #{pane_height} #{cursor_x} #{cursor_y} #{cursor_flag}"
                 " #{alternate_on}"],
                capture_output=True, text=True, timeout=2).stdout.split()
            # A program on the alternate screen (Claude's fullscreen TUI)
            # keeps its old lines itself: tmux has none to give
            full = size[5:6] == ["1"]
            cmd = ["tmux", *sock, "capture-pane", "-p", "-e", "-t", _tmux_exact(name)]
            if back > 0 and not full:
                cmd += ["-S", str(-back)]
            ansi = subprocess.run(cmd, capture_output=True, timeout=3).stdout
            # keep the newest part if it is huge
            return {"ansi": ansi[-600000:].decode("utf-8", "replace"),
                    "cols": int(size[0]), "rows": int(size[1]),
                    "back": 0 if full else back, "nohist": full,
                    # where the cursor is in the visible pane; None when the
                    # program hides it (agents draw their own)
                    "cursor": ([int(size[2]), int(size[3])]
                               if size[4:5] == ["1"] else None)}
        except (OSError, ValueError, IndexError, subprocess.SubprocessError):
            return None

    def _remote_tab_trouble(self, row):
        """Why the phone may not type into this tab, or None. Every live
        terminal tab takes typing once Settings > Remote allows it."""
        if row is None:
            return "that tab is gone"
        if getattr(row, "kind", None) != "term" or getattr(row, "term", None) is None:
            return "that is not a terminal tab"
        if getattr(row, "_asleep", False):
            return "that tab is asleep to free memory: open it in tabit to wake it"
        if getattr(row, "dead", False):
            return "that tab has exited"
        return None

    def _remote_act(self, rid, action, body):
        """GTK thread: type text or press a key into a terminal tab."""
        if not self._remote_send_on:
            return 403, {"error": "typing from the phone is off (Settings > Remote)"}
        row = self._tg_row_by_id(rid)
        why = self._remote_tab_trouble(row)
        if why:
            return 409, {"error": why}
        if action == "send":
            text = body.get("text")
            if (not isinstance(text, str) or not self._tg_safe_text(text).strip()
                    or len(text) > 20000):        # a chat's handoff to another AI is up to about 14000
                return 400, {"error": "text must be 1..20000 characters"}
            self._tg_inject(row, text)
        elif action == "type":
            # keyboard mode: what was typed, as typed, no Enter; control
            # characters only ever come as named keys
            text = body.get("text")
            text = self._TG_CONTROL.sub("", text.replace("\t", "").replace("\n", "").replace("\r", "")) \
                if isinstance(text, str) else ""
            if not text or len(text) > 2000:
                return 400, {"error": "text must be 1..2000 characters"}
            self._tmux_unscroll(row)
            row._tg_box_back = None         # the box holds what was typed here: keep it
            row.term.feed_child(text.encode("utf-8"))
        else:
            name = body.get("key")
            key = self._REMOTE_KEYS.get(name) if isinstance(name, str) else None
            if key is None:
                return 400, {"error": "unknown key"}
            if name in ("esc", "ctrl-c"):
                self._agent_note_interrupt(row)
            if (name == "esc" and self._chat_cli_of(row) == "claude"
                    and getattr(row, "agent_status", None) == "working"):
                row._tg_box_back = time.monotonic()     # see _tg_paste
            elif name != "esc":
                # Ctrl+C emptied the box (a second one soon would quit);
                # other keys: the user works in the box now
                row._tg_box_back = None
            self._tmux_unscroll(row)
            if not (name in self._REMOTE_ARROWS
                    and self._press_key(row.term, self._REMOTE_ARROWS[name])):
                row.term.feed_child(key)
        self._remote_ack(row)               # answering it is reading it
        print(f"[remote] {action} -> tab {rid} "
              f"({getattr(row, 'title_text', '')})", file=sys.stderr)
        return 200, {"ok": True}

    # --- Remote: the phone's Settings sheet -------------------------------

    # What the phone may change: the AI defaults. Remote's own switches stay
    # at the computer, so a phone can neither open more to itself nor lock
    # itself out.
    _REMOTE_SETTINGS = ("ai_use_tmux", "ai_claude_bypass", "ai_fresh_on_restore")

    def _remote_admin(self, op, body):
        """Server thread: one Settings-sheet request. The slow parts (claude
        auth status, GitHub, the update) stay off the GTK thread; only
        what touches the window goes through _remote_call."""
        if not self._remote_send_on:
            return 403, {"error": "typing from the phone is off (Settings > Remote)"}
        if op == "state":
            return 200, self._remote_admin_state()
        if op == "set":
            def fits(k, v):
                if k in self._REMOTE_SETTINGS or k == "uploads_auto_clean":
                    return isinstance(v, bool)
                if k == "update_channel":
                    return isinstance(v, str) and v in UPDATE_CHANNELS
                return k == "uploads_keep_days" and _keep_days_ok(v)
            if not body or not all(fits(k, v) for k, v in body.items()):
                return 400, {"error": "only the AI defaults (true or false), "
                                      "release channel (stable, develop or python), and "
                                      "the upload cleaning (1..3650 days)"}
            self._save_settings(dict(body))
            if body.get("uploads_auto_clean") or "uploads_keep_days" in body:
                self._uploads_tick()            # on now: the old ones go at once
            return 200, {"ok": True}
        if op == "uploads-clean":
            days = body.get("days") if isinstance(body, dict) else None
            if not _keep_days_ok(days):
                return 400, {"error": "days must be 1..3650"}
            gone = uploads_clean(days)
            print(f"[uploads] deleted {gone['files']} files older than {days} days "
                  f"(from the page)", file=sys.stderr)
            return 200, {"deleted": gone, "uploads": uploads_usage()}
        prog = body.get("cli") if isinstance(body, dict) and body.get("cli") == "codex" else "claude"
        if op in ("account-add", "login-start") and not isinstance(body.get("name", ""), str):
            return 400, {"error": "name is text"}
        if op == "account-add":
            try:
                run = self._ai_account_add(prog, (body.get("name") or "").strip())
            except (ValueError, OSError) as e:
                return 400, {"error": str(e)}
            self._remote_login_start(body["name"].strip(), run)
            return 200, {"ok": True}
        if op == "login-start":
            name = body.get("name") or ""
            run = prog if not name else dict(self._ai_accounts(prog)).get(name)
            if run is None:
                return 400, {"error": f"no {prog.capitalize()} account “{name}”"}
            self._remote_login_start(name, run)
            return 200, {"ok": True}
        if op == "login-code":
            return self._remote_admin_login_code(body.get("code"))
        if op == "update-check":
            ch = _normalize_update_channel(self._load_settings().get("update_channel"))
            try:
                tag, label, can_switch = self._remote_latest()
            except Exception as e:
                return 502, {"error": f"could not ask GitHub: {e}"}
            meta = getattr(self, "_last_remote_release", None)
            if isinstance(meta, dict) and meta.get("tag") == tag:
                ch = meta.get("channel") or ch
                is_newer = bool(meta.get("newer"))
                is_downgrade = bool(meta.get("downgrade"))
                can_switch = bool(meta.get("can_switch"))
            else:
                is_newer = bool(can_switch)
                is_downgrade = False
            return 200, {"current": _get_version_display(), "latest": label,
                         "tag": tag, "channel": ch, "newer": is_newer,
                         "downgrade": is_downgrade, "can_switch": bool(can_switch)}
        if op == "update":
            return self._remote_admin_update()
        if op == "restart":
            return self._remote_admin_restart()
        return 404, {"error": "not found"}

    def _uploads_tick(self, wait=False):
        """Hourly, and when the setting turns on: delete uploads older than
        the days kept, if Settings > Remote says so. The deleting runs on a
        thread of its own. True: a GLib timer goes on."""
        s = self._load_settings()
        if s.get("uploads_auto_clean") and not self._uploads_cleaning:
            self._uploads_cleaning = True
            days = _keep_days(s)

            def run():
                try:
                    gone = uploads_clean(days)
                    if gone["files"]:
                        print(f"[uploads] deleted {gone['files']} files older than "
                              f"{days} days", file=sys.stderr)
                finally:
                    self._uploads_cleaning = False
            t = threading.Thread(target=run, daemon=True)
            t.start()
            if wait:
                t.join()
        return True

    def _remote_admin_state(self):
        s = self._load_settings()
        accounts = []
        progs = ["claude"] + (["codex"] if shutil.which("codex") else [])
        for prog in progs:
            for name, run in [("", prog)] + self._ai_accounts(prog):
                st = self._ai_auth_status(run)
                accounts.append({"cli": prog, "name": name,
                                 "loggedIn": bool(st.get("loggedIn")),
                                 "email": st.get("email") or "",
                                 "plan": st.get("subscriptionType") or ""})
        login = self._remote_login or {}
        return {"version": _get_version_display(),
                "update_channel": _normalize_update_channel(s.get("update_channel")),
                "settings": {k: bool(s.get(k)) for k in self._REMOTE_SETTINGS},
                "uploads": dict(uploads_usage(), auto=bool(s.get("uploads_auto_clean")),
                                keep_days=_keep_days(s)),
                "accounts": accounts,
                "login": {k: login.get(k) for k in ("cli", "account", "state", "url", "code", "msg")}
                if login else None,
                "update": dict(self._remote_update) if self._remote_update else None}

    @staticmethod
    def _keep_closed_note(row):
        """GTK thread: write a note's unsaved text to CLOSED_NOTES_DIR before
        it is closed without saving; the copy's path."""
        start, end = row.buffer.get_bounds()
        text = row.buffer.get_text(start, end, True)
        name = re.sub(r"[^\w.-]+", "_", os.path.basename(row.file_path or "untitled"))[:80]
        os.makedirs(CLOSED_NOTES_DIR, mode=0o700, exist_ok=True)
        stamp = time.strftime("%Y-%m-%d-%H%M%S")
        for n in range(100):
            path = os.path.join(CLOSED_NOTES_DIR, f"{stamp}-{n}-{name}" if n else f"{stamp}-{name}")
            try:
                fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            except FileExistsError:
                continue
            with os.fdopen(fd, "w", encoding="utf-8") as f:
                f.write(text)
            return path
        raise OSError("no free name in " + CLOSED_NOTES_DIR)

    def _remote_unsaved_notes(self):
        """GTK thread: the name of a note with unsaved changes, or None.
        Closing asks about it in a dialog nobody at the phone can answer."""
        for row in self._session_rows():
            if getattr(row, "kind", None) == "note" and row.buffer.get_modified():
                return os.path.basename(row.file_path or "untitled")
        return None

    def _remote_admin_restart(self):
        note = self._remote_call(self._remote_unsaved_notes)
        if note:
            return 409, {"error": f"“{note}” has unsaved changes: save it at "
                                  "the computer, or close it here first (its ⋯, Close)"}
        # answer first: closing stops this server
        GLib.timeout_add(500, lambda: self._restart_self() and False)
        return 200, {"ok": True}

    def _remote_latest(self, channel=None):
        """(tag, label, can_switch) of the newest release for the channel on GitHub."""
        cur = _get_current_version()
        ch = _normalize_update_channel(
            channel if channel is not None else self._load_settings().get("update_channel"))
        try:
            tag, _body, _url, name = self._fetch_latest_release_info(cur, channel=ch)
        except TypeError:
            tag, _body, _url, name = self._fetch_latest_release_info(cur)
        meta = getattr(self, "_last_release_meta", None)
        asset_url = meta.get("asset_url", "") if isinstance(meta, dict) and meta.get("tag") == tag else ""
        cur_v = _parse_release_version(cur)
        lat_v = _parse_release_version(tag) if tag else cur_v
        is_newer = bool(tag) and lat_v > cur_v
        is_downgrade = bool(tag) and lat_v < cur_v
        can_switch = is_newer or is_downgrade
        label = _release_display_name(tag, name)
        self._last_remote_release = {
            "tag": tag, "label": label, "channel": ch,
            "newer": is_newer, "downgrade": is_downgrade,
            "can_switch": can_switch, "asset_url": asset_url,
        }
        return tag, label, can_switch

    @staticmethod
    def _sudo_ok():
        """sudo without a password: install.sh needs it, and from the phone
        nobody is there to type one."""
        try:
            return subprocess.run(["sudo", "-n", "true"], stdin=subprocess.DEVNULL,
                                  capture_output=True, timeout=10).returncode == 0
        except (OSError, subprocess.SubprocessError):
            return False

    def _remote_admin_update(self):
        job = self._remote_update
        if job and job.get("state") == "running":
            return 409, {"error": "an update is running already"}
        try:
            tag, label, can_switch = self._remote_latest()
        except Exception as e:
            return 502, {"error": f"could not ask GitHub: {e}"}
        if not can_switch:
            return 409, {"error": f"{_get_version_display()} matches the latest in this channel"}
        if not self._sudo_ok():
            return 409, {"error": "installing needs your password: update at the computer"}
        note = self._remote_call(self._remote_unsaved_notes)
        if note:
            return 409, {"error": f"“{note}” has unsaved changes: save it at "
                                  "the computer first"}
        meta = getattr(self, "_last_remote_release", None)
        if isinstance(meta, dict) and meta.get("tag") == tag:
            ch = meta.get("channel") or "stable"
            asset_url = meta.get("asset_url") or ""
            is_downgrade = bool(meta.get("downgrade"))
        else:
            ch = "stable"
            asset_url = ""
            is_downgrade = False
        allow_pull = (ch == "stable" and not is_downgrade and not asset_url)
        job = {"state": "running", "latest": label, "log": [], "error": ""}
        self._remote_update = job

        def log(msg):
            job["log"] = (job["log"] + [msg])[-40:]

        def work():
            try:
                self._update_install(tag, log, askpass=False, channel=ch,
                                     asset_url=asset_url, allow_pull=allow_pull)
            except Exception as e:
                job.update(state="failed", error=str(e))
                return
            job["state"] = "done"
            GLib.timeout_add(1000, lambda: self._restart_self() and False)
        threading.Thread(target=work, daemon=True).start()
        return 200, {"ok": True}

    # how long a login from the phone waits for its code
    _REMOTE_LOGIN_S = 900

    def _remote_login_start(self, name, run):
        """Run `claude auth login` for an account under a pty of tabit's own:
        the page gets the link, and the code comes back through it. A pipe
        will not do: claude takes the code only from a terminal. Codex logs
        in with a device code instead: the page shows the link and a code
        to type on that page, and nothing comes back."""
        old = self._remote_login
        if old and old.get("proc") and old["proc"].poll() is None:
            old["proc"].kill()
        mfd, sfd = pty.openpty()
        # wide, so the link comes out on one line
        fcntl.ioctl(sfd, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 2000, 0, 0))
        env = {k: v for k, v in os.environ.items()
               if k not in ("DISPLAY", "WAYLAND_DISPLAY")}
        env.update(BROWSER="true", TERM="xterm-256color")   # no browser on the desk
        prog = os.path.basename(run.rstrip("/"))
        args = ["login", "--device-auth"] if prog == "codex" else ["auth", "login"]
        proc = subprocess.Popen([run] + args, stdin=sfd, stdout=sfd,
                                stderr=sfd, env=env, start_new_session=True)
        os.close(sfd)
        job = {"cli": prog, "account": name, "state": "starting", "url": "", "code": "",
               "msg": "", "proc": proc, "fd": mfd}
        self._remote_login = job
        threading.Thread(target=Tabit._remote_login_read, args=(job,),
                         daemon=True).start()

    @staticmethod
    def _remote_login_read(job):
        out, end = "", time.time() + Tabit._REMOTE_LOGIN_S
        fd, proc = job["fd"], job["proc"]
        while time.time() < end:
            if not select.select([fd], [], [], 0.5)[0]:
                if proc.poll() is not None:
                    break
                continue
            try:
                chunk = os.read(fd, 4096)
            except OSError:
                break                       # the program has closed the pty
            if not chunk:
                break
            text = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07]*\x07|\r", "",
                          chunk.decode("utf-8", "replace"))
            out += text
            m = re.search(r"https://\S+", out)
            if m and not job["url"]:
                job.update(url=m.group(0), state="waiting")
            # codex's one-time code, alone on its line: typed on the login page
            m = re.search(r"^[ \t]*([A-Z0-9]{4,}-[A-Z0-9]{4,})[ \t]*\n", out, re.M)
            if m and not job.get("code"):
                job["code"] = m.group(1)
            for line in text.splitlines():
                if line.strip() and "http" not in line and "Paste code" not in line:
                    job["msg"] = line.strip()[:200]
        if proc.poll() is None:
            proc.kill()
        rc = proc.wait()
        os.close(fd)
        job["state"] = "done" if rc == 0 else "failed"
        if rc != 0 and not job["msg"]:
            job["msg"] = "the login stopped"

    def _remote_admin_login_code(self, code):
        job = self._remote_login
        if not job or job.get("state") != "waiting":
            return 409, {"error": "no login is waiting for a code"}
        if not isinstance(code, str) or not code.strip() or len(code) > 500 \
                or not code.strip().isprintable():
            return 400, {"error": "paste the code from the login page"}
        job["msg"] = "checking the code…"
        os.write(job["fd"], code.strip().encode() + b"\r")
        return 200, {"ok": True}

    def _remote_call(self, fn, timeout=3):
        """Run fn on the GTK thread for a server thread; None if busy.

        A call that times out is cancelled, not left queued: the phone was
        told "busy", and a task typed in later anyway would arrive twice
        when it presses Send again.
        """
        box, done, state = [], threading.Event(), {"cancelled": False}
        lock = threading.Lock()

        def on_main():
            with lock:
                if state["cancelled"]:
                    return False
                state["started"] = True
            try:
                if self._remote_srv is not None or self._local_srv is not None:   # not on a closed window
                    box.append(fn())
            except Exception as e:
                box.append({"error": f"{type(e).__name__}: {e}"})
            finally:
                done.set()
            return False

        GLib.idle_add(on_main)
        if not done.wait(timeout):
            with lock:
                if not state.get("started"):
                    state["cancelled"] = True
                    return None
            done.wait()                     # it is running now: let it finish
        return box[0] if box else None

    def _chat_mgr(self):
        """The Tabit Chat manager, made on first use; None when tabit_chat.py
        is not installed."""
        with self._chat_lock:
            if self._chat_manager is None:
                for d in self._agent_detect_roots():
                    path = os.path.join(d, "tabit_chat.py")
                    if os.path.isfile(path):
                        if d not in sys.path:
                            sys.path.insert(0, d)
                        import tabit_chat
                        self._chat_manager = tabit_chat.ChatManager(
                            accounts=Tabit._claude_accounts,
                            codex_accounts=Tabit._codex_accounts,
                            claude_usage=Tabit._claude_usage,
                            grok_usage=tabit_chat.grok_usage,
                            agy_usage=tabit_chat.agy_usage,
                            agy_models=tabit_chat.agy_models,
                            env_drop=CLAUDE_SESSION_ENV,
                            auth=Tabit._ai_auth_status,
                            tab_hook=self._chat_tab_hook,
                            tabs_hook=self._chat_tabs_hook,
                            tab_ops=self._chat_tab_ops,
                            screen_hook=self._chat_screen_ansi,
                            extra_env=self._chat_tool_env,
                            roster_dir=AGENT_HOOK_DIR)
                        self._chat_manager.retire_default()
                        # a firewall rule a tabit that died while receiving left open
                        nearby = getattr(self._chat_manager, "nearby", None)
                        if nearby is not None:
                            threading.Thread(target=nearby.clean_left_rule, daemon=True).start()
                        break
            return self._chat_manager

    def _chat_tool_env(self):
        """What a chat's tabit-tabs tool needs to reach this server."""
        srv = getattr(self, "_remote_srv", None)
        owner = getattr(getattr(srv, "handler_cls", None), "owner", None)
        return {"TABIT_SOCK": REMOTE_SOCK, "TABIT_OWNER": owner or ""}

    def _chat_tabs_hook(self):
        """For a chat: every Claude, Codex, Grok or Antigravity AI tab as {"id", "title", "group",
        "cli", ...}, or None when tabit is busy. Runs on the GTK thread through
        _remote_call."""
        def work():
            out = []
            for row in self._session_rows():
                if not _is_ai_icon(getattr(row, "icon_name", None)):
                    continue
                cli = self._chat_cli_of(row)
                if not cli:
                    continue
                color = getattr(row, "group_color", None) or ""
                out.append({"id": self._tg_row_id(row), "cli": cli,
                            "key": self._agent_hook_key(row) or "",   # its roster file's name
                            "account": self._ai_account_of(
                                self._ai_cli_path_of(row.argv)[0]) or "",
                            "effort": self._ai_effort_of(row.argv),
                            "title": getattr(row, "title_text", "") or "",
                            "group": _group_label(color, self._group_names) if color else "",
                            "color": color})
            return out
        res = self._remote_call(work)
        return res if isinstance(res, list) else None

    def _chat_cli_of(self, row):
        """"claude", "codex", "grok" or "agy" for an AI tab a chat can show, else None."""
        got = self._ai_cli_path_of(getattr(row, "argv", None))
        if not got:
            return None
        if self._ai_is_claude(got[0]):
            return "claude"
        name = os.path.basename(got[0].rstrip("/"))
        return name if name in ("codex", "grok", "agy") else None

    def _codex_notified(self, row):
        """The session ids the tab's codex named after its turns, oldest first."""
        key = self._agent_hook_key(row)
        try:
            with open(os.path.join(AGENT_HOOK_DIR, key + ".codex")) as f:
                return f.read().split()
        except (OSError, TypeError):
            return []

    _codex_rollouts = {}         # session id: its rollout file, found once

    @classmethod
    def _codex_rollout(cls, argv):
        """The rollout file of the last session in argv that has one, or "".
        The ids are those in the tab's command and those its codex named."""
        for sid in reversed(re.findall(_UUID_RE, " ".join(argv or []))):
            path = cls._codex_rollouts.get(sid)
            if not (path and os.path.isfile(path)):
                found = glob.glob(os.path.join(
                    CODEX_DEFAULT_DIR, "sessions/*/*/*/rollout-*-%s.jsonl" % sid))
                path = cls._codex_rollouts[sid] = max(found) if found else ""
            if path:
                return path
        return ""

    def _chat_model(self, tab_id, model, account=None, effort=None):
        """Switch a tab's model and effort, and its login when asked: tabit
        restarts its claude or codex with --model and the effort, on the
        same conversation, as for a login. None keeps what it has."""
        def work():
            row = self._tg_row_by_id(tab_id)
            got = self._ai_cli_path_of(getattr(row, "argv", None)) if row is not None else None
            if not got:
                return 404, {"error": "that is not an AI tab"}
            name = (self._ai_account_of(got[0]) or "") if account is None else account
            why = self._ai_switch_account(row, name, model, effort)
            return (409, {"error": why}) if why else (200, {"ok": True})
        res = self._remote_call(work, timeout=10)
        if res is None:
            return 503, {"error": "tabit busy"}
        return res if isinstance(res, tuple) else (500, res)

    def _stop_row_bg_task(self, row, task_id):
        """Stop a background shell task for `row` off the GTK thread."""
        key = self._agent_hook_key(row)
        if not key:
            return
        _inner, tmux_sess = self._ai_tmux_unwrap(getattr(row, "argv", None) or [])
        st = getattr(row, "agent_status", None)
        can_ui = bool(tmux_sess) and not getattr(row, "dead", False) and not getattr(row, "_asleep", False) and st not in ("working", "blocked")

        def work():
            self._agent_hook_bg_stop(key, task_id, tmux_sess=tmux_sess, can_ui=can_ui)
            GLib.idle_add(lambda: (self._poll_ai_agent_statuses(), False)[1])

        threading.Thread(target=work, daemon=True).start()

    def _chat_tab_ops(self, op, target=None, body=None):
        """For a chat: manage tabs the way the phone does. op: groups | new |
        close | rename | account | model | sessions | wake | switch | bg_list | bg_stop.
        Gives (code, body). A new tab with no group asked for stays out of groups."""
        body = dict(body or {})
        if op == "model":
            return self._chat_model(target, body.get("model"), body.get("account"),
                                    body.get("effort"))
        if op == "sessions":
            # which ids tabs hold is read on the GTK thread; the session files
            # here, so a folder with many of them does not freeze the window
            used = self._remote_call(self._ai_session_ids_in_use, timeout=10)
            if not isinstance(used, set):    # busy, or it failed: not "none held"
                return 503, {"error": "tabit busy"}
            return 200, {"sessions": self._ai_folder_sessions(
                body.get("cli"), body.get("cwd") or "~", used)}
        if op in ("bg_list", "bg_stop"):
            def hook_info():
                row = self._tg_row_by_id(target)
                if row is None or not _is_ai_icon(getattr(row, "icon_name", None)):
                    return None, None, False, True
                _inner, tmux_sess = self._ai_tmux_unwrap(getattr(row, "argv", None) or [])
                st = getattr(row, "agent_status", None)
                can_ui = bool(tmux_sess) and not getattr(row, "dead", False) and not getattr(row, "_asleep", False) and st not in ("working", "blocked")
                return self._agent_hook_key(row), tmux_sess, can_ui, False
            got = self._remote_call(hook_info, timeout=10)
            if got is None:
                return 503, {"error": "tabit busy"}
            key, tmux_sess, can_ui, missing = got
            if missing:
                return 404, {"error": "that is not an AI tab"}
            if op == "bg_list":
                p = self._agent_hook_bg_meta(key)
                tasks = _bg_task_items(p.get("background_tasks"), p.get("session_id")) if p else []
                return 200, {"tasks": tasks}
            code, out = self._agent_hook_bg_stop(key, body.get("task_id"), tmux_sess=tmux_sess, can_ui=can_ui)
            if code == 200:
                GLib.idle_add(lambda: (self._poll_ai_agent_statuses(), False)[1])
            return code, out

        def work():
            if op == "groups":
                used = {}
                for r in self._session_rows():
                    c = getattr(r, "group_color", None)
                    if c and c not in used:
                        used[c] = _group_label(c, self._group_names)
                free = [c for c in GROUP_COLORS if c not in used]
                return 200, {
                    "groups": [{"color": c, "name": n} for c, n in used.items()],
                    "free": [{"color": c, "hex": GROUP_COLOR_HEX[c]} for c in free],
                }
            if op in ("new", "close", "rename", "account"):
                return self._remote_manage(op, target, body)
            if op == "wake":                 # an AI tab whose AI ended: start it again, going on
                row = self._tg_row_by_id(target)
                if row is None or not _is_ai_icon(getattr(row, "icon_name", None)):
                    return 404, {"error": "that is not an AI tab"}
                if getattr(row, "dead", False):
                    self._ai_wake(row)
                elif getattr(row, "_asleep", False):
                    row._wake_on_exit = True    # still on its way to sleep: wakes once it has
                return 200, {"ok": True}
            if op == "switch":               # another AI in the same tab
                row = self._tg_row_by_id(target)
                if row is None or not _is_ai_icon(getattr(row, "icon_name", None)):
                    return 404, {"error": "that is not an AI tab"}
                why, resumed = self._ai_switch_cli(row, body.get("cli"))
                return (409, {"error": why}) if why else (200, {"ok": True, "resumed": resumed})
            return 404, {"error": "unknown action"}
        def from_chat():
            self._from_chat = True       # a chat may open a tab that skips permission questions; the phone page may not
            try:
                return work()
            finally:
                self._from_chat = False
        res = self._remote_call(from_chat, timeout=10)
        if res is None:
            return 503, {"error": "tabit busy"}
        if not isinstance(res, tuple):
            return 500, res
        return res

    def _chat_tab_hook(self, tab_id, text=None, key=None, queue=False, screen=False):
        """For a chat: info about an AI tab; with text, type a line into it;
        with key, press one. Info is {"title", "status", "transcript",
        "cli"} (a blocked tab adds "screen", its last lines) or {"error"}; the others give (code, body). queue: a busy tab
        takes the line too (Claude Code holds it), only a question stops it.
        screen: the info has the last lines in any status.
        Runs on the GTK thread through _remote_call."""
        acts = text is not None or key is not None

        def work():
            row = self._tg_row_by_id(tab_id)
            if row is None or not _is_ai_icon(getattr(row, "icon_name", None)):
                return (404, {"error": "that is not an AI tab"}) if acts else \
                    {"error": "that is not an AI tab"}
            status = "exited" if getattr(row, "dead", False) else \
                "unknown" if getattr(row, "_asleep", False) else \
                getattr(row, "agent_status", None) or "unknown"
            waking = status in ("idle", "ready", "unknown") and self._ai_waking(row)
            if waking:
                status = "unknown"          # a menu it shows (login, trust) still counts
            if not acts:
                cli = self._chat_cli_of(row)
                info = {"title": getattr(row, "title_text", "") or tab_id,
                        "status": status, "cli": cli or "",
                        "transcript": self._codex_rollout(
                            list(row.argv or []) + self._codex_notified(row)) if cli == "codex"
                        else getattr(row, "_agent_hook_tx", "") or ""}
                if cli == "agy":         # found off the GTK thread, below
                    info["_agy"] = (list(row.argv or []), self._ai_tmux_unwrap(row.argv or [])[1],
                                    getattr(row, "pid", None))
                if cli == "codex" and not info["transcript"]:
                    # notify fails with E2BIG on large turns: fall back to /proc off the GTK thread
                    info["_codex"] = (self._ai_tmux_unwrap(row.argv or [])[1],
                                      getattr(row, "pid", None))
                if status == "background":
                    info["bg"] = self._agent_hook_bg(row)    # which work still runs
                if getattr(row, "_asleep", False):
                    info["asleep"] = True                   # a chat line wakes it
                term = getattr(row, "term", None)
                if waking:
                    info["waking"] = True   # the chat holds its lines meanwhile
                if (status == "blocked" or screen) and term is not None and self._remote_send_on:
                    # the menu the tab waits on, so the chat can show it (typing switch: as the screen)
                    info["screen"] = self._term_tail_text(term, 60).rstrip().splitlines()[-40:]
                return info
            if key is not None:
                return self._remote_act(tab_id, "key", {"key": key})
            if waking and text is not None:
                return 409, {"error": "that tab is waking up: wait a moment"}
            if status == "blocked" or (status == "working" and not queue):
                return 409, {"error": "that tab is %s: %s" % (
                    "asking something" if status == "blocked" else "busy",
                    "answer it in the tab" if status == "blocked" else "wait for it")}
            return self._remote_act(tab_id, "send", {"text": text})
        res = self._remote_call(work)
        if res is None:
            return (503, {"error": "tabit busy"}) if acts else {"error": "tabit busy"}
        if acts and not isinstance(res, tuple):
            return 500, res                 # the exception text
        if isinstance(res, dict) and "_agy" in res:
            res["transcript"] = self._agy_tab_transcript(tab_id, *res.pop("_agy"))
        if isinstance(res, dict) and "_codex" in res:
            res["transcript"] = self._codex_tab_transcript(tab_id, *res.pop("_codex"))
        return res

    _agy_looked = {}         # tab id: (when, the transcript found then)
    _codex_looked = {}       # tab id: (when, the rollout found via /proc)

    @classmethod
    def _codex_tab_transcript(cls, tab_id, session, pid):
        """Fallback rollout lookup when codex's notify hook did not run
        (for example, E2BIG on a large turn). Reads /proc at most once per
        AGY_LOOK_SEC, off the GTK thread, and only adopts a unique open file."""
        when, path = cls._codex_looked.get(tab_id, (0, ""))
        if time.time() - when < AGY_LOOK_SEC:
            return path
        sid = cls._ai_hunt_scan([(tab_id, "codex", session, pid)]).get(tab_id)
        path = cls._codex_rollout([sid]) if sid else ""
        cls._codex_looked[tab_id] = (time.time(), path)
        return path

    @classmethod
    def _agy_tab_transcript(cls, tab_id, argv, session, pid):
        """The transcript of the conversation an agy tab holds open, or the
        one its command resumes; "" before the first message. agy picks a
        new id for each conversation, and the running agy holds its
        conversations/<id>.db open. Looked up once per AGY_LOOK_SEC: it
        reads /proc. Not on the GTK thread."""
        when, path = cls._agy_looked.get(tab_id, (0, ""))
        if time.time() - when < AGY_LOOK_SEC:
            return path
        sid = cls._ai_hunt_scan([(tab_id, "agy", session, pid)]).get(tab_id)
        if not sid:
            m = re.findall(r"--conversation\s+(%s)" % _UUID_RE, " ".join(argv))
            sid = m[-1] if m else None
        path = AGY_TRANSCRIPT % sid if sid else ""
        cls._agy_looked[tab_id] = (time.time(), path)
        return path

    def _chat_screen_ansi(self, tab_id):
        """An AI tab's screen with its colours, for the chat to find Claude's
        guess at the next message; "" when it has none. Only a tab in tmux:
        this VTE does not say which letters are faint. The screen comes with
        the typing switch, as on the phone page. Not on the GTK thread."""
        if not self._remote_send_on:
            return ""

        def work():
            row = self._tg_row_by_id(tab_id)
            if row is None or not _is_ai_icon(getattr(row, "icon_name", None)):
                return None
            return self._row_tmux_session(row)
        name = self._remote_call(work)
        pane = name and self._tmux_pane_ansi(name)
        return pane["ansi"] if pane else ""

    def _remote_page(self, name=REMOTE_PAGE):
        for d in self._agent_detect_roots():
            path = os.path.join(d, name)
            if os.path.isfile(path):
                with open(path, "rb") as f:
                    return f.read()
        return None

    def _remote_icon(self, path):
        """(content type, bytes) for one of REMOTE_ICONS, or None."""
        name, size = REMOTE_ICONS[path]
        src = next((os.path.join(d, name) for d in self._agent_detect_roots()
                    if os.path.isfile(os.path.join(d, name))), None)
        if src is None:
            return None
        try:
            if size is None:
                with open(src, "rb") as f:
                    return "image/svg+xml", f.read()
            pb = GdkPixbuf.Pixbuf.new_from_file_at_size(src, size, size)
            return "image/png", bytes(pb.save_to_bufferv("png", [], [])[1])
        except (OSError, GLib.Error):
            return None

    def _remote_sync(self):
        """Start or stop serving to match the setting."""
        conf = self._load_settings()
        # read once here (start, Save), not on every request
        self._remote_send_on = bool(conf.get("remote_send"))
        self._remote_files_on = bool(conf.get("remote_files"))
        want = bool(conf.get("remote_enabled"))
        if not want:
            self._remote_fresh()
        self._remote_want = want
        if want:
            self._local_start()             # this computer's browser: no Tailscale needed
        else:
            self._local_stop()
        if want and self._remote_srv is None:
            self._remote_start()
        elif not want and getattr(self, "_remote_tried", False):
            # only undo what tabit did: never touch a Serve setup it did not make
            self._remote_tried = False
            self._remote_stop(unpublish=True)
            self._remote_label.hide()

    def _remote_fresh(self):
        """A fresh "on" (Remote off, or Save): setup may ask, run each step
        and open the Serve page once more. Until then it does each at most
        once, so a retry every minute never nags."""
        self._remote_declined = False
        self._remote_agreed = False
        self._remote_link_opened = False
        self._remote_steps_done = set()
        self._remote_pending = None

    def _remote_decline(self):
        """GTK thread: the setup was declined, so Remote goes off for good
        (the setting says so too) instead of asking at every start."""
        self._remote_want = False
        self._remote_tried = False          # nothing published: nothing to undo
        self._save_settings({"remote_enabled": False})
        return False

    def _remote_ts(self, job):
        """Run a `tailscale` job off the GTK thread, one at a time, in order.

        An "on" and an "off" in quick succession must not finish the wrong
        way round, so the jobs share a lock, and each looks at what is
        wanted now, not at what was wanted when it was queued.
        """
        lock = self.__dict__.setdefault("_remote_ts_lock", threading.Lock())

        def run():
            with lock:
                job()

        threading.Thread(target=run, daemon=True).start()

    @staticmethod
    def _local_key():
        """The secret in the 127.0.0.1 link; kept, so a bookmark and the
        browser's cookie still work after a restart."""
        path = os.path.join(CONFIG_DIR, "remote-local-key")
        try:
            with open(path, encoding="ascii") as f:
                key = f.read().strip()
            if len(key) >= 32:
                return key
        except (OSError, ValueError):
            pass
        key = secrets.token_urlsafe(32)
        os.makedirs(CONFIG_DIR, exist_ok=True)
        fd = os.open(path + ".tmp", os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w", encoding="ascii") as f:
            f.write(key)
        os.replace(path + ".tmp", path)
        return key

    def _local_start(self):
        """Serve the Remote pages on 127.0.0.1 too, whatever Tailscale does."""
        if self._local_srv is not None:
            return
        handler = type("LocalHandler", (_RemoteHandler,),
                       {"app": self, "stop": threading.Event(), "owner": None,
                        "_streams": [], "_chat_streams": [],
                        "_streams_lock": threading.Lock()})
        try:
            handler.local_key = self._local_key()
            try:
                srv = _LocalServer(("127.0.0.1", REMOTE_LOCAL_PORT), handler)
            except OSError:                 # the port is taken: any free one
                srv = _LocalServer(("127.0.0.1", 0), handler)
        except OSError as e:
            print(f"tabit: local Remote did not start: {e}", file=sys.stderr)
            return
        srv.handler_cls = handler
        self._local_srv = srv
        self._local_url = f"http://127.0.0.1:{srv.server_address[1]}/?key={handler.local_key}"
        threading.Thread(target=srv.serve_forever, daemon=True).start()

    def _local_stop(self):
        srv, self._local_srv = self._local_srv, None
        self._local_url = ""
        if srv is not None:
            srv.handler_cls.stop.set()      # ends open streams
            srv.shutdown()
            srv.server_close()

    def _remote_start(self):
        self._remote_tried = True
        try:
            os.unlink(REMOTE_SOCK)
        except OSError:
            pass
        # its own stream list: an old server's streams must not count here
        handler = type("Handler", (_RemoteHandler,),
                       {"app": self, "stop": threading.Event(), "owner": None,
                        "_streams": [], "_chat_streams": [],
                        "_streams_lock": threading.Lock()})
        try:
            srv = _RemoteServer(REMOTE_SOCK, handler)
            os.chmod(REMOTE_SOCK, 0o600)
        except OSError as e:
            self._remote_fail(None, str(e))
            return
        srv.handler_cls = handler
        self._remote_srv = srv
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self._remote_show("connecting", "asking Tailscale to publish it")

        def publish():
            if self._remote_srv is not srv:     # turned off while queued
                return
            # what the user must still do, found again on each try
            self._remote_pending = None
            try:
                problem = self._tailscale_prepare(srv)
            except Exception as e:          # tailscaled half up: a minute may fix it
                problem = f"retry:Tailscale setup: {e or type(e).__name__}"
            if problem:
                retry = problem.startswith("retry:")
                GLib.idle_add(self._remote_fail, srv, problem.removeprefix("retry:"), retry)
                return
            if self._remote_srv is not srv:     # turned off during the setup
                return
            try:
                # who may look: this login only, not everyone on the tailnet
                owner = self._tailscale_owner(json.loads(subprocess.run(
                    ["tailscale", "status", "--json"], stdin=subprocess.DEVNULL,
                    capture_output=True, text=True, timeout=10).stdout or "{}"))
                if not owner:
                    # also just after tailscaled starts: a retry in a minute
                    raise RuntimeError("Tailscale is not logged in here")
                handler.owner = owner
                # set up already (by sudo once, see below): nothing to send,
                # and a newer Tailscale would refuse the same setup from us
                try:
                    url = self._serve_url_of(json.loads(subprocess.run(
                        ["tailscale", "serve", "status", "--json"],
                        stdin=subprocess.DEVNULL, capture_output=True, text=True,
                        timeout=10).stdout or "{}"))
                except ValueError:
                    url = ""
                ok, out = bool(url), ""
                argv = ["tailscale", "serve", "--bg", "unix:" + REMOTE_SOCK]
                if not ok:
                    # one mapping for the whole site: https://<host>.ts.net/ -> socket
                    r = subprocess.run(argv, stdin=subprocess.DEVNULL,
                                       capture_output=True, text=True, timeout=20)
                    out = (r.stdout + r.stderr).strip()
                    url = next((w for w in out.split()
                                if w.startswith("https://")), "")
                    ok = r.returncode == 0 and url
                done = self.__dict__.setdefault("_remote_steps_done", set())
                if not ok and re.search(r"must be root", out, re.I) and "serve" not in done:
                    # Tailscale 1.106+ serves a unix socket only for root:
                    # once with the password, then tailscaled keeps it
                    done.add("serve")
                    GLib.idle_add(self._remote_show, "connecting",
                                  "asking for your password")
                    try:
                        out = self._sudo(argv, 180, prompt=(
                            "Tailscale needs your password once, to pass "
                            "tabit Remote on to tabit:")).strip()
                    except RuntimeError as e:
                        GLib.idle_add(self._remote_fail, srv,
                                      f"needs your password once ({e}): turn "
                                      "Remote off and on to try again", False)
                        return
                    url = next((w for w in out.split()
                                if w.startswith("https://")), "")
                    ok = bool(url)
                if not ok and re.search(r"denied|must be root|operator", out, re.I):
                    # a minute changes nothing, so say it once
                    GLib.idle_add(self._remote_fail, srv,
                                  out.splitlines()[-1] if out else "tailscale serve was refused",
                                  False)
                    return
            except subprocess.TimeoutExpired as e:
                # Serve not enabled for the tailnet: it prints a link and waits
                out = "".join(x.decode() if isinstance(x, bytes) else (x or "")
                              for x in (e.stdout, e.stderr))
                link = next((w for w in out.split()
                             if "login.tailscale.com" in w), "")
                ok, url = False, ""
                if link:
                    self._remote_pending = ("turn on Serve for your tailnet", link)
                if link and not getattr(self, "_remote_link_opened", False):
                    # one click in the browser; the 60 s retry picks it up
                    # (once: the next retries must not pile up pages)
                    self._remote_link_opened = True
                    GLib.idle_add(lambda: (self._open_uri(link), False)[1])
                out = ("Enable Serve in the browser page that opened ("
                       + link + "), tabit retries in a minute") if link \
                    else "tailscale serve did not answer"
            except Exception as e:          # never left serving with no owner: retry
                ok, url, out = False, "", str(e) or type(e).__name__
            GLib.idle_add(self._remote_published, srv, ok, url, out)

        self._remote_ts(publish)

    def _remote_ask(self, title, body):
        """Worker thread: ask Yes/No on the GTK thread and wait for it."""
        box, done = [], threading.Event()

        def ask():
            d = Gtk.MessageDialog(transient_for=self, modal=True,
                                  message_type=Gtk.MessageType.QUESTION,
                                  buttons=Gtk.ButtonsType.YES_NO, text=title)
            d.format_secondary_text(body)

            def on_resp(dlg, resp):
                box.append(resp == Gtk.ResponseType.YES)
                dlg.destroy()
                done.set()
            d.connect("response", on_resp)
            d.show_all()
            return False
        GLib.idle_add(ask)
        done.wait()
        return box[0]

    @staticmethod
    def _serve_url_of(st):
        """https://<host>/ when `tailscale serve status --json` already sends
        this host's https:443 "/" to tabit's socket, else ""."""
        if not isinstance(st, dict):
            return ""
        for hostport, web in (st.get("Web") or {}).items():
            root = ((web or {}).get("Handlers") or {}).get("/") or {}
            if hostport.endswith(":443") and root.get("Proxy") == "unix:" + REMOTE_SOCK:
                return "https://" + hostport.removesuffix(":443") + "/"
        return ""

    def _sudo(self, argv, timeout, prompt=None):
        """sudo -A with tabit's password window (prompt: its text, no "%");
        output text, or raise."""
        env = os.environ.copy()
        askpass = self._sudo_askpass_path()
        if askpass:
            env["SUDO_ASKPASS"] = askpass
        ask = ["-p", prompt] if prompt else []
        r = subprocess.run(["sudo", "-A", *ask, *argv], stdin=subprocess.DEVNULL,
                           capture_output=True, text=True, timeout=timeout, env=env)
        if r.returncode != 0:
            raise RuntimeError(((r.stderr or r.stdout).strip().splitlines() or
                                ["failed"])[-1])
        return r.stdout

    @staticmethod
    def _tailscale_accounts(text=None):
        """(account in use or None, the other accounts known here), from
        `tailscale switch --list`: ID, Tailnet, Account, a * on the one in
        use."""
        if text is None:
            try:
                text = subprocess.run(
                    ["tailscale", "switch", "--list"], stdin=subprocess.DEVNULL,
                    capture_output=True, text=True, timeout=5).stdout
            except (OSError, subprocess.SubprocessError):
                return None, []
        current, others = None, []
        for line in text.splitlines()[1:]:
            bits = line.split()
            if len(bits) < 3:
                continue
            acct = bits[-1]
            if acct.endswith("*"):
                current = acct.rstrip("*")
            else:
                others.append(acct)
        return current, others

    @staticmethod
    def _tailscale_owner(st):
        """The login of this computer's Tailscale user, from `tailscale
        status --json`, or None. Just after tailscaled starts its "User"
        is null, and the owner is not known yet."""
        if not isinstance(st, dict):
            return None
        me = (st.get("Self") or {}).get("UserID")
        return ((st.get("User") or {}).get(str(me)) or {}).get("LoginName") or None

    @staticmethod
    def _tailscale_state_from(st):
        """What Settings shows of Tailscale, from `tailscale status --json`
        read as a dict (None: tailscaled did not answer). {"state", "text",
        "notes"}; state is one of ok, offline, starting, off, login,
        approve, daemon, other."""
        if st is None:
            return {"state": "daemon", "text": "not running on this computer (tailscaled)",
                    "notes": []}
        bs = st.get("BackendState") or ""
        me = st.get("Self") or {}
        name = (me.get("DNSName") or "").rstrip(".") or me.get("HostName") or ""
        ip = (me.get("TailscaleIPs") or [""])[0]
        notes = [str(h) for h in (st.get("Health") or []) if h][:3]
        if bs == "Running" and me.get("Online") is False:
            state, text = "offline", "on, but not connected"
        elif bs == "Running":
            state, text = "ok", " · ".join(x for x in ("on", name, ip) if x)
        else:
            state, text = {
                "Stopped": ("off", "off"),
                "Starting": ("starting", "starting…"),
                "NeedsLogin": ("login", "not logged in (use Switch account below)"),
                "NeedsMachineAuth": ("approve", "waits for approval in the admin console"),
            }.get(bs, ("other", bs or "no state"))
        return {"state": state, "text": text, "notes": notes}

    def _tailscale_state(self):
        """_tailscale_state_from for this computer; not on the GTK thread."""
        if not shutil.which("tailscale"):
            return {"state": "missing", "text": "not installed", "notes": []}
        try:
            r = subprocess.run(["tailscale", "status", "--json"], stdin=subprocess.DEVNULL,
                               capture_output=True, text=True, timeout=10)
            st = json.loads(r.stdout)
        except (OSError, subprocess.SubprocessError, ValueError):
            st = None
        return self._tailscale_state_from(st if isinstance(st, dict) else None)

    def _tailscale_up(self):
        """Turn Tailscale on again, keeping this computer's settings. A
        bare `tailscale up` may be refused when settings differ from the
        defaults (an exit node); it then prints the command that names
        them all, and that one runs. Never --reset: it drops them."""
        def run(argv):
            r = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True,
                               text=True, timeout=60)
            return r.returncode, (r.stdout + r.stderr).strip()
        argv = ["tailscale", "up"]
        code, out = run(argv)
        if code == 0:
            return
        full = next((ln.strip() for ln in out.splitlines()
                     if ln.strip().startswith(("tailscale up ", "sudo tailscale up "))
                     and "--reset" not in ln), "")
        if full:
            try:
                argv = shlex.split(full.removeprefix("sudo "))
            except ValueError:
                raise RuntimeError("could not read the command tailscale up gave")
            code, out = run(argv)
            if code == 0:
                return
        if re.search(r"access denied|permission|must be root|not the operator", out, re.I):
            self._sudo(argv, 120)           # no operator here: with the password
            return
        raise RuntimeError((out.splitlines() or ["tailscale up failed"])[-1])

    def _tailscale_account_cmd(self, argv, timeout=30):
        """Run `tailscale switch/logout ...`: as the operator, else with
        sudo. Output text, or raise."""
        r = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True,
                           text=True, timeout=timeout)
        out = (r.stdout + r.stderr).strip()
        if r.returncode == 0:
            return out
        if re.search(r"denied|operator|root|permission", out, re.I):
            return self._sudo(argv, timeout)
        raise RuntimeError((out.splitlines() or ["failed"])[-1])

    def _remote_restart(self):
        """GTK thread: Remote reads the account it lets in at start, so a
        new account needs a fresh start."""
        if getattr(self, "_remote_want", False):
            self._remote_stop(unpublish=False)
            self._remote_fresh()
            self._remote_start()
        return False

    def _tailscale_prepare(self, srv):
        """Worker thread: get Tailscale ready, asking first. None when it is;
        else why not ("retry:" in front when a minute may fix it).

        installed? -> official install script (sudo). daemon up? ->
        systemctl (sudo). may this user run tailscale? -> `tailscale set
        --operator=$USER` (sudo). logged in? -> `tailscale up` as this user
        (no sudo), its login page opened in the browser. Each sudo step runs
        at most once per "on", and nothing runs once Remote is off again.
        """
        user = os.environ.get("USER") or GLib.get_user_name()
        progress = lambda text: GLib.idle_add(self._remote_show, "connecting", text)
        asked = []
        done = self.__dict__.setdefault("_remote_steps_done", set())

        def consent(steps):
            if asked:
                return asked[0]
            if getattr(self, "_remote_declined", False):
                return False
            if getattr(self, "_remote_agreed", False):
                return True                 # a Yes holds until a fresh "on"
            ok = self._remote_ask(
                "Set up Tailscale for tabit Remote?",
                "Remote needs Tailscale ready on this computer. tabit will:\n\n"
                + "\n".join("  • " + x for x in steps)
                + "\n\nSteps that change the system ask for your password (sudo).")
            asked.append(ok)
            self._remote_agreed = ok
            if not ok:
                self._remote_declined = True
                GLib.idle_add(self._remote_decline)
            return ok

        def step(name, text, argv, timeout):
            if self._remote_srv is not srv:
                raise RuntimeError("Remote was turned off")
            if name in done:
                # it ran and did not fix it: once more will not either
                raise RuntimeError(text.rstrip("…") + " did not help")
            done.add(name)
            progress(text)
            self._sudo(argv, timeout)

        def status():
            r = subprocess.run(["tailscale", "status", "--json"],
                               stdin=subprocess.DEVNULL, capture_output=True,
                               text=True, timeout=10)
            try:
                return json.loads(r.stdout), r.stderr
            except ValueError:
                return None, r.stderr or r.stdout

        def operator():
            """OperatorUser, or None when it cannot be read."""
            r = subprocess.run(["tailscale", "debug", "prefs"], stdin=subprocess.DEVNULL,
                               capture_output=True, text=True, timeout=10)
            try:
                return json.loads(r.stdout).get("OperatorUser")
            except (ValueError, AttributeError):
                return None

        manage = f"let {user} run Tailscale and its Serve without sudo"
        login = "open a Tailscale login page in your browser if needed"
        try:
            if not shutil.which("tailscale"):
                if not consent([
                        "install Tailscale (official script from "
                        "tailscale.com: adds its apt repository)",
                        "start the Tailscale service", manage, login]):
                    return "Tailscale is not installed (setup declined)"
                step("install", "installing Tailscale…",
                     ["sh", "-c", "curl -fsSL https://tailscale.com/install.sh | sh"], 900)
                if not shutil.which("tailscale"):
                    return "Tailscale did not install"
            st, err = status()
            if st is None:
                active = subprocess.run(
                    ["systemctl", "is-active", "tailscaled"], stdin=subprocess.DEVNULL,
                    capture_output=True, text=True, timeout=10).stdout.strip()
                if active == "activating":      # e.g. just after a boot
                    return "retry:Tailscale is starting"
                if active != "active":
                    if not consent(["start the Tailscale service", manage, login]):
                        return "the Tailscale service is not running (setup declined)"
                    step("start", "starting Tailscale…",
                         ["systemctl", "enable", "--now", "tailscaled"], 60)
                    for _ in range(10):
                        time.sleep(1)
                        st, err = status()
                        if st is not None:
                            break
                if st is None:
                    # running but not answering: say why, do not loop
                    # (the minute retry still runs: just after a restart
                    # it answers soon)
                    why = ((err or "").strip().splitlines() or ["?"])[-1]
                    # denied stays denied; anything else may pass soon
                    return ("" if re.search(r"denied|permission", why, re.I) else "retry:") \
                        + "Tailscale does not answer: " + why
            if operator() != user:              # unknown counts as no
                if not consent([manage, login]):
                    return f"{user} may not run Tailscale (setup declined)"
                step("operator", "letting you run Tailscale…",
                     ["tailscale", "set", f"--operator={user}"], 30)
            state = st.get("BackendState")
            if self._load_settings().get("tailscale_off"):
                if state != "Running":
                    # turned off in Settings: Remote does not turn it on
                    # again (nor while it starts, after a restart)
                    return "retry:Tailscale is off (turned off in Settings > Remote)"
                # on again some other way (the command line, a login)
                GLib.idle_add(self._save_settings, {"tailscale_off": False})
            if state == "Starting":
                return "retry:Tailscale is starting"
            if state == "NeedsMachineAuth":
                self._remote_pending = ("approve this computer in Tailscale",
                                        TAILSCALE_MACHINES_URL)
                return ("retry:this computer waits for approval in the "
                        "Tailscale admin console")
            if state != "Running":              # NeedsLogin, Stopped, NoState
                if not consent([login]):
                    return "Tailscale is not logged in (setup declined)"
                if self._remote_srv is not srv:
                    return "Remote was turned off"
                if "login" in done:
                    return "Tailscale login did not finish"
                done.add("login")
                progress("log in to Tailscale in your browser…")
                # as the operator, no sudo; no flags, so it keeps the
                # settings this computer already has
                p = subprocess.Popen(["tailscale", "up"],
                                     stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT, text=True)
                # ended with Remote (and tabit): its login link dies with it,
                # and a next start runs a fresh one
                self._remote_login_proc = p
                # `tailscale up` waits for the login with no output: a
                # watchdog ends it after 10 minutes, or when Remote goes off
                ended = threading.Event()

                def watchdog():
                    deadline = time.time() + 600
                    while not ended.wait(1):
                        if time.time() > deadline or self._remote_srv is not srv:
                            p.terminate()
                            if not ended.wait(3):
                                p.kill()
                            return
                threading.Thread(target=watchdog, daemon=True).start()
                opened, said = False, []
                try:
                    for line in p.stdout:
                        if line.strip():
                            said.append(line.strip())
                        url = next((w for w in line.split()
                                    if w.startswith("https://login.tailscale.com/")), "")
                        if url and not opened:
                            opened = True
                            self._remote_pending = ("log in to Tailscale", url)
                            GLib.idle_add(lambda u=url: (self._open_uri(u), False)[1])
                            progress("log in to Tailscale in the browser page that opened")
                    code = p.wait()
                finally:
                    ended.set()
                    p.stdout.close()
                    self._remote_login_proc = None
                if code != 0:
                    # its own words: e.g. it wants this computer's other
                    # non-default settings spelled out
                    return "Tailscale login: " + (said[-1] if said else "did not finish")
                st, err = status()
                if not st or st.get("BackendState") != "Running":
                    return "Tailscale is still not logged in"
                self._remote_pending = None     # logged in: that page is done
        except (OSError, RuntimeError, subprocess.SubprocessError) as e:
            return f"Tailscale setup: {e}"
        return None

    def _remote_published(self, srv, ok, url, out):
        if srv is not self._remote_srv:     # stopped in the meantime
            return False
        if ok:
            self._remote_fails = 0
            self._remote_url = url
            self._remote_pending = None
            self._remote_show("online", url + "\nonly " + srv.handler_cls.owner)
        else:
            self._remote_fail(srv, out.splitlines()[-1] if out
                              else "tailscale serve failed")
        return False

    def _remote_fail(self, srv, detail, retry=True):
        """Show why, stop serving, and try again in a minute (tailscaled may
        still be starting after a reboot). retry=False for a setup the user
        declined or that needs them: asking again every minute would nag."""
        if srv is not None:
            if srv is not self._remote_srv:
                return False                # an old job's news: not this server
            self._remote_stop(unpublish=False)
        # declined: the setting is off now, so this is not a failure
        self._remote_show("failed" if getattr(self, "_remote_want", False) else "off", detail)
        print(f"[remote] failed: {detail}", file=sys.stderr)
        if not retry:
            return False

        def retry():
            if getattr(self, "_remote_want", False) and self._remote_srv is None:
                self._remote_start()
            return False

        # soon at first (Tailscale just restarted, a boot), then each minute
        self._remote_fails = getattr(self, "_remote_fails", 0) + 1
        GLib.timeout_add_seconds(10 if self._remote_fails <= 3 else 60, retry)

    def _remote_stop(self, unpublish):
        srv, self._remote_srv = self._remote_srv, None
        self._remote_url = ""
        login = getattr(self, "_remote_login_proc", None)
        if login is not None and login.poll() is None:
            login.terminate()
        if srv is not None:
            srv.handler_cls.stop.set()      # ends open /api/events streams
            srv.shutdown()
            srv.server_close()
            try:
                os.unlink(REMOTE_SOCK)
            except OSError:
                pass
        if unpublish:
            def off():
                if getattr(self, "_remote_want", False):
                    return                  # turned on again meanwhile
                # tabit owns the https:443 mapping on this host
                subprocess.run(["tailscale", "serve", "--https=443", "off"],
                               stdin=subprocess.DEVNULL, capture_output=True,
                               timeout=20)
            self._remote_ts(off)

    def _remote_show(self, state, detail):
        color = {"online": "#9ece6a", "connecting": "#e0af68",
                 "off": "#565f89"}.get(state, "#f7768e")
        text = {"online": "Remote on", "off": "Remote off",
                "connecting": "Remote: " + detail if detail and len(detail) < 60
                else "Remote starting",
                }.get(state, "Remote failed")
        self._remote_detail = detail
        host = self._remote_url.split("//")[-1].split(".")[0]
        pending = getattr(self, "_remote_pending", None) if state != "online" else None
        if pending:
            # the setup waits for the user: say for what, with the page
            text = "Remote: " + pending[0]
        text = GLib.markup_escape_text(text)
        self._remote_label.set_markup(
            f'<span foreground="{color}">\u25cf</span> {text}'
            + (f" · {GLib.markup_escape_text(host)}" if host and state == "online" else "")
            + (f' · {self._link_markup(pending[1], "open")}' if pending else ""))
        self._remote_label.set_tooltip_text(
            detail + (f"\n{pending[1]}" if pending else ""))
        self._remote_label.show()

    @staticmethod
    def _link_markup(url, text=None):
        """A Pango link; a URL keeps its & etc. only when escaped."""
        u = GLib.markup_escape_text(url)
        return f'<a href="{u}">{GLib.markup_escape_text(text) if text else u}</a>'

    @staticmethod
    def _screen_sessions():
        """Running GNU screen sessions as (name, attached) pairs.

        `screen -ls` marks each one (Attached) or (Detached); a session
        somebody is on is worth saying so, since the pick list offers to
        kill it.
        """
        try:
            out = subprocess.run(["screen", "-ls"], capture_output=True,
                                 text=True, timeout=2)
        except (OSError, subprocess.SubprocessError):
            return []
        found = []
        for line in out.stdout.splitlines():
            # "\t12345.ap-ttyUSB0\t(date)\t(Attached)"
            m = re.match(r"^\s*\d+\.(\S+)", line)
            if m:
                found.append((m.group(1), "(Attached)" in line))
        return found

    @staticmethod
    def _copy_to_clipboard(text):
        if not text:
            return
        clip = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
        clip.set_text(text, -1)
        clip.store()

    def _clear_copied_flash(self):
        fn = getattr(self, "_copied_flash", None)
        self._copied_flash = None
        if fn:
            fn()

    def _copy_name_button(self, name, tip="Copy session name"):
        """Copy-icon button; flashes a dim 'copied' for 3s. No focus ring."""
        wrap = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL)
        btn = Gtk.Button.new_from_icon_name("edit-copy-symbolic",
                                            Gtk.IconSize.MENU)
        btn.set_relief(Gtk.ReliefStyle.NONE)
        btn.set_can_focus(False)
        btn.set_focus_on_click(False)
        btn.set_tooltip_text(tip)
        lab = Gtk.Label(label="copied")
        lab.get_style_context().add_class("session-sub")
        lab.set_no_show_all(True)
        lab.hide()
        timer = {"id": None}

        def hide_flash():
            if timer["id"] is not None:
                GLib.source_remove(timer["id"])
                timer["id"] = None
            lab.hide()
            btn.show()

        def on_timeout():
            if getattr(self, "_copied_flash", None) is hide_flash:
                self._copied_flash = None
            hide_flash()
            return False

        def on_click(_b):
            self._clear_copied_flash()
            self._copy_to_clipboard(name)
            btn.hide()
            lab.show()
            self._copied_flash = hide_flash
            timer["id"] = GLib.timeout_add(3000, on_timeout)

        btn.connect("clicked", on_click)
        wrap.pack_start(btn, False, False, 0)
        wrap.pack_start(lab, False, False, 0)
        return wrap

    def _confirm_kill(self, parent, text):
        d = Gtk.MessageDialog(
            transient_for=parent, modal=True,
            message_type=Gtk.MessageType.QUESTION,
            buttons=Gtk.ButtonsType.NONE, text=text)
        d.format_secondary_text("Its running programs will be terminated.")
        d.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                      "Kill", Gtk.ResponseType.OK)
        d.set_default_response(Gtk.ResponseType.CANCEL)
        resp = d.run()
        d.destroy()
        return resp == Gtk.ResponseType.OK

    def _on_add_command(self, _btn):
        dialog = Gtk.Dialog(title="New command session", transient_for=self,
                            modal=True)
        dialog.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                           "Run", Gtk.ResponseType.OK)
        entry = Gtk.Entry(placeholder_text="e.g. ssh root@192.168.1.1",
                          margin=12, width_chars=40)
        dialog.get_content_area().add(entry)
        self._dialog_enter_is_ok(dialog)
        dialog.show_all()
        if dialog.run() == Gtk.ResponseType.OK:
            cmd = entry.get_text().strip()
            if cmd:
                parts = cmd.split(maxsplit=1)
                self._add_session(parts[0], ["/bin/sh", "-c", cmd],
                                  ICON_COMMAND,
                                  sub=parts[1] if len(parts) > 1 else None)
        dialog.destroy()

    @staticmethod
    def _connect_tmux_argv(session_name, cmd_str):
        """Attach-or-create argv for a Connect tab.

        Stored in sessions.json and replayed on every restart, so it must
        never kill the session: `-A` attaches when it is already running and
        only reconnects the device when it is gone.
        """
        return ["tmux", "new-session", "-A", "-s", session_name,
                f"{cmd_str}; exec bash"]

    @staticmethod
    def _tmux_session_category(name):
        """Bucket a tmux session for the +tmux picker filter."""
        if name.startswith("ai-"):
            return "ai"
        if name.startswith("conn-"):
            return "connect"
        return "other"

    @staticmethod
    def _tmux_ai_cli(name):
        """Agent CLI encoded in `ai-{cli}-{folder}-{digest}` session names."""
        rest = name[3:] if name.startswith("ai-") else name
        bits = rest.split("-")
        return bits[0] if bits and bits[0] else "ai"

    @staticmethod
    def _tmux_connect_sn(name):
        """Serial/SN from `conn-{sn}` Connect-in-tmux sessions."""
        if name.startswith("conn-") and len(name) > 5:
            return name[5:]
        return name

    # --- M2: sidebar chrome for AI / Connect in work groups ---------------
    # Groups are work content (may mix AI, Connect, Serial…). Do NOT auto-
    # create type mega-groups. Focus inheritance for new tabs lives in
    # _place_tab_row. Below: recognize AI/Connect rows via icons/labels.

    @staticmethod
    def _tmux_session_from_argv(argv):
        """Best-effort tmux session name from a tab argv."""
        if not argv:
            return None
        if argv[0] == "tmux":
            for flag in ("-s", "-t"):
                try:
                    i = argv.index(flag)
                except ValueError:
                    continue
                if i + 1 < len(argv) and argv[i + 1]:
                    return re.sub(r"^=(.*?):?$", r"\1", argv[i + 1])
            return None
        if (len(argv) >= 3 and argv[0] in ("/bin/sh", "sh")
                and argv[1] == "-c" and isinstance(argv[2], str)):
            cmd = argv[2]
            # a tmux tab tabit made starts with tmux; any other command
            # (ssh to a remote tmux, echo ...) holds no local session
            if not re.match(r"\s*(?:exec\s+)?tmux\s", cmd):
                return None
            for pat in (
                r"attach-session\s+-t\s+['\"]?=?([^\s'\";:]+)",
                r"has-session\s+-t\s+['\"]?=?([^\s'\";:]+)",
                r"new-session(?:\s+[^;]*?)?\s+-s\s+['\"]?([^\s'\";]+)",
                r"kill-session\s+-t\s+['\"]?=?([^\s'\";:]+)",
            ):
                m = re.search(pat, cmd)
                if m:
                    return m.group(1)
        return None

    def _row_live_tmux(self, row):
        """The session this tab holds now (argv until it has started)."""
        if hasattr(row, "_live_tmux"):
            return row._live_tmux
        return self._row_tmux_session(row)

    def _row_tmux_session(self, row):
        """Named tmux session for a sidebar row, or None if not tmux-backed."""
        argv = getattr(row, "argv", None) or []
        _, sess = self._ai_tmux_unwrap(argv)
        if sess:
            return sess
        return self._tmux_session_from_argv(argv)

    @staticmethod
    def _screen_name_from_argv(argv):
        """Session name out of a screen client's own argv, or None.

        A client either joined a session (`-x 4062.ap-ttyUSB0`, where the
        pid prefix is optional) or created one (`-S ap-ttyUSB0`).
        """
        for i, arg in enumerate(argv[:-1]):
            if arg == "-x":
                head, _, tail = argv[i + 1].partition(".")
                return tail if head.isdigit() and tail else argv[i + 1]
            if arg == "-S":
                return argv[i + 1]
        return None

    @classmethod
    def _screen_name_of_pid(cls, pid):
        """The screen session a tab's own child is on, read off /proc.

        screen.sh ends in `exec screen`, so the process tabit spawned is
        the screen client itself and its live command line names the
        session it joined. That is the only place the name exists:
        screen.sh attaches to whatever session already holds the device,
        under that session's own name, which is nowhere on the command
        line tabit spawned. Deriving "ap-<dev>" from the device instead
        does not just miss that session, it claims an unrelated one that
        happens to carry the derived name.
        """
        if not pid:
            return None
        try:
            with open("/proc/%d/cmdline" % pid, "rb") as f:
                raw = f.read()
        except OSError:
            return None
        argv = [a.decode("utf-8", "replace") for a in raw.split(b"\0") if a]
        return cls._screen_name_from_argv(argv)

    def _row_session_name(self, row):
        """The named session a tab holds, as (kind, name), or None.

        The kind matters: screen and tmux name sessions in two separate
        namespaces, and a tmux session called "ap-ttyUSB3" is not the
        screen session of that name.
        """
        sess = self._row_tmux_session(row)
        if sess:
            return ("tmux", sess)
        argv = getattr(row, "argv", None) or []
        if len(argv) > 1 and argv[0] == SCREEN_SH_PATH:
            name = self._screen_name_of_pid(getattr(row, "pid", None))
            return ("screen", name) if name else None
        return None

    def _session_tab_map(self):
        """Every named session a live tab holds: {(kind, name): tab label}.

        Built once per list refresh. Asking per entry instead re-parsed
        every AI tab's tmux wrapper once for every row in the list, which
        measured 122ms at 30 tabs and 1.3s at 100.

        A session missing from this map is not ours: it can be attached
        from a terminal outside tabit, and naming a tab for that one is
        exactly what this cannot do.
        """
        held = {}
        for row in self._session_rows():
            # An exited tab keeps its row and its argv, but holds nothing.
            if getattr(row, "dead", False):
                continue
            key = self._row_session_name(row)
            if key is None:
                continue
            held.setdefault(key, []).append(self._agent_notify_title(
                self._row_group_name(row),
                getattr(row, "title_text", None)))
        # Sharing one session is the point of `screen -x`, so more than
        # one tab on it is normal and naming only the first hides the
        # rest. The row has space for one name and a count.
        return {k: (v[0] if len(v) == 1 else "%s +%d" % (v[0], len(v) - 1))
                for k, v in held.items()}

    def _retarget_tmux_rows(self, old, new):
        """Point tabs at a tmux session that was just renamed.

        A tab's argv is how tabit knows which session it holds, so a
        rename leaves it naming a session that is gone -- or worse, one
        that someone creates later under the freed name.
        """
        if not old or not new or old == new:
            return
        for row in self._session_rows():
            if getattr(row, "_live_tmux", None) == old:
                row._live_tmux = new
            if self._row_tmux_session(row) != old:
                continue
            argv = list(getattr(row, "argv", None) or [])
            inner, sess = self._ai_tmux_unwrap(argv)
            if sess is not None:
                row.argv = self._ai_tmux_argv(inner, new)
            elif argv[:1] == ["tmux"]:
                # only the name after -s / -t: never the program or a flag
                row.argv = [new if a == old and i and argv[i - 1] in ("-s", "-t") else a
                            for i, a in enumerate(argv)]
            elif len(argv) >= 3 and argv[1] == "-c" and isinstance(argv[2], str):
                # sh -c "... attach-session -t NAME ...": the forms
                # _tmux_session_from_argv reads the name from
                def swap(m):
                    q = m.group(2)
                    return (m.group(1) + q + m.group(3)
                            + (new if q else shlex.quote(new)))
                row.argv = argv[:2] + [re.sub(
                    r"(-[st]\s+)(['\"]?)(=?)" + re.escape(old)
                    + r"(?=[:'\"\s;]|$)",
                    swap, argv[2])] + argv[3:]
        self._save_sessions_soon()

    def _device_tab_name(self, dev):
        """Which tab has a serial device open, or None.

        By the device rather than by a session name: all three tools name
        it on their own command line, where only screen has a session
        name to match on. A serial line takes one reader at a time, so
        this is worth saying before a second tab is opened on it.
        """
        # A device path, or nothing: the dropdown takes typed text too,
        # and a bare "115200" would otherwise match the baud rate that
        # sits on every one of these command lines.
        if not dev or not dev.startswith("/dev/"):
            return None
        # /dev/serial/by-id/... and /dev/ttyUSB0 can be the same line, and
        # a tab opened under one name is asked about under the other.
        want = os.path.realpath(dev)
        for row in self._session_rows():
            # An exited tab keeps its row and its argv, but not the line:
            # reopening the board it died on is the usual next move.
            if getattr(row, "dead", False):
                continue
            argv = getattr(row, "argv", None) or []
            # Only the three tools that open a line on this machine. An
            # ssh or telnet tab carries whatever was typed in the target
            # field, and "ssh box /dev/ttyUSB0" is not holding our line.
            if not argv or argv[0] not in (SCREEN_SH_PATH, "kermit", "picocom"):
                continue
            if any(a.startswith("/dev/") and os.path.realpath(a) == want
                   for a in argv[1:]):
                return self._agent_notify_title(
                    self._row_group_name(row),
                    getattr(row, "title_text", None))
        return None

    def _session_open_tag(self, kind, name, attached, tabs):
        """The marker for a session already in use, naming the tab if ours.

        A list of running sessions is read to decide which one to open,
        and the answer usually is "that one, it is the board I was just
        on" -- which the session's own name does not say and the tab's
        does. Falls back to the plain marker for a session attached from
        somewhere else, which is still worth knowing.

        `tabs` is one `_session_tab_map()` for the whole list.
        """
        where = tabs.get((kind, name))
        if where is None and not attached:
            return None
        tag = Gtk.Label(label="\u25cf %s" % (where or "open"), xalign=1)
        tag.get_style_context().add_class("session-sub")
        tag.set_ellipsize(Pango.EllipsizeMode.END)
        # Which tab holds it is the half of the row that gets read, and
        # the path on the left is the half that survives being cut. The
        # floor matters as much as the cap: the label beside this one
        # expands and this one does not, so without a width of its own
        # this is the one a narrow dialog starves.
        tag.set_width_chars(20)
        tag.set_max_width_chars(38)
        tag.set_tooltip_text(
            "Open in this tab" if where
            else "Attached from outside tabit")
        return tag

    def _kill_row_tmux_session(self, row):
        """Kill this tab's ai-/conn- tmux session on intentional single-tab close.

        Any other session is the user's own: closing the tab only detaches.

        Called from `_close_session` only — not from child-exited (exited
        tabs keep their session until the user closes them).
        Must NOT run during full app quit (`_shutting_down`): restarting
        tabit must still restore layout and Attach to the same sessions.
        Idempotent per row.
        """
        if getattr(self, "_shutting_down", False):
            return
        if getattr(row, "_tmux_session_killed", False):
            return
        name = self._row_live_tmux(row)
        if not name:
            return
        if self._tmux_session_category(name) == "other":
            return                          # the user's own session: detach only
        if any(r is not row and self._row_live_tmux(r) == name
               for r in self._session_rows()):
            return                          # another tab still holds it
        row._tmux_session_killed = True
        try:
            subprocess.run(
                ["tmux", *_tmux_sock(name), "kill-session", "-t", _tmux_exact(name)],
                capture_output=True, timeout=5)
        except (OSError, subprocess.TimeoutExpired):
            pass

    def _normalize_tmux_hosted_tab(self, label, argv, icon_name, sub):
        """Upgrade generic tmux attach of ai-*/conn-* to AI/Connect chrome.

        Keeps M1 readable labels when present; enables AI status icons (M2).
        """
        _, ai_sess = self._ai_tmux_unwrap(argv)
        name = ai_sess or self._tmux_session_from_argv(argv)
        if not name:
            return label, argv, icon_name, sub
        cat = self._tmux_session_category(name)
        if cat == "ai" and not _is_ai_icon(icon_name):
            icon_name = ICON_AI_TMUX
            if not label or label == name or label.startswith("ai-"):
                label = self._tmux_ai_cli(name)
            if not sub or sub == "tmux":
                sub = sub or "tmux"
        elif cat == "connect" and icon_name in (ICON_TMUX, ICON_CONNECT,
                                                None, ""):
            # conn-* only ever runs under tmux; ICON_CONNECT covers tabs
            # restored from sessions.json, where the " [tmux]" sub is gone
            icon_name = ICON_CONNECT_TMUX
            sn = self._tmux_connect_sn(name)
            pretty = sn.upper() if sn.islower() else sn
            if not label or label == name or label.startswith("conn-"):
                label = f"{pretty} (connect)"
            if not sub:
                sub = "tmux"
        return label, argv, icon_name, sub

    def _add_tmux_tab(self, label, argv, sub="tmux", category=None,
                      path="", session_name=""):
        """Attach/create from +tmux with AI/Connect chrome (icons + AI argv)."""
        name = session_name or self._tmux_session_from_argv(argv) or ""
        cat = category or (
            self._tmux_session_category(name) if name else "other")
        if cat == "ai" and name:
            cli = self._tmux_ai_cli(name)
            spath = path if path and os.path.isdir(path) else (
                path or GLib.get_home_dir())
            if not (spath and os.path.isdir(spath)):
                spath = GLib.get_home_dir()
            bypass = bool(self._load_settings().get("ai_claude_bypass", False))
            inner = self._ai_argv(cli, spath, [], bypass=bypass)
            argv = self._ai_tmux_argv(inner, name)
            self._add_session(
                label or cli, argv, ICON_AI_TMUX,
                sub=self._ai_sub(spath, cli) if spath else (sub or "tmux"),
                cwd=spath)
            return
        if cat == "connect":
            self._add_session(
                label, argv, ICON_CONNECT_TMUX, sub=sub or "tmux")
            return
        self._add_session(label, argv, ICON_TMUX, sub=sub or "tmux")

    def _tmux_sessions(self):
        """Live tmux sessions with category + readable label.

        Each row: name, category ("ai"|"connect"|"other"), path, attached,
        label (SN / agent·cwd — not only cryptic `conn-*` / `ai-*` names),
        tab_label / tab_sub for Attach.
        """
        fmt = ["list-sessions", "-F",
               "#{session_name}\t#{pane_current_path}\t#{session_attached}"]
        # ai-* from the tabit socket, then all of the user's default one
        lines = [l for l in _tmux_lines([*TMUX_AI_SOCKET, *fmt])
                 if l.startswith("ai-")] + _tmux_lines(fmt)
        rows, seen = [], set()
        for line in lines:
            parts = line.split("\t")
            if not parts or not parts[0] or parts[0] in seen:
                continue
            name = parts[0]
            seen.add(name)
            path = parts[1] if len(parts) > 1 else ""
            attached = (len(parts) > 2 and parts[2] not in ("", "0"))
            cat = self._tmux_session_category(name)
            short = self._short_path(path) if path else ""
            if cat == "ai":
                cli = self._tmux_ai_cli(name)
                label = f"{cli} · {short}" if short else cli
                tab_label, tab_sub = cli, short or "tmux"
            elif cat == "connect":
                sn = self._tmux_connect_sn(name)
                label = sn.upper() if sn.islower() else sn
                tab_label, tab_sub = f"{label} (connect)", "tmux"
            else:
                label = f"{name} · {short}" if short else name
                tab_label, tab_sub = name, short or "tmux"
            rows.append({
                "name": name,
                "category": cat,
                "path": path,
                "attached": attached,
                "label": label,
                "tab_label": tab_label,
                "tab_sub": tab_sub,
            })
        return rows

    def _on_add_tmux(self, _btn):
        dialog = Gtk.Dialog(title="tmux sessions", transient_for=self,
                            modal=True)
        dialog.set_default_size(520, 420)
        dialog.add_button("Close", Gtk.ResponseType.CANCEL)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8,
                      margin=12)
        dialog.get_content_area().add(box)

        # create-new row
        new_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        entry = Gtk.Entry(placeholder_text="new session name", width_chars=22)
        entry.set_hexpand(True)
        create = Gtk.Button(label="Create")
        new_row.pack_start(entry, True, True, 0)
        new_row.pack_start(create, False, False, 0)
        box.pack_start(new_row, False, False, 0)
        box.pack_start(Gtk.Separator(orientation=Gtk.Orientation.HORIZONTAL),
                       False, False, 0)

        # category filter: All / AI / Connect / Other (M1)
        filt_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        filt_lbl = Gtk.Label(label="Show:", xalign=0)
        filt_lbl.get_style_context().add_class("session-sub")
        filt_row.pack_start(filt_lbl, False, False, 0)
        filter_state = {"value": "all"}
        filter_radios = []
        filter_group = None
        for key, title in (("all", "All"), ("ai", "AI"),
                           ("connect", "Connect"), ("other", "Other")):
            rb = Gtk.RadioButton.new_with_label_from_widget(
                filter_group, title)
            if filter_group is None:
                filter_group = rb
            rb.set_can_focus(False)
            filter_radios.append((key, rb))
            filt_row.pack_start(rb, False, False, 0)
        box.pack_start(filt_row, False, False, 0)

        listbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        scroll = Gtk.ScrolledWindow()
        scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        scroll.set_min_content_height(180)
        try:
            scroll.set_max_content_height(320)
            scroll.set_propagate_natural_height(True)
        except AttributeError:
            pass
        scroll.add(listbox)
        box.pack_start(scroll, True, True, 0)

        chosen = {}  # filled with label/argv when the user picks a session

        def open_session(label, argv, sub="tmux", category=None,
                         path="", name=""):
            _tmux_apply_user_conf()
            chosen["label"] = label
            chosen["argv"] = argv
            chosen["sub"] = sub
            chosen["category"] = category
            chosen["path"] = path
            chosen["name"] = name
            dialog.response(Gtk.ResponseType.OK)

        def create_new(*_a):
            name = re.sub(r"[.:]", "_", entry.get_text().strip())
            label = name or "tmux"
            # unnamed: still give it a name, or closing the tab can never
            # kill it and each restart leaves one more behind
            name = name or f"tabit-{os.urandom(3).hex()}"
            # -A: attach if it already exists, otherwise create it
            open_session(label, ["tmux", "new-session", "-A", "-s", name])

        def do_rename(name):
            new = self._tmux_prompt_rename(dialog, name)
            # tmux turns "." and ":" into "_" and still says it worked
            new = re.sub(r"[.:]", "_", new or "")
            if new and new != name:
                try:
                    r = subprocess.run(
                        ["tmux", *_tmux_sock(name), "rename-session", "-t",
                         _tmux_exact(name), new],
                        capture_output=True, text=True, timeout=5)
                except (OSError, subprocess.SubprocessError) as e:
                    r = subprocess.CompletedProcess([], 1, "", str(e))
                if r.returncode != 0:
                    # tabs keep the old name: it is still the session's name
                    self._note_msg(Gtk.MessageType.ERROR, "Could not rename",
                                   (r.stderr or "").strip() or None, parent=dialog)
                    return
                self._retarget_tmux_rows(name, new)
                refresh()

        def do_kill(name):
            if self._tmux_confirm_kill(dialog, name):
                try:
                    subprocess.run(["tmux", *_tmux_sock(name), "kill-session",
                                    "-t", _tmux_exact(name)],
                                   capture_output=True, timeout=5)
                except (OSError, subprocess.SubprocessError):
                    pass
                refresh()

        cat_titles = {"ai": "AI", "connect": "Connect", "other": "Other"}

        def refresh():
            self._clear_copied_flash()
            for c in listbox.get_children():
                listbox.remove(c)
            sessions = self._tmux_sessions()
            tabs = self._session_tab_map()
            want = filter_state["value"]
            if want != "all":
                sessions = [s for s in sessions if s["category"] == want]
            if not sessions:
                empty = ("No running tmux sessions." if want == "all"
                         else f"No {cat_titles.get(want, want)} tmux sessions.")
                lbl = Gtk.Label(label=empty, xalign=0)
                lbl.get_style_context().add_class("session-sub")
                listbox.pack_start(lbl, False, False, 0)
            for sess in sessions:
                name = sess["name"]
                row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
                # primary readable label; cryptic name stays in tooltip + copy
                text_col = Gtk.Box(orientation=Gtk.Orientation.VERTICAL,
                                   spacing=0)
                nl = Gtk.Label(label=sess["label"], xalign=0)
                nl.set_hexpand(True)
                nl.set_ellipsize(Pango.EllipsizeMode.MIDDLE)
                nl.set_max_width_chars(26)
                tip = name
                if sess["path"]:
                    tip = f"{name}\n{sess['path']}"
                nl.set_tooltip_text(tip)
                text_col.pack_start(nl, True, True, 0)
                if want == "all":
                    tag = Gtk.Label(
                        label=cat_titles.get(sess["category"], ""), xalign=0)
                    tag.get_style_context().add_class("session-sub")
                    text_col.pack_start(tag, False, False, 0)
                row.pack_start(text_col, True, True, 0)
                open_tag = self._session_open_tag(
                    "tmux", name, sess["attached"], tabs)
                if open_tag is not None:
                    row.pack_start(open_tag, False, False, 0)
                att = Gtk.Button(label="Attach")
                att.set_can_focus(False)
                att.set_focus_on_click(False)
                copy = self._copy_name_button(name)
                ren = Gtk.Button.new_from_icon_name("document-edit-symbolic",
                                                    Gtk.IconSize.MENU)
                ren.set_tooltip_text("Rename")
                ren.set_can_focus(False)
                ren.set_focus_on_click(False)
                kill = Gtk.Button.new_from_icon_name("user-trash-symbolic",
                                                     Gtk.IconSize.MENU)
                kill.set_tooltip_text("Kill session")
                kill.set_can_focus(False)
                kill.set_focus_on_click(False)
                att.connect(
                    "clicked",
                    lambda _b, s=sess: open_session(
                        s["tab_label"],
                        ["tmux", "new-session", "-A", "-s", s["name"]],
                        sub=s["tab_sub"],
                        category=s["category"],
                        path=s.get("path") or "",
                        name=s["name"]))
                ren.connect("clicked", lambda _b, n=name: do_rename(n))
                kill.connect("clicked", lambda _b, n=name: do_kill(n))
                for b in (att, copy, ren, kill):
                    row.pack_start(b, False, False, 0)
                listbox.pack_start(row, False, False, 0)
            listbox.show_all()

        def on_filter_toggled(btn, key):
            if btn.get_active():
                filter_state["value"] = key
                refresh()

        for key, rb in filter_radios:
            rb.connect("toggled", on_filter_toggled, key)

        create.connect("clicked", create_new)
        entry.connect("activate", create_new)
        refresh()
        dialog.show_all()
        resp = dialog.run()
        dialog.destroy()
        if resp == Gtk.ResponseType.OK and chosen:
            # M2: AI/Connect attaches get proper icons + argv (status chrome)
            self._add_tmux_tab(
                chosen["label"], chosen["argv"],
                sub=chosen.get("sub") or "tmux",
                category=chosen.get("category"),
                path=chosen.get("path") or "",
                session_name=chosen.get("name") or "")

    @staticmethod
    def _tmux_prompt_rename(parent, old):
        d = Gtk.Dialog(title="Rename session", transient_for=parent,
                       modal=True)
        d.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                      "Rename", Gtk.ResponseType.OK)
        e = Gtk.Entry(text=old, margin=12, width_chars=24)
        e.set_activates_default(True)
        d.set_default_response(Gtk.ResponseType.OK)
        ok = d.get_widget_for_response(Gtk.ResponseType.OK)
        ok.set_can_default(True)
        d.set_default(ok)
        d.get_content_area().add(e)
        d.show_all()
        new = e.get_text().strip() if d.run() == Gtk.ResponseType.OK else None
        d.destroy()
        return new

    @staticmethod
    def _tmux_confirm_kill(parent, name):
        d = Gtk.MessageDialog(
            transient_for=parent, modal=True,
            message_type=Gtk.MessageType.QUESTION,
            buttons=Gtk.ButtonsType.NONE,
            text=f"Kill tmux session '{name}'?")
        d.format_secondary_text("Its running programs will be terminated.")
        d.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                      "Kill", Gtk.ResponseType.OK)
        d.set_default_response(Gtk.ResponseType.CANCEL)
        resp = d.run()
        d.destroy()
        return resp == Gtk.ResponseType.OK

    @staticmethod
    def _load_ai_last():
        try:
            with open(AI_LAST_FILE) as f:
                data = json.load(f)
            if isinstance(data, dict):
                return data
        except (OSError, ValueError):
            pass
        return {}

    @staticmethod
    def _save_ai_last(cli, path, use_tmux=False, account=None):
        os.makedirs(CONFIG_DIR, exist_ok=True)
        with open(AI_LAST_FILE, "w") as f:
            json.dump({"cli": cli, "path": path, "use_tmux": bool(use_tmux),
                       "account": account}, f, indent=2)

    @staticmethod
    def _normalize_ai_entry(item):
        """Return {"cli": str, "try": [str, ...]} or None."""
        if isinstance(item, str):
            name = item.strip()
            if not name:
                return None
            # legacy plain string → keep old multi-try behaviour
            return {"cli": name, "try": list(DEFAULT_AI_TRY)}
        if isinstance(item, dict):
            name = str(item.get("cli") or item.get("name") or "").strip()
            if not name:
                return None
            tries = item.get("try") or item.get("resume") or []
            if isinstance(tries, str):
                tries = [t.strip() for t in tries.split("||")]
            tries = [str(t).strip() for t in tries if str(t).strip()]
            out = {"cli": name, "try": tries}
            rid = str(item.get("resume_id") or "").strip()
            if rid:
                out["resume_id"] = rid
            return out
        return None

    @classmethod
    def _ai_resume_id_arg(cls, cli):
        """Argument template that resumes one named session for this CLI."""
        for e in cls._load_ai_clis():
            if e["cli"] == cli and e.get("resume_id"):
                return e["resume_id"]
        # By name as well: a CLI set as a path is still that CLI, and
        # `/usr/bin/codex --resume <id>` is not how codex resumes.
        return AI_RESUME_ID_ARGS.get(cli) or AI_RESUME_ID_ARGS.get(
            os.path.basename(cli.rstrip("/")), DEFAULT_AI_RESUME_ID)

    @staticmethod
    def _claude_session_title(path):
        """A session's title: its /rename name, else the title claude gave
        it, else its first prompt; None for a session with neither, or one
        run headless (claude -p, the SDK), which nobody resumes in a tab.
        Reads only the head and the tail: a transcript can be many MB."""
        try:
            size = os.path.getsize(path)
            with open(path, "rb") as f:
                head = f.read(128 << 10)
                f.seek(max(0, size - (128 << 10)))
                tail = f.read()
        except OSError:
            return None
        if b'"entrypoint":"sdk-' in head:
            return None

        def lines(blob):
            for line in blob.split(b"\n"):
                try:
                    yield json.loads(line)
                except ValueError:
                    continue

        for kind, key in (("custom-title", "customTitle"),
                          ("ai-title", "aiTitle")):
            needle = b'"type":"%s"' % kind.encode()
            for blob in (tail, head):
                found = [d.get(key) for d in lines(b"\n".join(
                    ln for ln in blob.split(b"\n") if needle in ln))]
                found = [t for t in found if isinstance(t, str) and t.strip()]
                if found:
                    return found[-1].strip()
        for d in lines(b"\n".join(ln for ln in head.split(b"\n")
                                   if b'"type":"user"' in ln
                                   and b'"isMeta":true' not in ln)):
            text = Tabit._claude_prompt_text(d.get("message"))
            if text:
                return text
        return None

    @staticmethod
    def _claude_prompt_text(message):
        """The text of a prompt the user typed, or None for a tool result,
        a command, a hook message or an interrupt line."""
        content = (message or {}).get("content")
        if isinstance(content, list):
            if any(isinstance(b, dict) and b.get("type") == "tool_result"
                   for b in content):
                return None
            content = " ".join(b.get("text", "") for b in content
                               if isinstance(b, dict) and b.get("type") == "text")
        if (isinstance(content, str) and content.strip()
                and not content.startswith(("<", "[Request interrupted"))):
            return content.strip()
        return None

    @classmethod
    def _claude_session_last(cls, path, limit=4 << 20, step=256 << 10):
        """(last prompt, last reply text) of a session. Read from the end
        back, a step at a time and no further than limit: tool output and
        request copies can fill the last few hundred KB."""
        prompt = reply = None
        try:
            f = open(path, "rb")
        except OSError:
            return None, None
        with f:
            pos = f.seek(0, os.SEEK_END)
            end, carry = pos, b""
            while pos > 0 and end - pos < limit and (prompt is None
                                                      or reply is None):
                start = max(0, pos - step)
                f.seek(start)
                lines = (f.read(pos - start) + carry).split(b"\n")
                pos = start
                # the first line may be cut: finish it with the next step
                carry = lines.pop(0) if start > 0 else b""
                for line in reversed(lines):
                    # hook messages, sub-agents, the summary after a compaction
                    if (b'"isMeta":true' in line or b'"isSidechain":true' in line
                            or b'"isCompactSummary":true' in line):
                        continue
                    if prompt is None and b'"type":"user"' in line:
                        try:
                            prompt = cls._claude_prompt_text(
                                json.loads(line).get("message"))
                        except ValueError:
                            pass
                    elif reply is None and b'"type":"assistant"' in line:
                        try:
                            blocks = (json.loads(line).get("message") or {}
                                      ).get("content") or []
                        except ValueError:
                            continue
                        texts = [b.get("text", "") for b in blocks
                                 if isinstance(b, dict) and b.get("type") == "text"
                                 and b.get("text", "").strip()]
                        if texts:
                            reply = texts[-1].strip()
                    if prompt is not None and reply is not None:
                        break
        return prompt, reply

    @classmethod
    def _claude_active_sessions(cls):
        """Every claude session running now, in a terminal or in the
        background (`claude agents --json`), as dicts, under every account
        (each keeps its own list); [] when it cannot tell (no claude, an
        older one)."""
        found = []
        for cli in ["claude"] + [c for _n, c in cls._claude_accounts()]:
            try:
                out = subprocess.run([cli, "agents", "--json"],
                                     stdin=subprocess.DEVNULL, capture_output=True,
                                     text=True, timeout=5).stdout
                data = json.loads(out or "[]")
            except (OSError, subprocess.SubprocessError, ValueError):
                continue
            if isinstance(data, list):
                found += [d for d in data if isinstance(d, dict)]
        return found

    @staticmethod
    def _ai_accounts_dir(cli):
        """Where the extra accounts of claude or codex live; None for others."""
        return {"claude": CLAUDE_ACCOUNTS_DIR, "codex": CODEX_ACCOUNTS_DIR}.get(
            os.path.basename((cli or "").rstrip("/")))

    @staticmethod
    def _ai_accounts(prog="claude"):
        """(name, cli) of each extra account of claude or codex, by name."""
        root = Tabit._ai_accounts_dir(prog)
        try:
            names = sorted(os.listdir(root)) if root else []
        except OSError:
            return []
        out = []
        for name in names:
            cli = os.path.join(root, name, "bin", prog)
            if os.access(cli, os.X_OK):
                out.append((name, cli))
        return out

    @staticmethod
    def _claude_accounts():
        """(name, cli) of each extra Claude account, by name."""
        return Tabit._ai_accounts("claude")

    @staticmethod
    def _codex_accounts():
        """(name, cli) of each extra Codex account, by name."""
        return Tabit._ai_accounts("codex")

    @staticmethod
    def _ai_account_of(cli):
        """The account a claude or codex CLI path runs, or None for the
        program itself."""
        cli = os.path.expanduser(cli or "")
        root = Tabit._ai_accounts_dir(cli)
        home = os.path.dirname(os.path.dirname(cli))
        if root and os.path.dirname(home) == root:
            return os.path.basename(home)
        return None

    @staticmethod
    def _claude_account_of(cli):
        """The account a CLI path runs, or None for claude itself."""
        return Tabit._ai_account_of(cli) if Tabit._ai_is_claude(cli or "") else None

    @staticmethod
    def _ai_account_home(root, name):
        """The folder for a new account `name` under root. ValueError for a
        bad or taken name."""
        if (not re.fullmatch(r"[A-Za-z0-9_-]{1,24}", name or "")
                or name.lower() == "default"):
            raise ValueError("use 1-24 letters, digits, - or _")
        home = os.path.join(root, name)
        if os.path.lexists(home):
            raise ValueError(f"“{name}” is there already")
        return home

    @staticmethod
    def _ai_account_wrapper(home, prog, label, env, cfg, default_dir, shared):
        """Write <home>/bin/<prog>: link what the account shares with the
        default folder, set env to its own folder cfg, run prog. Linked on
        every start, so what the default one gains later reaches this one
        too. A file the account made itself stays its own."""
        os.makedirs(os.path.join(home, "bin"))
        q = shlex.quote
        script = (
            "#!/bin/sh\n"
            f"# tabit: {label} account \"{os.path.basename(home)}\". Remove it in Settings > AI.\n"
            f"c={q(cfg)}\n"
            f"h={q(default_dir)}\n"
            f"for n in {' '.join(q(n) for n in shared)}; do\n"
            '  [ -e "$h/$n" ] && [ ! -e "$c/$n" ] && [ ! -L "$c/$n" ] && ln -s "$h/$n" "$c/$n"\n'
            "done\n"
            f'export {env}="$c"\n'
            f'exec {prog} "$@"\n')
        cli = os.path.join(home, "bin", prog)
        with open(cli, "w") as f:
            f.write(script)
        os.chmod(cli, 0o755)
        return cli

    @staticmethod
    def _claude_account_add(name):
        """Make account `name`; its CLI path. ValueError for a bad or taken
        name. Logged out until it logs in once."""
        home = Tabit._ai_account_home(CLAUDE_ACCOUNTS_DIR, name)
        cfg = os.path.join(home, "config")
        os.makedirs(cfg, mode=0o700)
        try:
            with open(CLAUDE_DEFAULT_JSON) as f:
                known = json.load(f)
        except (OSError, ValueError):
            known = {}
        seed = {k: known[k] for k in CLAUDE_SEED_KEYS
                if isinstance(known, dict) and k in known}
        with open(os.path.join(cfg, ".claude.json"), "w") as f:
            json.dump(seed, f, indent=2)
        return Tabit._ai_account_wrapper(home, "claude", "Claude", "CLAUDE_CONFIG_DIR",
                                         cfg, CLAUDE_DEFAULT_DIR, CLAUDE_SHARED)

    @staticmethod
    def _codex_account_add(name):
        """Make Codex account `name`; its CLI path. ValueError for a bad or
        taken name. Logged out until it logs in once."""
        home = Tabit._ai_account_home(CODEX_ACCOUNTS_DIR, name)
        cfg = os.path.join(home, "home")
        os.makedirs(cfg, mode=0o700)
        # a default home that never ran a session has no sessions folder:
        # the account would make its own, unshared, and lose it on removal
        os.makedirs(os.path.join(CODEX_DEFAULT_DIR, "sessions"), exist_ok=True)
        return Tabit._ai_account_wrapper(home, "codex", "Codex", "CODEX_HOME",
                                         cfg, CODEX_DEFAULT_DIR, CODEX_SHARED)

    @staticmethod
    def _ai_account_add(prog, name):
        """Make a Claude or Codex account; its CLI path."""
        if prog == "codex":
            return Tabit._codex_account_add(name)
        return Tabit._claude_account_add(name)

    def _ai_session_of(self, row):
        """The claude session a tab is in: its hooks' transcript, else the
        id its command resumes; None before the first message."""
        got = re.findall(_UUID_RE, os.path.basename(getattr(row, "_agent_hook_tx", "") or ""))
        if got:
            return got[-1]
        got = re.findall(_UUID_RE, " ".join(getattr(row, "argv", None) or []))
        return got[-1] if got else None

    def _ai_current_sid(self, row, prog):
        """The conversation this AI tab's `prog` is in, or None before its
        first message."""
        argv = getattr(row, "argv", None) or []
        if prog == "codex":
            # its session is named after a turn; one with a file has spoken
            tx = self._codex_rollout(list(argv) + self._codex_notified(row))
            return (re.findall(_UUID_RE, os.path.basename(tx)) or [None])[-1]
        if prog == "agy":
            # the conversation its agy holds open; one with a file has spoken
            tx = self._agy_tab_transcript(self._tg_row_id(row), list(argv),
                                          self._ai_tmux_unwrap(argv)[1], getattr(row, "pid", None))
            return (re.findall(_UUID_RE, tx) or [None])[-1]
        return self._ai_session_of(row)

    @classmethod
    def _ai_session_saved(cls, prog, cwd, sid):
        """Whether `prog` saved conversation `sid` of folder `cwd`: only one
        that got a message can be resumed. Codex's and agy's id is only
        known once it has a file."""
        if prog == "claude":
            return cls._claude_session_saved(cwd, sid)
        if prog == "grok":
            return any(os.path.isfile(os.path.join(GROK_SESSIONS_DIR, urllib.parse.quote(p, safe=""), sid,
                                                   "updates.jsonl"))
                       for p in (cwd, os.path.realpath(cwd)))
        return True

    def _ai_switch_cli(self, row, tool):
        """GTK thread: run another AI in this tab, in the same folder: the old
        one stops, the new one starts on its own last conversation of this
        tab, or a new one. Gives (None, resumed) when under way, else
        (why not, False). Each AI's conversation is kept in row.ai_sessions,
        so switching back goes on with it."""
        argv = getattr(row, "argv", None) or []
        got = self._ai_cli_path_of(argv)
        old = self._chat_cli_of(row)
        if getattr(row, "kind", None) != "term" or not got or not old:
            return "that is not an AI tab", False
        entry = next((e for e in self._load_ai_clis()
                      if os.path.basename(str(e["cli"]).rstrip("/")) == tool), None)
        if entry is None or tool not in ("claude", "codex", "grok", "agy"):
            return "pick an AI from tabit's list", False
        names = {"claude": "Claude", "codex": "Codex", "grok": "Grok", "agy": "Antigravity"}
        if tool == old:
            return f"it runs {names[tool]} already", False
        if getattr(row, "_respawn", None):
            return "it is switching already: wait a moment", False
        gone = getattr(row, "dead", False)
        if getattr(row, "_asleep", False) and not gone:
            return "it is going to sleep: try again in a moment", False
        status = getattr(row, "agent_status", None)
        if not gone:
            if status == "working":
                return f"{names[old]} is working: switch when it stops", False
            if status == "blocked":
                return f"{names[old]} is asking something: answer it first", False
            if status == "background":
                return "background work still runs: switch when it is done", False
        sessions = dict(getattr(row, "ai_sessions", None) or {})
        sid = self._ai_current_sid(row, old)
        if sid and self._ai_session_saved(old, got[1], sid):
            sessions[old] = sid
        else:
            sessions.pop(old, None)         # it never got a message: nothing to go back to
        resume = sessions.get(tool)
        if resume and (resume in self._ai_session_ids_in_use() or (
                self._ai_is_claude(tool) and self._ai_session_open_elsewhere(resume))):
            resume = None                   # open in another tab: a new one here
        run = entry["cli"]
        launch, stored, _icon = self._ai_launch_pair(
            run, got[1], list(entry.get("try") or []),
            bypass=bool(self._load_settings().get("ai_claude_bypass")) and self._ai_is_claude(run),
            tmux=self._ai_tmux_unwrap(argv)[1] is not None,
            continue_now=bool(resume), resume_later=True, resume_id=resume,
            new_sid=(str(uuid.uuid4()) if not resume and self._ai_takes_new_id(run) else None))
        old_tmux = getattr(row, "_live_tmux", None)
        row._respawn = (launch, got[1], got[0], run)
        row._respawn_note = f"switching to {names[tool]}"
        row.argv = stored
        row.ai_hunt = True                  # a new codex or agy names its id with the first message
        row.ai_sessions = sessions
        row._agent_hook_scan = None
        row._agent_hook_seen = None
        row._woke_at = time.monotonic()     # a chat holds its lines until it is up: _ai_waking
        row._last_busy = time.time()
        # what the hooks of an earlier run under the same tmux name wrote
        # says "idle": the new one writes its own once up (as _ai_wake)
        key = self._agent_hook_key(row) if tool in ("claude", "grok") else None
        for name in (key, key + ".bg") if key else ():
            try:
                os.unlink(os.path.join(AGENT_HOOK_DIR, name))
            except OSError:
                pass
        if gone:                          # ended or asleep: nothing to stop
            row._asleep = row.dead = row._died_young = False
            row._wake_on_exit = False
            row.get_style_context().remove_class("dead")
            self._ai_respawn(row)
        elif old_tmux:
            _tmux_kill_session(old_tmux)    # its attach ends, and the tab with it
        elif getattr(row, "pid", None):
            try:
                os.killpg(row.pid, signal.SIGHUP)
            except OSError:
                os.kill(row.pid, signal.SIGHUP)
        self._save_sessions_soon()
        return None, bool(resume)

    def _ai_switch_account(self, row, name, model=None, effort=None):
        """GTK thread: go on with this Claude or Codex tab's conversation
        under account `name` ("" = Default), `model` ("" = the program's
        default, None = the one it has) and thinking `effort` (the same
        way), in the same tab. None when it is
        under way, else why not. The old program stops; the new one resumes
        the same session, which every account shares. The program's own
        settings are not touched."""
        argv = getattr(row, "argv", None) or []
        got = self._ai_cli_path_of(argv)
        prog = os.path.basename(got[0].rstrip("/")) if got else ""
        if getattr(row, "kind", None) != "term" or prog not in ("claude", "codex", "agy"):
            return "only a Claude or Codex tab has an account"
        if prog == "agy" and name:
            return "an Antigravity tab's login is set in the tab"
        who = "Antigravity" if prog == "agy" else prog.capitalize()
        if getattr(row, "dead", False):
            return "that tab has exited"
        old = self._ai_account_of(got[0]) or ""
        old_model = self._ai_model_of(argv)
        new_model = old_model if model is None else model
        old_effort = self._ai_effort_of(argv)
        new_effort = old_effort if effort is None else effort
        if (name or "") == old and new_model == old_model and new_effort == old_effort:
            if model is None and effort is None:
                return f"it is on {old or 'Default'} already"
            if model is None:
                return f"it thinks at {old_effort or 'the default effort'} already"
            return f"it uses {old_model or 'the default model'} already"
        if getattr(row, "_respawn", None):
            return "it is switching already: wait a moment"
        new_cli = prog if not name else dict(self._ai_accounts(prog)).get(name)
        if new_cli is None:
            return f"no {who} account “{name}”"
        status = getattr(row, "agent_status", None)
        if status == "working":
            return f"{who} is working: switch when it stops"
        if status == "blocked":
            return f"{who} is asking something: answer it first"
        if status == "background":
            return "background work still runs: switch when it is done"
        sid = self._ai_current_sid(row, prog)
        if not sid:
            return "no conversation yet: send one message first"
        old_tmux = getattr(row, "_live_tmux", None)   # what runs, not what argv says
        # A tab that never spoke has no transcript: --resume would fail. It
        # starts that same session afresh instead, and resumes it later.
        spoke = prog in ("codex", "agy") or self._claude_session_saved(got[1], sid)
        launch, stored, _icon = self._ai_launch_pair(
            new_cli, got[1], [], resume_id=sid if spoke else None,
            tmux=self._ai_tmux_unwrap(argv)[1] is not None,
            continue_now=spoke, resume_later=True, bypass=self._ai_has_bypass(argv),
            model=new_model, effort=new_effort, new_sid=None if spoke else sid)
        row._respawn = (launch, got[1], got[0], new_cli)
        row.argv = stored                   # before the old one stops
        row.ai_hunt = False
        if old_tmux:
            _tmux_kill_session(old_tmux)    # its attach ends, and the tab with it
        elif getattr(row, "pid", None):
            try:
                os.killpg(row.pid, signal.SIGHUP)   # the shell and claude both
            except OSError:
                os.kill(row.pid, signal.SIGHUP)
        self._save_sessions_soon()
        return None

    @staticmethod
    def _claude_session_saved(path, sid):
        """Whether claude has saved session `sid` of folder `path` yet: it
        writes the transcript only with the first message."""
        for p in (path, os.path.realpath(path)):
            d = os.path.join(CLAUDE_PROJECTS_DIR, re.sub(r"[^A-Za-z0-9]", "-", p))
            if os.path.isfile(os.path.join(d, sid + ".jsonl")):
                return True
        return False

    def _ai_respawn(self, row):
        """The old claude of an account switch has ended: start the new one
        in the same terminal."""
        launch, path, old_cli, new_cli = row._respawn
        row._respawn = None
        prog = os.path.basename(new_cli.rstrip("/"))
        old_prog = os.path.basename(old_cli.rstrip("/"))   # another AI after a switch
        old_title = f"{old_prog} · {self._ai_account_of(old_cli)}" \
            if self._ai_account_of(old_cli) else old_prog
        if getattr(row, "title_text", None) == old_title:
            acct = self._ai_account_of(new_cli)
            self._set_tab_name(row, f"{prog} · {acct}" if acct else prog)
        row.sub_text = self._ai_sub(path, new_cli)
        row.subtitle.set_text(row.sub_text)
        row._agent_hook_tx = ""
        row._agent_hook_mtime = 0
        note, row._respawn_note = getattr(row, "_respawn_note", None) or "switching account", None
        row.term.feed(b"\r\n\x1b[2m[tabit] " + note.encode() + b"\x1b[0m\r\n")
        self._set_agent_status(row, "unknown")
        self._spawn_term(row, launch, path if os.path.isdir(path) else GLib.get_home_dir())
        self._save_sessions_soon()

    # --- sleep when memory is low ----------------------------------------
    def _ai_last_used(self, row):
        """When this AI tab last worked, or its conversation last changed."""
        t = getattr(row, "_last_busy", 0) or 0
        tx = getattr(row, "_agent_hook_tx", "") or ""
        if tx:
            try:
                t = max(t, os.path.getmtime(tx))
            except OSError:
                pass
        return t

    def _ai_can_sleep(self, row):
        """Whether this AI tab can stop now and later go on with the same
        conversation: it waits for you, is not on screen, and its command
        resumes the session it is in."""
        if (getattr(row, "kind", None) != "term" or getattr(row, "term", None) is None
                or not _is_ai_icon(getattr(row, "icon_name", None))
                or getattr(row, "dead", False) or getattr(row, "_asleep", False)
                or getattr(row, "_respawn", None)
                or row in (getattr(self, "_left_row", None), getattr(self, "_right_row", None))
                or getattr(row, "agent_status", None) not in ("idle", "ready")):
            return False
        argv = getattr(row, "argv", None) or []
        sid = self._ai_session_of(row)
        got = self._ai_cli_path_of(argv)
        if not sid or not got or sid not in " ".join(argv):
            return False
        # claude saves a session with its first message: none, nothing to resume
        return not self._ai_is_claude(got[0]) or self._claude_session_saved(got[1], sid)

    def _ai_sleep_tick(self):
        """Every few seconds: with memory pressure high for a while, the
        idle AI tab used longest ago sleeps; one, then a wait (shorter
        when pressure nears systemd-oomd's 50% mark)."""
        try:
            if not self._load_settings().get("ai_sleep_on_pressure", True):
                self._mem_high = 0
                return True
            p = _mem_pressure()
            if p is None or p < AI_SLEEP_PRESSURE:
                self._mem_high = 0
                return True
            self._mem_high += 1
            now = time.monotonic()
            wait = AI_SLEEP_URGENT_WAIT_SEC if p >= AI_SLEEP_URGENT_PRESSURE else AI_SLEEP_WAIT_SEC
            slept_at = getattr(self, "_mem_slept_at", None)
            blocked = (now - slept_at < wait) if slept_at is not None else (now < self._mem_wait)
            if self._mem_high < 2 or blocked:
                return True
            rows = [r for r in self._session_rows() if self._ai_can_sleep(r)]
            if rows:
                self._ai_sleep(min(rows, key=self._ai_last_used), p)
                self._mem_slept_at = now
                self._mem_wait = now + wait
        except Exception as e:
            print(f"[tabit] memory watch: {e!r}", file=sys.stderr)
        return True

    def _ai_sleep(self, row, pressure):
        """Stop this AI tab's agent to free memory; the tab stays, and
        opening it goes on with the same conversation."""
        print(f"[tabit] memory pressure {pressure:.0f}%: "
              f"{getattr(row, 'title_text', '?')} sleeps", file=sys.stderr)
        row._asleep = True
        old_tmux = getattr(row, "_live_tmux", None)
        if old_tmux:
            _tmux_kill_session(old_tmux)    # its attach ends: child-exited
        elif getattr(row, "pid", None):
            try:
                os.killpg(row.pid, signal.SIGHUP)
            except OSError:
                os.kill(row.pid, signal.SIGHUP)
        self._save_sessions_soon()

    def _ai_mark_asleep(self, row):
        row._asleep = True
        row.dead = True
        row.pid = None
        row.get_style_context().add_class("dead")
        row.dot.hide()
        row.subtitle.set_text("💤 asleep to free memory · open to wake")
        row.subtitle.set_no_show_all(False)
        row.subtitle.show()
        self._set_agent_status(row, "exited", notify=False)
        row.term.feed(b"\r\n\x1b[2m[tabit] asleep to free memory: "
                      b"open this tab to wake it\x1b[0m\r\n")

    def _ai_mark_exited(self, row):
        row.dead = True
        row.pid = None
        row.get_style_context().add_class("dead")
        row.dot.hide()
        row.subtitle.set_text("exited")
        row.subtitle.set_no_show_all(False)
        row.subtitle.show()
        self._set_agent_status(row, "exited", notify=False)
        row.term.feed(b"\r\n\x1b[2m[tabit] exited: right-click -> Resume tab "
                      b"(or Resume tab in Chat) to continue\x1b[0m\r\n")

    # a woken tab's screen still shows the old prompt, and the screen
    # reading calls that idle at once: a chat waits for its hooks to write
    # (Claude, Grok), or a few seconds for one without hooks; never longer
    # than the grace
    _WAKE_GRACE = 30
    _WAKE_NO_HOOKS = 8

    def _ai_waking(self, row):
        """True while a tab woken a moment ago may not be up yet."""
        since = time.monotonic() - (getattr(row, "_woke_at", None) or -1e9)
        if since >= self._WAKE_GRACE:
            return False
        key = self._agent_hook_key(row) if self._chat_cli_of(row) in ("claude", "grok") else None
        if key:
            return not os.path.exists(os.path.join(AGENT_HOOK_DIR, key))
        return since < self._WAKE_NO_HOOKS

    def _ai_wake(self, row):
        """Start a sleeping AI tab again: its command resumes the session."""
        row._asleep = False
        row.dead = False
        row._died_young = False
        row._wake_on_exit = False
        row._woke_at = time.monotonic()     # see _chat_tab_hook
        row._last_busy = time.time()        # not the first to sleep again before it is used
        row.get_style_context().remove_class("dead")
        row.subtitle.set_text(row.sub_text or "")
        as_ = self._agent_status_mod()
        if as_ is not None:
            row._agent_episode = as_.Episode()
            row._agent_display = as_.Display(ui="unknown")
        self._set_agent_status(row, "unknown", notify=False)
        row.term.feed(b"\x1b[2m[tabit] waking up\x1b[0m\r\n")
        # a tmux tab keeps its hook key, and what its hooks wrote before it
        # slept says "idle": the new claude (or grok) writes its own once up
        key = self._agent_hook_key(row) if self._chat_cli_of(row) in ("claude", "grok") else None
        for name in (key, key + ".bg") if key else ():
            try:
                os.unlink(os.path.join(AGENT_HOOK_DIR, name))
            except OSError:
                pass
        row._agent_hook_mtime = 0
        row._agent_hook_scan = None
        row._agent_hook_seen = None
        path = self._ai_cd_path(row.argv)
        self._spawn_term(row, row.argv,
                         path if path and os.path.isdir(path) else GLib.get_home_dir())
        self._save_sessions_soon()

    @staticmethod
    def _claude_account_remove(name):
        """Delete account `name`: its login and its own files. The shared
        ones are links, and rmtree removes a link, never what it points at."""
        home = os.path.join(CLAUDE_ACCOUNTS_DIR, name)
        if name and os.path.dirname(home) == CLAUDE_ACCOUNTS_DIR:
            shutil.rmtree(home, ignore_errors=True)

    @staticmethod
    def _codex_account_remove(name):
        """Delete Codex account `name`, as for Claude. Its codex left a
        background server (`codex app-server`) running on its own folder:
        that one stops first. Settings refuses while a tab uses the account."""
        home = os.path.join(CODEX_ACCOUNTS_DIR, name)
        if not name or os.path.dirname(home) != CODEX_ACCOUNTS_DIR:
            return
        own = os.path.join(home, "home") + "/"
        for pid in filter(str.isdigit, os.listdir("/proc")):
            if int(pid) == os.getpid():
                continue
            try:
                with open(f"/proc/{pid}/cmdline", "rb") as f:
                    if b"app-server" not in f.read():
                        continue
                fds = os.listdir(f"/proc/{pid}/fd")
                if any(os.readlink(f"/proc/{pid}/fd/{fd}").startswith(own) for fd in fds):
                    os.kill(int(pid), signal.SIGKILL)
            except OSError:
                continue
        shutil.rmtree(home, ignore_errors=True)

    @staticmethod
    def _ai_account_remove(prog, name):
        if prog == "codex":
            Tabit._codex_account_remove(name)
        else:
            Tabit._claude_account_remove(name)

    @staticmethod
    def _claude_usage(account):
        """[{"name", "pct", "resets"}] of a Claude login's limits, asked of
        Anthropic the way Claude's own /usage asks, with that login's token.
        None when it cannot tell (no login, a token past its time: claude
        renews it the next time it runs)."""
        cfg = os.path.join(CLAUDE_ACCOUNTS_DIR, account, "config") if account else CLAUDE_DEFAULT_DIR
        try:
            with open(os.path.join(cfg, ".credentials.json")) as f:
                oauth = json.load(f)["claudeAiOauth"]
            if oauth.get("expiresAt", 0) / 1000 < time.time() + 30:
                return None
            req = urllib.request.Request(
                "https://api.anthropic.com/api/oauth/usage",
                headers={"Authorization": "Bearer " + oauth["accessToken"],
                         "anthropic-beta": "oauth-2025-04-20"})
            with urllib.request.urlopen(req, timeout=8) as r:
                got = json.load(r)
        except (OSError, ValueError, KeyError, TypeError):
            return None
        out = []
        for key, name in (("five_hour", "5h"), ("seven_day", "7d")):
            w = got.get(key) if isinstance(got, dict) else None
            if isinstance(w, dict) and isinstance(w.get("utilization"), (int, float)):
                try:
                    # Python 3.10 takes only 3 or 6 digits of a second: drop them
                    resets = int(datetime.datetime.fromisoformat(
                        re.sub(r"\.\d+", "", w["resets_at"].replace("Z", "+00:00"))).timestamp())
                except (KeyError, TypeError, ValueError):
                    resets = 0
                out.append({"name": name, "pct": round(w["utilization"]), "resets": resets})
        return out or None

    @staticmethod
    def _claude_auth_status(cli):
        """`claude auth status` of one account as a dict, {} if unknown."""
        try:
            out = subprocess.run([cli, "auth", "status"], stdin=subprocess.DEVNULL,
                                 capture_output=True, text=True, timeout=10).stdout
            data = json.loads(out or "{}")
        except (OSError, subprocess.SubprocessError, ValueError):
            return {}
        return data if isinstance(data, dict) else {}

    @staticmethod
    def _codex_auth_status(cli):
        """A Codex account's login in the shape of `claude auth status`:
        loggedIn, email and subscriptionType (the ChatGPT plan), read from
        its auth.json."""
        acct = Tabit._ai_account_of(cli)
        home = os.path.join(CODEX_ACCOUNTS_DIR, acct, "home") if acct else CODEX_DEFAULT_DIR
        try:
            with open(os.path.join(home, "auth.json")) as f:
                auth = json.load(f)
            tok = ((auth.get("tokens") or {}).get("id_token") or "").split(".")
        except (OSError, ValueError, AttributeError):
            return {"loggedIn": False}
        info = {}
        if len(tok) == 3:
            try:
                info = json.loads(base64.urlsafe_b64decode(tok[1] + "=" * (-len(tok[1]) % 4)))
            except (ValueError, TypeError):
                info = {}
        info = info if isinstance(info, dict) else {}
        plan = (info.get("https://api.openai.com/auth") or {}).get("chatgpt_plan_type") or ""
        return {"loggedIn": bool(auth.get("tokens") or auth.get("OPENAI_API_KEY")),
                "email": info.get("email") or "", "subscriptionType": plan}

    @staticmethod
    def _ai_auth_status(cli):
        """The login of a claude or codex CLI path, as a dict."""
        if os.path.basename((cli or "").rstrip("/")) == "codex":
            return Tabit._codex_auth_status(cli)
        return Tabit._claude_auth_status(cli)

    def _ai_session_ids_in_use(self):
        """Session ids already open: held by an AI tab, or running anywhere
        else, a background session included."""
        ids = {d.get("sessionId") for d in self._claude_active_sessions() if d.get("sessionId")}
        return ids | self._ai_tab_session_ids()

    def _ai_tab_session_ids(self):
        """Session ids an AI tab holds: its command, or its hooks, also for
        an agent left running in tmux."""
        ids, keys = set(), set()
        rx = re.compile(_UUID_RE)
        for row in self._session_rows():
            if not _is_ai_icon(getattr(row, "icon_name", None)):
                continue
            ids.update(rx.findall(" ".join(getattr(row, "argv", None) or [])))
            key = self._agent_hook_key(row)
            if key:
                keys.add(key)
        keys.update(name for name, _cli, _p, _a in self._ai_tmux_sessions())
        for key in keys:
            try:
                with open(os.path.join(AGENT_HOOK_DIR, key)) as f:
                    tx = (f.read().split("\n") + ["", ""])[1]
            except OSError:
                continue
            # a Grok transcript is <id>/updates.jsonl: its folder names it
            ids.update(rx.findall(os.path.basename(tx))
                       or rx.findall(os.path.basename(os.path.dirname(tx))))
            # a Codex tab's notify names its sessions, the open one last
            try:
                with open(os.path.join(AGENT_HOOK_DIR, key + ".codex")) as f:
                    named = rx.findall(f.read())
            except OSError:
                named = []
            ids.update(named[-1:])
        return ids

    def _claude_free_sessions(self, path, limit=30, used=None):
        """(id, title, mtime, last prompt, last reply) of the claude
        sessions of a folder that no AI tab holds, newest first. used: the
        held ids, when the caller read them already."""
        path = os.path.expanduser(path or "")
        dirs = []
        for p in (path, os.path.realpath(path)):
            d = os.path.join(CLAUDE_PROJECTS_DIR,
                             re.sub(r"[^A-Za-z0-9]", "-", p))
            if d not in dirs:
                dirs.append(d)
        files = []
        for d in dirs:
            try:
                names = os.listdir(d)
            except OSError:
                continue
            for name in names:
                sid = name[:-len(".jsonl")]
                if name.endswith(".jsonl") and re.fullmatch(_UUID_RE, sid):
                    full = os.path.join(d, name)
                    try:
                        files.append((os.path.getmtime(full), sid, full))
                    except OSError:
                        pass
        used = self._ai_session_ids_in_use() if used is None else used
        out = []
        for mtime, sid, full in sorted(files, reverse=True):
            if sid in used:
                continue
            title = self._claude_session_title(full)
            if title:
                prompt, reply = self._claude_session_last(full)
                out.append((sid, " ".join(title.split())[:60], mtime,
                            prompt, reply))
            if len(out) >= limit:
                break
        return out

    def _ai_folder_sessions(self, cli, folder, used=None):
        """[{"id", "title", "ts"}] of a folder's Claude, Codex, Grok or
        Antigravity conversations that no tab holds, newest first: the new
        chat form's list. The others are read by tabit_chat, which knows their files."""
        folder = os.path.expanduser(folder or "~")
        if cli == "claude":
            return [{"id": sid, "title": title, "ts": mtime}
                    for sid, title, mtime, _q, _a in self._claude_free_sessions(folder, limit=20, used=used)]
        chat = sys.modules.get("tabit_chat")
        lister = {"codex": getattr(chat, "codex_sessions", None),
                  "grok": getattr(chat, "grok_sessions", None),
                  "agy": getattr(chat, "agy_sessions", None)}.get(cli)
        if lister is None:
            return []
        used = self._ai_session_ids_in_use() if used is None else used
        return [s for s in lister(folder) if s["id"] not in used]

    def _ai_newest_free_session(self, tool, folder):
        """The session "Resume session" with no id continues: claude's
        newest in the folder that no AI tab holds, or None. Other CLIs
        keep their own continue tries."""
        if not self._ai_is_claude(tool):
            return None
        found = self._claude_free_sessions(
            os.path.expanduser(folder or GLib.get_home_dir()), limit=1)
        return found[0] if found else None

    @staticmethod
    def _ago(t):
        secs = max(0, time.time() - t)
        for unit, size in (("d", 86400), ("h", 3600), ("min", 60)):
            if secs >= size:
                return f"{int(secs // size)} {unit} ago"
        return "just now"

    @classmethod
    def _ai_tries_with_id(cls, cli, tries, session_id):
        """Put "resume <id>" in front of the normal tries, if an id was given."""
        session_id = (session_id or "").strip()
        if not session_id:
            return list(tries or [])
        template = cls._ai_resume_id_arg(cli)
        if "{id}" in template:
            first = template.replace("{id}", session_id)
        else:
            first = f"{template} {session_id}".strip()
        return [first] + [t for t in (tries or []) if t != first]

    @classmethod
    def _load_ai_clis(cls):
        """List of {cli, try}; try = args after the CLI name, in order."""
        try:
            with open(AI_CLIS_FILE) as f:
                data = json.load(f)
            if isinstance(data, list):
                out = []
                seen = set()
                for item in data:
                    ent = cls._normalize_ai_entry(item)
                    if ent and ent["cli"] not in seen:
                        seen.add(ent["cli"])
                        out.append(ent)
                if out:
                    return out
        except (OSError, ValueError):
            pass
        return [{"cli": e["cli"], "try": list(e["try"])}
                for e in DEFAULT_AI_CLIS]

    @staticmethod
    def _save_ai_clis(entries):
        os.makedirs(CONFIG_DIR, exist_ok=True)
        data = []
        for e in entries:
            if not e.get("cli"):
                continue
            item = {"cli": e["cli"], "try": list(e.get("try") or [])}
            if e.get("resume_id"):  # hand-added override; do not drop it
                item["resume_id"] = e["resume_id"]
            data.append(item)
        with open(AI_CLIS_FILE, "w") as f:
            json.dump(data, f, indent=2)

    @staticmethod
    def _format_try_display(tries):
        return " || ".join(tries) if tries else ""

    @staticmethod
    def _parse_try_display(text):
        # " --continue || resume --last " → list of arg strings
        return [p.strip() for p in text.split("||") if p.strip()]

    @staticmethod
    def _ai_is_claude(cli):
        return os.path.basename(cli.rstrip("/")) == "claude"

    # Interactive Claude stays in bypass only if launched with this flag.
    # `--permission-mode bypassPermissions` also starts bypass in -p tests,
    # but mid-session the mode is unavailable without this one.
    CLAUDE_BYPASS_FLAGS = ("--dangerously-skip-permissions",)

    @classmethod
    def _ai_bypass_tokens(cls, cli, enabled):
        if enabled and cls._ai_is_claude(cli):
            return list(cls.CLAUDE_BYPASS_FLAGS)
        return []

    @classmethod
    def _ai_hook_tokens(cls, cli):
        """Claude loads tabit's hooks, which report its status exactly. Codex
        names its session after each turn, for the tab's chat."""
        if cls._ai_is_claude(cli):
            return ["--settings", CLAUDE_HOOKS_FILE]
        if os.path.basename(cli.rstrip("/")) == "codex":
            return ["-c", CODEX_NOTIFY_ARG]
        return []

    @classmethod
    def _ai_screen_tokens(cls, cli):
        """Grok starts in minimal mode.

        That mode writes the talk into the terminal's own history, which is
        what a phone reads when it scrolls up. Fullscreen keeps the old
        lines inside Grok, so the phone only ever sees the last page.
        """
        if os.path.basename(cli.rstrip("/")) == "grok":
            return ["--minimal"]
        return []

    @staticmethod
    def _ai_cmd_grok_minimal(cmd):
        """Put --minimal on every grok in a command tabit already stored.

        A tab saved before this default has `grok --continue || exec grok`.
        Leave a command that already says --minimal or --fullscreen alone.
        """
        # only where a command starts, after the cd: a folder named grok
        # (or grok-x, or /grokking) is not the program
        head, sep, rest = cmd.partition(" || exit 1; ")
        if not sep:
            head, rest = "", cmd
        word = re.compile(
            r"(?:^|(?<=\|\| )|(?<=exec ))(?P<bin>(?:[\w./-]+/)?grok)(?=\s|$)"
            r"(?P<args>(?:\s+(?!&&|\|\|)[^\s;|&]+)*)")

        def add(match):
            args = match.group("args")
            if re.search(r"(?:^|\s)--(?:minimal|fullscreen)(?:\s|$)", args):
                return match.group(0)
            return match.group("bin") + args + " --minimal"

        return head + sep + word.sub(add, rest)

    @staticmethod
    def _ai_cmd_codex_notify(cmd):
        """Put tabit's notify on every codex in a command tabit already stored:
        a tab saved before it was added gets it the next time it starts."""
        head, sep, rest = cmd.partition(" || exit 1; ")
        if not sep:
            head, rest = "", cmd
        word = re.compile(
            r"(?:^|(?<=\|\| )|(?<=exec ))(?P<bin>(?:[\w./-]+/)?codex)(?=\s|$)"
            r"(?P<args>(?:\s+(?!&&|\|\|)[^\s;|&]+)*)")

        def add(match):
            args = match.group("args")
            if "notify=" in args:
                return match.group(0)
            return match.group("bin") + args + " -c " + shlex.quote(CODEX_NOTIFY_ARG)

        return head + sep + word.sub(add, rest)

    @classmethod
    def _ai_ensure_codex_notify(cls, argv):
        """Same command, with tabit's Codex notify, or argv when nothing changed."""
        return cls._ai_ensure_grok_minimal(argv, cls._ai_cmd_codex_notify)

    @classmethod
    def _ai_ensure_grok_minimal(cls, argv, fix=None):
        """Same command, with Grok's minimal flag (or what `fix` does to it),
        or argv when nothing changed."""
        if not argv or len(argv) != 3 or argv[0] != "/bin/sh":
            return argv
        inner, sess = cls._ai_tmux_unwrap(argv)
        if len(inner) != 3 or inner[0] != "/bin/sh":
            return argv
        new_cmd = (fix or cls._ai_cmd_grok_minimal)(inner[2])
        if new_cmd == inner[2]:
            return argv
        new_inner = ["/bin/sh", "-c", new_cmd]
        return cls._ai_tmux_argv(new_inner, sess) if sess else new_inner

    @staticmethod
    def _ai_strip_bypass_tokens(tokens):
        out = []
        i = 0
        while i < len(tokens):
            t = tokens[i]
            if t == "--dangerously-skip-permissions":
                i += 1
                continue
            # tabit adds its hooks to every claude it builds
            if t == "--settings" and i + 1 < len(tokens) \
                    and tokens[i + 1] == CLAUDE_HOOKS_FILE:
                i += 2
                continue
            if t == "-c" and i + 1 < len(tokens) and tokens[i + 1] == CODEX_NOTIFY_ARG:
                i += 2           # ... and its notify to every codex
                continue
            if t == "--model" and i + 1 < len(tokens):      # tabit adds the tab's own model
                i += 2
                continue
            if t == "--effort" and i + 1 < len(tokens):     # ... and its own effort
                i += 2
                continue
            if t == "-c" and i + 1 < len(tokens) \
                    and tokens[i + 1].startswith("model_reasoning_effort="):
                i += 2
                continue
            if t == "--permission-mode" and i + 1 < len(tokens) \
                    and tokens[i + 1] == "bypassPermissions":
                i += 2
                continue
            if t.startswith("--permission-mode=") and \
                    t.split("=", 1)[1] == "bypassPermissions":
                i += 1
                continue
            out.append(t)
            i += 1
        return out

    @classmethod
    def _ai_has_bypass(cls, argv):
        if not argv:
            return False
        inner, _sess = cls._ai_tmux_unwrap(argv)
        blob = inner[2] if len(inner) == 3 else " ".join(inner)
        return "--dangerously-skip-permissions" in blob

    @classmethod
    def _ai_model_of(cls, argv):
        """The model a Claude tab's command asks for (--model), or ""."""
        inner, _sess = cls._ai_tmux_unwrap(argv or [])
        m = re.search(r"(?:^|\s)--model[ =](\S+)", inner[2] if len(inner) == 3 else "")
        return m.group(1).strip("'\"") if m else ""

    @classmethod
    def _ai_effort_of(cls, argv):
        """The thinking effort a tab's command asks for, or "": claude's
        --effort, codex's -c model_reasoning_effort=."""
        inner, _sess = cls._ai_tmux_unwrap(argv or [])
        m = re.search(r"(?:^|\s)(?:--effort[ =]|'?model_reasoning_effort=)([A-Za-z]+)",
                      inner[2] if len(inner) == 3 else "")
        return m.group(1) if m else ""

    @staticmethod
    def _ai_effort_tokens(cli, effort):
        """How claude, codex and agy are told a thinking effort."""
        prog = os.path.basename(cli.rstrip("/"))
        if not effort:
            return []
        if prog in ("claude", "agy"):
            return ["--effort", effort]
        if prog == "codex":
            return ["-c", f"model_reasoning_effort={effort}"]
        return []

    @classmethod
    def _ai_argv(cls, cli, path, tries=None, bypass=False, model="", effort=""):
        # For each try string T: run `cli T`; if all fail, plain `cli`.
        c = shlex.quote(cli)
        d = shlex.quote(path)
        # a model and effort picked for this tab (a chat switched them): kept in the command
        model_tokens = (["--model", model] if model and os.path.basename(
            cli.rstrip("/")) in ("claude", "codex", "agy") else []) + cls._ai_effort_tokens(cli, effort)
        tail = " ".join(shlex.quote(t) for t in (
            cls._ai_bypass_tokens(cli, bypass) + cls._ai_hook_tokens(cli)
            + model_tokens + cls._ai_screen_tokens(cli)))
        tail = f" {tail}" if tail else ""
        parts = [f"cd {d} || exit 1"]
        cmds = []
        for t in tries or []:
            t = t.strip()
            if not t:
                continue
            # quote each token so user can write: resume --last
            try:
                tokens = cls._ai_strip_bypass_tokens(shlex.split(t))
            except ValueError:
                tokens = t.split()
            extra = " ".join(shlex.quote(tok) for tok in tokens)
            cmds.append(f"{c} {extra}{tail}" if extra else f"{c}{tail}")
        cmds.append(f"exec {c}{tail}")
        parts.append(" || ".join(cmds))
        return ["/bin/sh", "-c", "; ".join(parts)]

    @staticmethod
    def _ai_tmux_sessions():
        """Live `ai-*` tmux sessions as (name, cli, path, attached).

        These outlive tabit on purpose, so after a restart they are the only
        trace of an agent that is still running.
        """
        fmt = ["list-sessions", "-F",
               "#{session_name}\t#{pane_current_path}\t#{session_attached}"]
        prefix = "ai-"
        rows, seen = [], set()
        for line in (_tmux_lines([*TMUX_AI_SOCKET, *fmt])
                     + _tmux_lines([*TMUX_OLD_SOCKET, *fmt])):
            parts = line.split("\t")
            if (len(parts) < 3 or not parts[0].startswith(prefix)
                    or parts[0] in seen):
                continue
            name = parts[0]
            seen.add(name)
            rest = name[len(prefix):]
            bits = rest.split("-")
            cli = bits[0] if bits and bits[0] else "ai"
            rows.append((name, cli, parts[1],
                         parts[2] not in ("", "0")))
        return rows

    @classmethod
    def _ai_cd_path(cls, argv):
        """Working dir encoded as `cd PATH || exit 1; ...` in an AI argv."""
        if not argv:
            return None
        inner, _sess = cls._ai_tmux_unwrap(argv)
        if len(inner) != 3 or inner[0] != "/bin/sh":
            return None
        cmd = inner[2]
        if not cmd.startswith("cd "):
            return None
        rest = cmd[3:]
        for sep in (" || exit 1; ", " || exit 1;"):
            if sep in rest:
                rest = rest.split(sep, 1)[0]
                break
        try:
            got = shlex.split(rest)[0]
        except Exception:
            got = rest.strip().strip("'\"")
        return got or None

    def _ai_sub(self, path, cli=None):
        """Sidebar subtitle for an AI tab: short path, no [tmux] tag, and
        the Claude account first while there is more than one login."""
        if not path:
            return ""
        return Tabit._ai_account_tag(cli) + self._short_path(os.path.expanduser(path))

    @classmethod
    def _ai_account_tag(cls, cli):
        """"@<account> · " for a Claude tab (@Default for claude itself)
        while two or more logins are here; "" otherwise."""
        if not cli or not cls._ai_is_claude(cli) or cls._claude_logged_in_count() <= 1:
            return ""
        return f"@{cls._claude_account_of(cli) or 'Default'} · "

    @classmethod
    def _ai_account_sub(cls, argv, sub):
        """A saved Claude tab's subtitle with its account first, or without
        it, as the logins here are now: also on a tab saved before."""
        got = cls._ai_cli_path_of(argv)
        if not got or not cls._ai_is_claude(got[0]):
            return sub
        own = f"@{cls._claude_account_of(got[0]) or 'Default'} · "
        bare = sub[len(own):] if (sub or "").startswith(own) else sub
        tag = cls._ai_account_tag(got[0])  # "" with one login: nothing to tell apart
        return f"{tag}{bare}" if tag and bare else (tag[:-3] if tag else bare)

    @staticmethod
    def _claude_logged_in_count():
        """How many Claude logins this computer holds: the default one and
        each account with a login file (Linux keeps it in the config dir)."""
        dirs = [CLAUDE_DEFAULT_DIR] + [
            os.path.join(CLAUDE_ACCOUNTS_DIR, name, "config")
            for name, _cli in Tabit._claude_accounts()]
        return sum(os.path.isfile(os.path.join(d, ".credentials.json")) for d in dirs)

    @staticmethod
    def _short_path(path):
        home = GLib.get_home_dir()
        if path == home:
            return "~"
        if path.startswith(home + "/"):
            path = "~" + path[len(home):]
        return path if len(path) <= 34 else "…" + path[-33:]

    @staticmethod
    def _ai_tmux_session(cli, path, unique=False):
        """tmux name for this CLI+folder.

        Stable so resume/reopen reattaches. unique=True (resume unchecked)
        adds a suffix so a new agent starts and the old session is left alone.
        """
        base = os.path.basename(os.path.normpath(path)) or "home"
        # an account's CLI is a path: name it by the program and the account
        label = os.path.basename(cli.rstrip("/")) or cli
        acct = Tabit._ai_account_of(cli)
        if acct:
            label = f"{label}-{acct}"
        slug = re.sub(r"[^A-Za-z0-9_-]", "-", f"{label}-{base}")[:32].strip("-")
        # tmux rejects "." and ":" in names; the digest keeps two folders with
        # the same basename apart. sha1, not hash(): Python randomises string
        # hashing per process, so the "stable" name differed on every start
        # and Resume opened a second agent instead of attaching to the first.
        key = f"{cli}\0{os.path.normpath(path)}".encode()
        digest = hashlib.sha1(key).hexdigest()[:6]
        name = f"ai-{slug}-{digest}"
        if unique:
            name = f"{name}-{os.urandom(2).hex()}"
        return name

    @classmethod
    def _ai_tmux_argv(cls, argv, session):
        """Wrap an AI argv so it runs in a named tmux session.

        Attach when the session is already there — that is the whole point:
        the agent keeps running while tabit restarts. tmux only runs the
        command when it has to create the session, so the continue/resume
        chain inside applies to the first launch only.
        """
        if len(argv) != 3 or argv[0] != "/bin/sh":
            return argv
        inner = shlex.quote(argv[2])
        name = shlex.quote(session)
        tgt = shlex.quote(_tmux_exact(session))
        new_sock, old_sock = (" ".join(x) for x in (TMUX_AI_SOCKET, TMUX_OLD_SOCKET))
        # $S: the tabit socket, unless only the default one (an older
        # tabit's server) has this session. Both named with -L: a $TMUX in
        # the environment would win over a bare tmux and hide the old one.
        pick = (f"tmux {new_sock} has-session -t {tgt} 2>/dev/null"
                f" || ! tmux {old_sock} has-session -t {tgt} 2>/dev/null"
                f" && S='{new_sock}' || S='{old_sock}' ; ")
        opts = " ".join(
            f"tmux $S set-option -t {tgt} {shlex.quote(k)} {shlex.quote(v)}"
            f" >/dev/null 2>&1;"
            for k, v in AI_TMUX_OPTS)
        src = ""
        if os.path.isfile(USER_TMUX_CONF):
            src = (f"tmux $S source-file {shlex.quote(USER_TMUX_CONF)}"
                   f" >/dev/null 2>&1; ")
        # keep ";" a separate word — glued to the quoted command it becomes
        # part of that token and the unwrap parses "claude;" as the CLI name
        if not _ai_scopes_on():
            return ["/bin/sh", "-c",
                    f"{pick}{src}tmux $S has-session -t {tgt} 2>/dev/null"
                    f" || tmux $S new-session -d -s {name} {inner} ;"
                    f" {opts}"
                    f" exec tmux $S attach-session -t {tgt}"]
        # systemd-oomd kills a whole cgroup: each agent gets a scope of its
        # own, and a tmux server this starts goes in TMUX_AI_SERVER_UNIT, not
        # in tabit's (unit names as ai-scopes gives them). A scope that is
        # still up (an old agent's leftovers) is left alone: the agent then
        # starts without one. Two tabs starting the server at once: the one
        # whose scope is refused starts its session plainly.
        unit = shlex.quote(_ai_scope_unit(session))
        srv = TMUX_AI_SERVER_UNIT
        run = "systemd-run --user --scope -q --collect --slice=app.slice -p Delegate=yes"
        return ["/bin/sh", "-c",
                f"{pick}{src}tmux $S has-session -t {tgt} 2>/dev/null || {{"
                f" set -- /bin/sh -c {inner} ;"
                f" systemctl --user reset-failed {unit} {srv} >/dev/null 2>&1 ;"
                f" systemctl --user is-active --quiet {unit}"
                f' || set -- {run} --unit={unit} -- "$@" ;'
                f" tmux $S list-sessions >/dev/null 2>&1"
                f" || {run} --unit={srv} --"
                f' tmux $S new-session -d -s {name} "$@" ;'
                f" tmux $S has-session -t {tgt} 2>/dev/null"
                f' || tmux $S new-session -d -s {name} "$@" ; }} ;'
                f" {opts}"
                f" exec tmux $S attach-session -t {tgt}"]

    @classmethod
    def _ai_launch_pair(cls, cli, cwd, tries, bypass=False, tmux=False,
                        continue_now=True, resume_later=True, new_sid=None,
                        resume_id=None, model="", effort=""):
        """(launch argv, stored argv, icon) for a new +AI tab.

        The two questions are separate: continue_now picks what runs now
        (the tries, or a fresh start); resume_later picks what the tab keeps
        for the next time tabit opens it. Both share one tmux name, so a
        restore still reattaches to an agent that is running.

        new_sid: for a new session, the id to start it with, when the CLI
        takes one. The stored argv then resumes that id and nothing else.

        resume_id: one exact session to continue now. No --continue behind
        it, which would open another of the folder's sessions without a
        word: an id that is not there leaves claude's error on screen and a
        shell. Its tmux session is its own, named after the id, so a folder
        with many sessions does not hand back the one already running.
        """
        resume_id = (resume_id or "").strip() if continue_now else ""
        tries = list(tries or [])
        launch = cls._ai_argv(cli, cwd, tries if continue_now else [],
                              bypass=bypass, model=model, effort=effort)
        stored = cls._ai_argv(cli, cwd, tries if resume_later else [],
                              bypass=bypass, model=model, effort=effort)
        base = os.path.basename(cli.rstrip("/"))
        if base in AI_SESSION_FILES and not continue_now:
            # Its id is not known until the first message. Until then a
            # restart starts fresh: "the newest in this folder" may be
            # another tab's session. The hunt fills the id in.
            stored = cls._ai_argv(cli, cwd, [], bypass=bypass, model=model, effort=effort)
        new_arg = AI_NEW_ID_ARGS.get(base)
        if new_sid and new_arg and not continue_now:
            # exec, not a try: "a || b" also runs b when a exits nonzero
            # after a normal session, and b would be a second agent.
            flag = " ".join(shlex.quote(t) for t in shlex.split(
                new_arg.replace("{id}", new_sid)))
            head, _sep, tail = launch[2].rpartition("; exec ")
            launch = ["/bin/sh", "-c", "%s; exec %s" % (
                head, tail.replace(shlex.quote(cli), "%s %s" % (
                    shlex.quote(cli), flag), 1))]
            if resume_later:
                # No --continue behind it: a session that never got a
                # message is not saved, and falling back to the newest
                # one in the folder would pick up another tab's session.
                stored = cls._ai_argv(
                    cli, cwd, cls._ai_tries_with_id(cli, [], new_sid),
                    bypass=bypass, model=model, effort=effort)
        if resume_id:
            first = cls._ai_tries_with_id(cli, [], resume_id)[0]
            ways = [first]
            if cls._ai_is_claude(cli):
                # a session running in the background refuses --resume;
                # `claude attach <short id>` opens it (and ignores, with a
                # warning, the hooks flag every try gets)
                ways.append("attach " + resume_id[:8])
            plain = cls._ai_argv(cli, cwd, [], bypass=bypass, model=model, effort=effort)
            head, _sep, tail = plain[2].rpartition("; exec ")
            tries = " || ".join(tail.replace(shlex.quote(cli), "%s %s" % (
                shlex.quote(cli), " ".join(shlex.quote(t) for t in shlex.split(w))), 1)
                for w in ways)
            note = shlex.quote(f"\n[tabit] {os.path.basename(cli)} could not "
                               f"open session {resume_id} in {cwd}: see above\n")
            launch = ["/bin/sh", "-c", "%s; %s || { printf %%b %s; "
                      'exec "${SHELL:-sh}"; }' % (head, tries, note)]
            stored = cls._ai_argv(cli, cwd, ways if resume_later else [],
                                  bypass=bypass, model=model, effort=effort)
        if not tmux:
            return launch, stored, ICON_AI
        name = cls._ai_tmux_session(cli, cwd, unique=not continue_now)
        if resume_id:
            name += "-" + (re.sub(r"[^A-Za-z0-9]", "", resume_id)[:8] or "id")
        return (cls._ai_tmux_argv(launch, name),
                cls._ai_tmux_argv(stored, name), ICON_AI_TMUX)

    @classmethod
    def _ai_cli_path_of(cls, argv):
        """(cli, path) of an AI argv, tmux or not, or None."""
        inner, _sess = cls._ai_tmux_unwrap(argv or [])
        plain = cls._ai_argv_plain(inner)
        if len(plain) != 3:
            return None
        split_marker = " || exit 1; exec "
        if split_marker not in plain[2]:
            return None
        cd_part, cli_quoted = plain[2].split(split_marker, 1)
        path_quoted = cd_part[3:]
        try:
            path_val = shlex.split(path_quoted)[0]
        except Exception:
            path_val = path_quoted.strip("'\"")
        try:
            cli_val = shlex.split(cli_quoted)[0]
        except Exception:
            cli_val = cli_quoted.strip("'\"")
        return cli_val, path_val

    def _ai_follow_session(self, row):
        """Keep the session a tab comes back to after a restart the one its
        claude is in now. /clear, /resume and a plan's "clear context" give
        claude another session id; a tab that kept the old one went back to
        an older conversation. Only a tab that resumes an id already, or
        was asked to resume, follows: "start fresh" tabs stay fresh."""
        sid = re.findall(_UUID_RE, os.path.basename(
            getattr(row, "_agent_hook_tx", "") or ""))
        argv = getattr(row, "argv", None) or []
        if not sid or not argv:
            return
        held = re.findall(_UUID_RE, " ".join(argv))
        if sid[-1] in held or not (held or getattr(row, "ai_hunt", False)):
            return
        new = self._ai_argv_with_session(argv, sid[-1])
        if new != argv:
            row.argv = new
            self._save_sessions_soon()

    def _ai_session_open_elsewhere(self, sid):
        """The `claude agents` entry of a session already open in a terminal
        (not in the background: attach opens that one safely), or None. Two
        claudes writing one session fork its history, and a later resume
        may follow the older branch."""
        for d in self._claude_active_sessions():
            if d.get("sessionId") == sid and d.get("kind") != "background":
                return d
        return None

    @classmethod
    def _ai_argv_with_session(cls, argv, sid):
        """The same tab, now resuming session `sid` and nothing else.

        Same rule as a new Claude tab: its own id, then a plain start --
        never --continue, which would pick up another tab's session.
        """
        got = cls._ai_cli_path_of(argv)
        if got is None:
            return argv
        cli, path = got
        new = cls._ai_argv(cli, path, cls._ai_tries_with_id(cli, [], sid),
                           bypass=cls._ai_has_bypass(argv), model=cls._ai_model_of(argv),
                           effort=cls._ai_effort_of(argv))
        _inner, sess = cls._ai_tmux_unwrap(argv)
        return cls._ai_tmux_argv(new, sess) if sess else new

    @staticmethod
    def _ai_session_id_from_links(cli, links):
        """The session id in the files an agent holds open, or None.
        For codex, require a single unique id so a shared daemon holding
        several sessions open is never misattributed to one tab."""
        name = os.path.basename((cli or "").rstrip("/"))
        rx = AI_SESSION_FILES.get(name)
        if rx is None:
            return None
        ids = []
        for link in links:
            m = rx.search(link or "")
            if m and m.group(1) not in ids:
                ids.append(m.group(1))
        if not ids:
            return None
        if name == "codex" and len(ids) > 1:
            return None
        return ids[0]

    _ai_new_id_cache = {}

    @classmethod
    def _ai_takes_new_id(cls, cli):
        """Whether this CLI takes --session-id for a new session.

        Asked of the program itself: the name alone cannot tell the xAI
        grok from another grok, or a claude too old to have the flag, and
        either one would exit at once on `--session-id`.
        """
        if os.path.basename(cli.rstrip("/")) not in AI_NEW_ID_ARGS:
            return False
        exe = shutil.which(os.path.expanduser(cli))
        if not exe:
            return False
        if exe not in cls._ai_new_id_cache:
            try:
                out = subprocess.run(
                    [exe, "--help"], capture_output=True, text=True,
                    timeout=5, stdin=subprocess.DEVNULL)
            except (OSError, subprocess.SubprocessError):
                return False  # not cached: a slow first start is not a no
            if out.returncode != 0:
                return False  # same: a failed --help says nothing
            cls._ai_new_id_cache[exe] = (
                "--session-id" in (out.stdout or "") + (out.stderr or ""))
        return cls._ai_new_id_cache[exe]

    @staticmethod
    def _ai_tries_of(cmd):
        """Read the try strings back out of a built AI command.

        Lets the rename popover flip the tmux box without rebuilding the tries
        from the CLI list, which would drop a session id the tab was made with.
        """
        marker = " || exit 1; "
        i = cmd.find(marker)
        if i == -1:
            return []
        out = []
        for part in cmd[i + len(marker):].split(" || ")[:-1]:  # last = exec cli
            try:
                toks = shlex.split(part)
            except ValueError:
                continue
            if len(toks) > 1:
                rest = Tabit._ai_strip_bypass_tokens(toks[1:])
                # tabit adds this itself; keeping it here would add a second
                if os.path.basename(toks[0].rstrip("/")) == "grok":
                    rest = [t for t in rest if t != "--minimal"]
                if rest:
                    out.append(" ".join(rest))
        return out

    @classmethod
    def _ai_tmux_unwrap(cls, argv):
        """(inner argv, tmux session) for a wrapped AI tab, else (argv, None).

        Everything that edits an AI command has to unwrap first: the tmux
        wrapper carries the original command as a quoted argument, so a plain
        string search finds the inner markers and parses the wrong thing.
        """
        if (len(argv) != 3 or argv[0] != "/bin/sh"
                or " new-session " not in argv[2]
                or not re.match(r"\s*(?:exec\s+)?tmux\s", argv[2])):
            return argv, None
        try:
            toks = shlex.split(argv[2])
            i = toks.index("new-session")
            j = toks.index("-s", i)
            cmd = toks[j + 2]
            if cmd == "$@":         # in a scope: "set -- /bin/sh -c <cmd>"
                k = toks.index("set")
                cmd = toks[k + 4]
            return ["/bin/sh", "-c", cmd.rstrip(";")], toks[j + 1]
        except (ValueError, IndexError):
            return argv, None

    @classmethod
    def _ai_argv_plain(cls, argv):
        """Strip the continue/resume tries from a stored AI argv, leaving just
        `cd <path>; exec <cli>` so a restored AI tab starts fresh."""
        inner, session = cls._ai_tmux_unwrap(argv)
        if session is not None:
            plain = cls._ai_argv_plain(inner)
            return cls._ai_tmux_argv(plain, session)
        marker = " || exit 1; "
        if len(argv) != 3 or argv[0] != "/bin/sh":
            return argv
        cmd = argv[2]
        i = cmd.find(marker)
        if i == -1:
            return argv
        cd_part = cmd[:i]                        # "cd <path>"
        exec_part = cmd[i + len(marker):].rsplit(" || ", 1)[-1]  # "exec <cli>"
        if not exec_part.startswith("exec "):
            return argv
        return ["/bin/sh", "-c", f"{cd_part}{marker}{exec_part}"]

    def _fill_ai_combo(self, combo, entries, prefer=None):
        names = [e["cli"] for e in entries]
        combo.remove_all()
        for name in names:
            combo.append_text(name)
        prefer = prefer or (names[0] if names else "")
        if prefer in names:
            combo.set_active(names.index(prefer))
        elif prefer:
            combo.get_child().set_text(prefer)
            combo.set_active(-1)
        elif names:
            combo.set_active(0)

    def _on_manage_ai_clis(self, parent, combo=None):
        """Edit CLI names and their continue/resume try lists."""
        entries = self._load_ai_clis()
        # columns: cli name, try display ("a || b")
        store = Gtk.ListStore(str, str)
        for e in entries:
            store.append([e["cli"], self._format_try_display(e.get("try"))])

        dialog = Gtk.Dialog(title="Manage AI CLI list", transient_for=parent,
                            modal=True)
        dialog.add_buttons(
            "Reset defaults", Gtk.ResponseType.APPLY,
            "Cancel", Gtk.ResponseType.CANCEL,
            "Save", Gtk.ResponseType.OK)
        dialog.set_default_size(560, 360)
        dialog.set_default_response(Gtk.ResponseType.OK)
        root = dialog.get_content_area()
        root.set_spacing(10)
        for side in ("top", "bottom", "start", "end"):
            getattr(root, f"set_margin_{side}")(12)

        header = Gtk.Label(xalign=0)
        header.set_markup(
            "<b>AI command list</b>\n"
            "<span size='small' foreground='#7a7a88'>"
            "Continue tries: arguments after the CLI, tried left→right with "
            "<tt>||</tt>, then a plain start. "
            "Example: <tt>--continue</tt> or <tt>resume --last</tt>"
            "</span>")
        root.pack_start(header, False, False, 0)

        mid = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        scroll = Gtk.ScrolledWindow()
        scroll.set_policy(Gtk.PolicyType.AUTOMATIC, Gtk.PolicyType.AUTOMATIC)
        scroll.set_shadow_type(Gtk.ShadowType.IN)
        scroll.set_hexpand(True)
        scroll.set_vexpand(True)
        scroll.set_min_content_height(200)

        tree = Gtk.TreeView(model=store)
        tree.set_headers_visible(True)
        tree.set_reorderable(True)
        sel = tree.get_selection()
        sel.set_mode(Gtk.SelectionMode.SINGLE)

        def on_cli_edited(_cell, path, text):
            text = text.strip()
            if not text:
                return
            it = store.get_iter(path)
            for i, row in enumerate(store):
                if row[0] == text and str(i) != path:
                    return
            store[it][0] = text

        def on_try_edited(_cell, path, text):
            store[store.get_iter(path)][1] = text.strip()

        cell_cli = Gtk.CellRendererText(editable=True)
        cell_cli.set_property("ypad", 6)
        cell_cli.set_property("xpad", 8)
        cell_cli.connect("edited", on_cli_edited)
        col_cli = Gtk.TreeViewColumn("CLI", cell_cli, text=0)
        col_cli.set_min_width(120)
        col_cli.set_resizable(True)
        tree.append_column(col_cli)

        cell_try = Gtk.CellRendererText(editable=True)
        cell_try.set_property("ypad", 6)
        cell_try.set_property("xpad", 8)
        cell_try.connect("edited", on_try_edited)
        col_try = Gtk.TreeViewColumn("Continue tries ( || separated)",
                                    cell_try, text=1)
        col_try.set_expand(True)
        col_try.set_resizable(True)
        tree.append_column(col_try)

        scroll.add(tree)
        mid.pack_start(scroll, True, True, 0)

        side = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        btn_up = Gtk.Button.new_from_icon_name("go-up-symbolic",
                                               Gtk.IconSize.BUTTON)
        btn_down = Gtk.Button.new_from_icon_name("go-down-symbolic",
                                                 Gtk.IconSize.BUTTON)
        btn_del = Gtk.Button.new_from_icon_name("list-remove-symbolic",
                                                Gtk.IconSize.BUTTON)
        for b, tip in ((btn_up, "Move up"), (btn_down, "Move down"),
                       (btn_del, "Remove")):
            b.set_tooltip_text(tip)
            side.pack_start(b, False, False, 0)
        mid.pack_start(side, False, False, 0)
        root.pack_start(mid, True, True, 0)

        add_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        add_cli = Gtk.Entry()
        add_cli.set_placeholder_text("CLI, e.g. claude")
        add_cli.set_width_chars(12)
        add_try = Gtk.Entry()
        add_try.set_placeholder_text("Continue tries, e.g. --continue")
        add_try.set_hexpand(True)
        btn_add = Gtk.Button.new_from_icon_name("list-add-symbolic",
                                                Gtk.IconSize.BUTTON)
        btn_add.set_label("Add")
        btn_add.set_always_show_image(True)
        add_row.pack_start(add_cli, False, False, 0)
        add_row.pack_start(add_try, True, True, 0)
        add_row.pack_start(btn_add, False, False, 0)
        root.pack_start(add_row, False, False, 0)

        foot = Gtk.Label(
            label="Saved to ~/.config/tabit/ai_clis.json  ·  "
                  "Runs: cd <path> && (cli <try1> || cli <try2> || … || cli)",
            xalign=0)
        foot.get_style_context().add_class("session-sub")
        root.pack_start(foot, False, False, 0)

        def selected_iter():
            _model, it = sel.get_selected()
            return it

        def on_up(_b):
            it = selected_iter()
            if it is None:
                return
            path = store.get_path(it)
            if path[0] == 0:
                return
            store.swap(it, store.get_iter((path[0] - 1,)))

        def on_down(_b):
            it = selected_iter()
            if it is None:
                return
            path = store.get_path(it)
            if path[0] >= store.iter_n_children(None) - 1:
                return
            store.swap(it, store.get_iter((path[0] + 1,)))

        def on_del(_b):
            it = selected_iter()
            if it is not None:
                store.remove(it)

        def on_add(_b=None):
            name = add_cli.get_text().strip()
            if not name:
                return
            for row in store:
                if row[0] == name:
                    add_cli.set_text("")
                    add_try.set_text("")
                    return
            store.append([name, add_try.get_text().strip()])
            add_cli.set_text("")
            add_try.set_text("")
            n = store.iter_n_children(None)
            last = store.get_iter((n - 1,))
            sel.select_iter(last)
            tree.scroll_to_cell(store.get_path(last), None, False, 0, 0)

        def refill(defaults):
            store.clear()
            for e in defaults:
                store.append([e["cli"], self._format_try_display(e.get("try"))])

        def store_to_entries():
            # resume_id has no column here; carry it over so editing the try
            # list does not silently drop a hand-added override
            keep_id = {e["cli"]: e["resume_id"] for e in entries
                       if e.get("resume_id")}
            out, seen = [], set()
            for row in store:
                name = row[0].strip()
                if not name or name in seen:
                    continue
                seen.add(name)
                item = {
                    "cli": name,
                    "try": self._parse_try_display(row[1] or ""),
                }
                if name in keep_id:
                    item["resume_id"] = keep_id[name]
                out.append(item)
            return out or [{"cli": e["cli"], "try": list(e["try"])}
                           for e in DEFAULT_AI_CLIS]

        btn_up.connect("clicked", on_up)
        btn_down.connect("clicked", on_down)
        btn_del.connect("clicked", on_del)
        btn_add.connect("clicked", on_add)
        add_cli.connect("activate", on_add)
        add_try.connect("activate", on_add)

        dialog.show_all()
        while True:
            resp = dialog.run()
            if resp == Gtk.ResponseType.APPLY:
                refill(DEFAULT_AI_CLIS)
                continue
            if resp == Gtk.ResponseType.OK:
                ordered = store_to_entries()
                self._save_ai_clis(ordered)
                if combo is not None:
                    cur = (combo.get_active_text() or "").strip()
                    self._fill_ai_combo(combo, ordered, prefer=cur)
            break
        dialog.destroy()

    def _on_add_ai(self, _btn):
        if self._raise_open_dialog("ai"):
            return
        last = self._load_ai_last()
        entries = self._load_ai_clis()
        dialog = Gtk.Dialog(title="New AI session", transient_for=self,
                            modal=True)
        self._register_dialog("ai", dialog)
        dialog.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                           "Open", Gtk.ResponseType.OK)
        grid = Gtk.Grid(row_spacing=6, column_spacing=6, margin=12)

        cli = Gtk.ComboBoxText.new_with_entry()
        self._fill_ai_combo(cli, entries, prefer=last.get("cli"))
        manage = Gtk.Button(label="Edit list…")
        manage.connect("clicked",
                       lambda *_: self._on_manage_ai_clis(dialog, cli))
        cli_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
        cli_box.pack_start(cli, True, True, 0)
        cli_box.pack_start(manage, False, False, 0)

        # which Claude login the tab uses (Settings > AI adds more)
        accounts = dict(self._claude_accounts())
        acct = Gtk.ComboBoxText()
        acct.append("", "Default")
        for name in accounts:
            acct.append(name, name)
        if not acct.set_active_id(last.get("account") or ""):
            acct.set_active_id("")
        acct.set_tooltip_text("The Claude account this tab logs in with. "
                              "Add one in Settings > AI.")
        acct_lbl = Gtk.Label(label="Account", xalign=0)
        for w in (acct_lbl, acct):
            w.set_no_show_all(True)

        path_default = last.get("path") or GLib.get_home_dir()
        if self._load_settings().get("shell_inherit_cwd", False):
            cwd = self._focused_cwd()
            if cwd:
                path_default = cwd  # inherit the focused tab's path
        path = Gtk.Entry(text=path_default, width_chars=36)
        browse = Gtk.Button(label="Browse…")

        def on_browse(_b):
            chooser = Gtk.FileChooserDialog(
                title="Working directory", parent=dialog,
                action=Gtk.FileChooserAction.SELECT_FOLDER,
                modal=True)
            self._open_dialogs.add(chooser)
            chooser.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                                "Select", Gtk.ResponseType.OK)
            if os.path.isdir(path.get_text()):
                chooser.set_current_folder(path.get_text())
            def _on_folder_resp(ch, ch_resp):
                if ch_resp == Gtk.ResponseType.OK:
                    path.set_text(ch.get_filename())
                self._open_dialogs.discard(ch)
                ch.destroy()
            chooser.connect("response", _on_folder_resp)
            chooser.show_all()

        browse.connect("clicked", on_browse)
        path_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
        path_box.pack_start(path, True, True, 0)
        path_box.pack_start(browse, False, False, 0)

        resume_chk = Gtk.CheckButton(label="Resume session")
        resume_chk.set_active(False)
        resume_chk.set_tooltip_text(
            "Unticked: start a new session.\nTicked: continue one: the "
            "Session ID below, or else the newest session in this folder "
            "that no AI tab holds.")
        # What the tab does the next time tabit opens it. Settings →
        # "New +AI tabs: start fresh after tabit reopens" is the default.
        later_chk = Gtk.CheckButton(
            label="Resume when tabit reopens")
        later_chk.set_active(
            not self._load_settings().get("ai_fresh_on_restore", False))
        later_chk.set_tooltip_text(
            "Ticked: after tabit restarts, this tab continues its session.\n"
            "Claude resumes this tab's own session: the new one, or the one "
            "it resumed.\n"
            "Unticked: it starts a new one each time.\n"
            "In tmux, a still-running agent is always reattached; this only "
            "matters once the tmux session is gone (reboot, killed).")

        # Optional exact session to resume; empty = whatever the CLI's own
        # continue/resume tries pick (usually the newest in that folder).
        sid = Gtk.Entry(width_chars=36)
        sid.set_placeholder_text("Session ID (optional)")
        sid.set_tooltip_text(
            "Resume one specific session instead of the most recent one.\n"
            "With an id, only that session: if this folder has no such "
            "session, the tab says so instead of opening another one.")
        # Claude: pick one of the folder's sessions no AI tab holds
        pick = Gtk.MenuButton()
        pick.set_image(Gtk.Image.new_from_icon_name(
            "pan-down-symbolic", Gtk.IconSize.BUTTON))
        pick.set_tooltip_text("Sessions of this folder that no AI tab holds")
        pick_pop = Gtk.Popover()
        pick.set_popover(pick_pop)
        pick_list = Gtk.ListBox()
        pick_sw = Gtk.ScrolledWindow()
        pick_sw.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        pick_sw.set_propagate_natural_height(True)
        pick_sw.set_max_content_height(360)
        pick_sw.set_size_request(440, -1)   # wide enough for a title
        pick_sw.add(pick_list)
        pick_pop.add(pick_sw)
        pick_sw.show_all()      # a popover is not reached by show_all()
        sid_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
        sid_box.pack_start(sid, True, True, 0)
        sid_box.pack_start(pick, False, False, 0)
        sid_lbl = Gtk.Label(label="Session ID", xalign=0)
        # shown only when a session is continued, not for a new one
        for w in (sid_lbl, sid_box):
            w.set_no_show_all(True)

        def fill_picker(*_a):
            if not pick.get_active():
                return
            for child in pick_list.get_children():
                child.destroy()
            folder = os.path.expanduser(
                (path.get_text() or "").strip() or GLib.get_home_dir())
            found = self._claude_free_sessions(folder)
            if not found:
                row = Gtk.ListBoxRow(selectable=False, activatable=False)
                row.add(Gtk.Label(label="No other sessions in this folder",
                                  margin=10))
                pick_list.add(row)
            for sess_id, title, mtime, last_q, last_a in found:
                row = Gtk.ListBoxRow()
                row._sid = sess_id
                vb = Gtk.Box(orientation=Gtk.Orientation.VERTICAL,
                             margin=6, spacing=2)
                t = Gtk.Label(xalign=0)
                t.set_markup(f"<b>{GLib.markup_escape_text(title)}</b>")
                t.set_ellipsize(Pango.EllipsizeMode.END)
                sub = Gtk.Label(label=f"{self._ago(mtime)} · {sess_id[:8]}",
                                xalign=0)
                sub.get_style_context().add_class("dim-label")
                vb.pack_start(t, False, False, 0)
                vb.pack_start(sub, False, False, 0)
                if last_q:
                    q = Gtk.Label(label="You: " + " ".join(last_q.split())[:160],
                                  xalign=0)
                    q.set_ellipsize(Pango.EllipsizeMode.END)
                    vb.pack_start(q, False, False, 0)
                if last_a:
                    # Claude's last reply, on hover: the list stays short
                    a = last_a if len(last_a) <= 400 else last_a[:400] + "…"
                    row.set_tooltip_text("Claude: " + a)
                row.add(vb)
                pick_list.add(row)
            pick_list.show_all()

        def on_pick(_lb, row):
            if getattr(row, "_sid", None):
                sid.set_text(row._sid)
                pick_pop.popdown()

        pick.connect("toggled", fill_picker)
        pick_list.connect("row-activated", on_pick)

        try_hint = Gtk.Label(xalign=0)
        try_hint.get_style_context().add_class("session-sub")
        try_hint.set_line_wrap(True)

        def cli_tries(tool):
            for e in self._load_ai_clis():
                if e["cli"] == tool:
                    return e.get("try") or []
            return list(DEFAULT_AI_TRY)

        newest_free = self._ai_newest_free_session

        def update_try_hint(*_a):
            on = resume_chk.get_active()  # continue now
            # show(), not show_all(): show_all() skips a no_show_all widget
            for w in (sid_lbl, sid_box, sid):
                w.set_visible(on)
            tool = (cli.get_active_text() or "").strip()
            pick.set_visible(on and self._ai_is_claude(tool))
            given = sid.get_text().strip() if on else ""
            if given:
                first = self._ai_tries_with_id(tool, [], given)[0]
                now = f"Now: {first} only"
                later = ("After restart: this session" if later_chk.get_active()
                         else "After restart: new session")
            elif on and self._ai_is_claude(tool):
                found = newest_free(tool, (path.get_text() or "").strip())
                if found:
                    now = (f"Now: the newest free session, “{found[1][:40]}” "
                           f"({self._ago(found[2])}, {found[0][:8]})")
                    later = ("After restart: this session"
                             if later_chk.get_active()
                             else "After restart: new session")
                else:
                    now = "Now: no session to resume here, so a new one"
                    later = ("After restart: continue" if later_chk.get_active()
                             else "After restart: new session")
            else:
                tries = cli_tries(tool)
                chain = (" → ".join(tries) + " → plain") if tries \
                    else "plain start only"
                now = f"Now: {chain}" if on else "Now: new session"
                later = ("After restart: continue" if later_chk.get_active()
                         else "After restart: new session")
            try_hint.set_text(f"{now}\n{later}")

        # the hint names the session it would resume: follow the folder,
        # once typing pauses (it reads session files)
        hint_wait = {"id": 0}

        def on_path_changed(*_a):
            if hint_wait["id"]:
                GLib.source_remove(hint_wait["id"])

            def later_hint():
                hint_wait["id"] = 0
                update_try_hint()
                return False
            hint_wait["id"] = GLib.timeout_add(400, later_hint)

        path.connect("changed", on_path_changed)

        cli.connect("changed", update_try_hint)
        resume_chk.connect("toggled", update_try_hint)
        later_chk.connect("toggled", update_try_hint)
        sid.connect("changed", update_try_hint)
        update_try_hint()

        tmux_chk = Gtk.CheckButton(
            label="Run inside tmux session (survives tabit restart)")
        tmux_chk.set_active(bool(self._load_settings().get("ai_use_tmux", True)))
        tmux_chk.set_tooltip_text(
            "The agent keeps running when tabit closes; reopening the tab "
            "reattaches instead of starting over.\n"
            "Default comes from Settings → +AI run in tmux; uncheck here "
            "for this session only.\n"
            "tabit sets status off / title passthrough / prefix C-a on that "
            "session so the AI status icons keep working.")
        bypass_chk = Gtk.CheckButton(
            label="Claude: bypass permissions (--dangerously-skip-permissions)")
        bypass_chk.set_active(
            bool(self._load_settings().get("ai_claude_bypass", False)))
        bypass_chk.set_tooltip_text(
            "Launch claude with --dangerously-skip-permissions so the tab "
            "starts in bypass (not auto). Uncheck here for this session.")

        def update_bypass_visible(*_a):
            tool = (cli.get_active_text() or "").strip()
            if self._ai_is_claude(tool):
                bypass_chk.set_no_show_all(False)
                bypass_chk.show()
            else:
                bypass_chk.set_no_show_all(True)
                bypass_chk.hide()
            for w in (acct_lbl, acct):
                w.set_visible(bool(accounts) and self._ai_is_claude(tool))

        cli.connect("changed", update_bypass_visible)

        grid.attach(Gtk.Label(label="CLI", xalign=0), 0, 0, 1, 1)
        grid.attach(cli_box, 1, 0, 1, 1)
        grid.attach(Gtk.Label(label="Path", xalign=0), 0, 1, 1, 1)
        grid.attach(path_box, 1, 1, 1, 1)
        # Agents left running in tmux — the only trace of them after a restart
        live_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4,
                           margin_top=8)

        def attach_session(name, cli_name, spath):
            inner = self._ai_argv(
                cli_name, spath, [],
                bypass=self._load_settings().get("ai_claude_bypass", False))
            argv = self._ai_tmux_argv(inner, name)
            self._add_session(
                cli_name, argv, ICON_AI_TMUX,
                sub=self._ai_sub(spath, cli_name),
                cwd=spath if spath and os.path.isdir(spath) else None)
            dialog.response(Gtk.ResponseType.CANCEL)

        def kill_session(name):
            if not self._confirm_kill(dialog, f"Kill AI session “{name}”?"):
                return
            try:
                subprocess.run(["tmux", *_tmux_sock(name), "kill-session",
                                "-t", _tmux_exact(name)],
                               capture_output=True, timeout=5)
            except (OSError, subprocess.SubprocessError):
                pass
            refresh_live()

        def refresh_live():
            self._clear_copied_flash()
            for c in live_box.get_children():
                live_box.remove(c)
            rows = self._ai_tmux_sessions()
            tabs = self._session_tab_map()
            head = Gtk.Label(
                label="Running AI sessions (tmux):" if rows
                else "No AI sessions running in tmux", xalign=0)
            head.get_style_context().add_class("session-sub")
            live_box.pack_start(head, False, False, 0)
            for name, cli_name, spath, attached in rows:
                r = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
                text = f"{cli_name} · {self._short_path(spath)}"
                lbl = Gtk.Label(label=text, xalign=0)
                lbl.set_hexpand(True)
                lbl.set_ellipsize(Pango.EllipsizeMode.MIDDLE)
                lbl.set_max_width_chars(26)
                lbl.set_tooltip_text(f"{name}\n{spath}")
                r.pack_start(lbl, True, True, 0)
                tag = self._session_open_tag("tmux", name, attached, tabs)
                if tag is not None:
                    r.pack_start(tag, False, False, 0)
                att = Gtk.Button(label="Attach")
                att.set_can_focus(False)
                att.set_focus_on_click(False)
                att.set_tooltip_text("Open this running agent in a new tab")
                att.connect("clicked",
                            lambda _b, n=name, c=cli_name, p=spath:
                            attach_session(n, c, p))
                copy = self._copy_name_button(name)
                kill = Gtk.Button.new_from_icon_name("user-trash-symbolic",
                                                     Gtk.IconSize.MENU)
                kill.set_relief(Gtk.ReliefStyle.NONE)
                kill.set_can_focus(False)
                kill.set_focus_on_click(False)
                kill.set_tooltip_text("Kill this session (the agent stops)")
                kill.connect("clicked", lambda _b, n=name: kill_session(n))
                r.pack_start(att, False, False, 0)
                r.pack_start(copy, False, False, 0)
                r.pack_start(kill, False, False, 0)
                live_box.pack_start(r, False, False, 0)
            live_box.show_all()

        refresh_live()

        grid.attach(resume_chk, 1, 2, 1, 1)
        grid.attach(sid_lbl, 0, 3, 1, 1)
        grid.attach(sid_box, 1, 3, 1, 1)
        grid.attach(later_chk, 1, 4, 1, 1)
        grid.attach(tmux_chk, 1, 5, 1, 1)
        grid.attach(bypass_chk, 1, 6, 1, 1)
        grid.attach(try_hint, 0, 7, 2, 1)
        grid.attach(Gtk.Separator(orientation=Gtk.Orientation.HORIZONTAL),
                    0, 8, 2, 1)
        grid.attach(live_box, 0, 9, 2, 1)
        grid.insert_row(1)                  # Account, under CLI
        grid.attach(acct_lbl, 0, 1, 1, 1)
        grid.attach(acct, 1, 1, 1, 1)
        dialog.get_content_area().add(grid)
        self._dialog_enter_is_ok(dialog)

        def _on_ai_response(dlg, resp):
            if resp == Gtk.ResponseType.OK:
                tool = (cli.get_active_text() or "").strip()
                cwd = (path.get_text() or "").strip() or GLib.get_home_dir()
                cwd = os.path.expanduser(cwd)
                # an account is its own claude: the path of its wrapper
                account = (acct.get_active_id() or None) if (
                    accounts and self._ai_is_claude(tool)) else None
                run = accounts.get(account, tool)
                if tool:
                    now = resume_chk.get_active()
                    # a Session ID only belongs to "continue now"; with none,
                    # claude continues the newest session no tab holds, and
                    # a folder with none starts a new one
                    resume_id = sid.get_text().strip() if now else ""
                    if now and not resume_id and self._ai_is_claude(tool):
                        found = newest_free(tool, cwd)
                        if found:
                            resume_id = found[0]
                        else:
                            now = False
                    elsewhere = (self._ai_session_open_elsewhere(resume_id)
                                 if resume_id and self._ai_is_claude(tool) else None)
                    if elsewhere:
                        warn = Gtk.MessageDialog(
                            transient_for=dlg, modal=True,
                            message_type=Gtk.MessageType.WARNING,
                            buttons=Gtk.ButtonsType.NONE,
                            text="This session is already open")
                        warn.format_secondary_text(
                            f"Claude runs it in {elsewhere.get('cwd', '?')} "
                            f"(process {elsewhere.get('pid', '?')}). Two "
                            "Claudes writing one session fork its history, "
                            "and a later resume can land on the older part. "
                            "Close the other one first.")
                        warn.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                                         "Open anyway", Gtk.ResponseType.OK)
                        warn.set_default_response(Gtk.ResponseType.CANCEL)
                        go = warn.run() == Gtk.ResponseType.OK
                        warn.destroy()
                        if not go:
                            return          # the +AI dialog stays open
                    launch, argv, icon = self._ai_launch_pair(
                        run, cwd, cli_tries(tool),
                        resume_id=resume_id or None,
                        bypass=bypass_chk.get_active()
                        and self._ai_is_claude(tool),
                        tmux=tmux_chk.get_active(),
                        continue_now=now,
                        resume_later=later_chk.get_active(),
                        new_sid=(str(uuid.uuid4())
                                 if self._ai_takes_new_id(run) else None))
                    title = f"{tool} · {account}" if account else tool
                    r = self._add_session(title, argv, icon,
                                          sub=self._ai_sub(cwd, run), cwd=cwd,
                                          launch_argv=launch)
                    if r is not None and later_chk.get_active():
                        # Look for its session even while the stored
                        # command is still a plain start.
                        r.ai_hunt = True
                        self._save_sessions_soon()  # _add_session saved before the flag
                    self._save_ai_last(tool, cwd,
                                       use_tmux=tmux_chk.get_active(),
                                       account=account)
            self._open_dialogs.discard(dlg)
            dlg.destroy()

        dialog.connect("response", _on_ai_response)
        dialog.show_all()
        update_bypass_visible()
        update_try_hint()   # the Session ID row follows Resume session

    # --- keyboard -----------------------------------------------------------

    @staticmethod
    def _parse_accel(accel):
        key, mods = Gtk.accelerator_parse(accel)
        if key == 0:
            return None
        return (key, Gdk.ModifierType(mods))

    @staticmethod
    def _accel_label(key, mods):
        # Human text like "Ctrl+Shift+T" (not GTK's <Primary><Shift>t).
        # Primary is GTK's portable name for Ctrl on Linux / Cmd on macOS.
        return Gtk.accelerator_get_label(key, mods) or "(none)"

    @classmethod
    def _accel_label_from_name(cls, accel):
        pair = cls._parse_accel(accel)
        return cls._accel_label(*pair) if pair else "(none)"

    @staticmethod
    def _norm_keyval(keyval):
        name = Gdk.keyval_name(keyval) or ""
        if name.startswith("KP_"):
            base = Gdk.keyval_from_name(name[3:])
            if base:
                keyval = base
        return Gdk.keyval_to_lower(keyval)

    @classmethod
    def _load_keys(cls):
        raw = dict(DEFAULT_KEYS)
        try:
            with open(KEYS_FILE) as f:
                data = json.load(f)
            if isinstance(data, dict):
                for k, v in data.items():
                    if k in DEFAULT_KEYS and isinstance(v, str):
                        raw[k] = v
        except (OSError, ValueError):
            pass
        parsed = {}
        for action, accel in raw.items():
            pair = cls._parse_accel(accel)
            if pair:
                parsed[action] = pair
            else:
                parsed[action] = cls._parse_accel(DEFAULT_KEYS[action])
        return parsed

    def _save_keys(self, accel_map):
        """accel_map: action -> accelerator string"""
        os.makedirs(CONFIG_DIR, exist_ok=True)
        with open(KEYS_FILE, "w") as f:
            json.dump(accel_map, f, indent=2)
        self._keys = {}
        for action, accel in accel_map.items():
            pair = self._parse_accel(accel)
            if pair:
                self._keys[action] = pair
        self._refresh_accel_labels()

    def _match_action(self, event):
        key = self._norm_keyval(event.keyval)
        mods = event.state & MOD_MASK
        for action, (want_key, want_mods) in self._keys.items():
            if key == self._norm_keyval(want_key) and mods == (want_mods & MOD_MASK):
                return action
        return None

    def _action_target_row(self):
        """Session that receives paste/find/etc. — focused pane when split."""
        if (self._split_on and self._focus_pane == "right"
                and self._right_row is not None
                and self._right_row.get_parent() is not None):
            return self._right_row
        # List selection may be the right-pinned tab; paste still goes to left
        left = getattr(self, "_left_row", None)
        if (self._split_on and left is not None
                and left.get_parent() is not None):
            return left
        return self.listbox.get_selected_row()

    def _adder_button_box(self, text, icon, action):
        """A sidebar button: an icon and a label that carries its key."""
        box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        box.pack_start(self._session_icon(icon), False, False, 0)
        label = Gtk.Label(label=text, xalign=0.0)
        box.pack_start(label, False, False, 0)
        self._accel_labels[action] = (label, text)
        return box

    def _refresh_accel_labels(self):
        """Mark the current key on each sidebar button, after an edit too.

        The key on its own, without the modifiers. Every one of these is a
        Ctrl+Shift chord, so spelling that out on all seven buttons costs
        five times the width and says nothing. This is a reminder of which
        letter, not a statement of the binding -- Shortcuts... has that.
        """
        for action, (label, text) in getattr(self, "_accel_labels",
                                             {}).items():
            pair = self._keys.get(action)
            key = ""
            if pair is not None:
                key = self._accel_label(pair[0], 0).replace("_", " ")
            label.set_text(_mnemonic_label(text, key))

    def _run_action(self, action, term=None):
        row = self._action_target_row()
        if action == "new_shell":
            self._on_add_shell(None)
        elif action == "new_serial":
            self._on_add_serial(None)
        elif action == "new_ai":
            self._on_add_ai(None)
        elif action == "new_note":
            self._on_add_note(None)
        elif action == "new_connect":
            # The button is only built when the tool is there, so the key
            # should not work when the button does not.
            if not HAS_SSH_TOOL:
                return False
            self._on_add_connect(None)
        elif action == "new_command":
            self._on_add_command(None)
        elif action == "new_tmux":
            self._on_add_tmux(None)
        elif action == "save_note":
            if row is not None and getattr(row, "kind", None) == "note":
                self._save_note(row)
            else:
                return False
        elif action == "note_b64_enc":
            if row is not None and getattr(row, "kind", None) == "note":
                self._note_b64_encode(row)
            else:
                return False
        elif action == "note_b64_dec":
            if row is not None and getattr(row, "kind", None) == "note":
                self._note_b64_decode(row)
            else:
                return False
        elif action == "note_json_fmt":
            if row is not None and getattr(row, "kind", None) == "note":
                self._note_json_format(row)
            else:
                return False
        elif action == "note_preview":
            return self._note_toggle_preview(row)
        elif action == "note_yaml_browser":
            return self._note_toggle_yaml_browser(row)
        elif action == "note_find":
            if row is not None and getattr(row, "kind", None) == "note":
                self._note_find_trigger(row)
            else:
                return False
        elif action == "term_find":
            if row is not None and getattr(row, "kind", None) == "term":
                self._term_find_trigger(row)
            else:
                return False
        elif action == "note_find_next":
            if (row is not None and getattr(row, "kind", None) == "note"
                    and getattr(row, "search_box", None)
                    and row.search_box.get_visible()):
                self._search_find(row, forward=True)
            elif (row is not None and getattr(row, "kind", None) == "term"
                    and getattr(row, "term_search_box", None)
                    and row.term_search_box.get_visible()):
                row._term_find_next()
            else:
                return False
        elif action == "note_find_prev":
            if (row is not None and getattr(row, "kind", None) == "note"
                    and getattr(row, "search_box", None)
                    and row.search_box.get_visible()):
                self._search_find(row, forward=False)
            elif (row is not None and getattr(row, "kind", None) == "term"
                    and getattr(row, "term_search_box", None)
                    and row.term_search_box.get_visible()):
                row._term_find_prev()
            else:
                return False
        elif action == "close_session":
            # Close the focused pane's session when split is active
            if (self._split_on and self._focus_pane == "right"
                    and self._right_row is not None):
                self._close_session(self._right_row)
            elif row is not None:
                self._close_session(row)
        elif action == "toggle_split":
            return self._toggle_split()
        elif action == "focus_other_pane":
            # With no split there is no other pane, so the same key falls
            # through to the last tab the user actually stayed on.
            return self._focus_other_pane() or self._jump_to_last_tab()
        elif action == "swap_panes":
            return self._swap_panes()
        elif action == "pin_right_pane":
            if row is not None and getattr(row, "kind", None) != "group_header":
                return self._pin_row_to_right(row)
            return False
        elif action == "rename_session":
            if row is not None and getattr(row, "kind", None) == "group_header":
                self._rename_group(row)
            else:
                self._rename_session()
        elif action == "group_session":
            if row is not None:
                self._cycle_group_color(row)
            else:
                return False
        elif action == "ungroup_session":
            if row is not None and getattr(row, "kind", None) != "group_header":
                self._set_group(row, None)
            else:
                return False
        elif action == "move_tab_up":
            self._move_session(-1)
        elif action == "move_tab_down":
            self._move_session(1)
        elif action in ("move_group_up", "move_group_down"):
            sel = self.listbox.get_selected_row()
            if sel is not None and getattr(sel, "group_color", None):
                self._move_group(sel.group_color,
                                 -1 if action == "move_group_up" else 1)
            else:
                return False
        elif action == "toggle_group_collapse":
            # header or any session tab that belongs to a group
            color = getattr(row, "group_color", None) if row is not None else None
            if not color:
                return False
            self._toggle_group_collapsed(color)
        elif action in ("prev_session", "next_session"):
            return self._navigate_session(
                -1 if action == "prev_session" else 1)
        elif action == "copy":
            if row is not None and getattr(row, "kind", None) == "note":
                row.view.emit("copy-clipboard")
            else:
                t = term or (row.term if row is not None else None)
                if t:
                    t.copy_clipboard_format(Vte.Format.TEXT)
        elif action == "paste":
            if row is not None and getattr(row, "kind", None) == "note":
                row.view.emit("paste-clipboard")
            else:
                t = term or (row.term if row is not None else None)
                if t:
                    t.paste_clipboard()
        else:
            return False
        return True

    def _on_editor_key(self, _view, event):
        return self._handle_shortcut(event)

    def _handle_shortcut(self, event, term=None):
        """Shared by window, terminal, and note editor."""
        if event.type != Gdk.EventType.KEY_PRESS:
            return False

        row = self.listbox.get_selected_row()
        if row is not None and getattr(row, "kind", None) == "group_header":
            key_name = (Gdk.keyval_name(event.keyval) or "").lower()
            if key_name in ("space", "return", "kp_enter") and not (event.state & (Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.MOD1_MASK)):
                self._toggle_group_collapsed(row.group_color)
                return True

        action = self._match_action(event)
        if not action:
            return False
        return self._run_action(action, term=term)

    def _on_window_key(self, _window, event):
        # When VTE has focus the term handler already runs; do not fire twice.
        if isinstance(self.get_focus(), Vte.Terminal):
            return False
        return self._handle_shortcut(event)

    def _on_term_key(self, term, event):
        return self._handle_shortcut(event, term=term)

    @staticmethod
    def _term_link_at_event(term, event):
        """Link under the pointer as (target, is_path).

        OSC 8 names its own target, so it is always a URI. A hyperlink whose
        text reads like help and whose target is a local file must not turn
        into a file open.
        """
        try:
            uri = term.hyperlink_check_event(event)
        except (AttributeError, TypeError):
            uri = None
        if uri:
            # OSC 8 states where the URI ends, so trailing punctuation in it
            # belongs to the URI — trimming would change what is opened.
            return uri, False
        try:
            text, tag = term.match_check_event(event)
        except (AttributeError, TypeError):
            text, tag = None, -1
        if not text:
            # A fold leaves the later rows of a long path unmatchable, so a
            # click on the filename at the end finds nothing at all.
            stitched = Tabit._path_near_pointer(term, event)
            return (stitched, True) if stitched else (None, False)
        if tag == getattr(term, "tabit_path_tag", -1):
            # Verbatim: a file may really end in a dot, and `..` is a real
            # directory. _open_path decides what a trailing period meant.
            return Tabit._rejoin_path_at(term, event, text), True
        return _strip_url_tail(text), False

    @staticmethod
    def _term_screen_text(term):
        """Everything on screen as one string, with a newline between rows.

        Two windows, because one anchor is not enough. get_text_range
        numbers rows from the start of the buffer, primary scrollback
        included, but the scrollbar reads 0 for as long as the alternate
        screen is up -- which is the whole time in a tmux tab, so the
        scrollbar alone reads the shell history from before tmux started.
        The cursor is the one row VTE reports in get_text_range's own
        numbering, and it is always on screen, so it anchors the second
        window. _term_get_all_text already anchors on the cursor for the
        same reason.

        Both windows are bounded by the screen height, so a deep history
        costs nothing. The seam between them is a blank line: _PATH_TAIL
        crosses exactly one newline, so nothing rejoins across it.
        """
        try:
            rows = term.get_row_count()
            cols = term.get_column_count()
            first = int(term.get_vadjustment().get_value())
            cursor = int(term.get_cursor_position()[1])
        except (AttributeError, TypeError, IndexError):
            return ""

        def window(lo, hi):
            # end_col is exclusive, so it is the column count, not the
            # last column. Off by one drops the last character of a row
            # the text fills, which is where a long path folds.
            return _vte_text_range(term, max(0, lo), 0, hi, cols) or ""

        text = window(first, first + rows - 1)
        if not first <= cursor <= first + rows - 1:
            text += "\n\n" + window(cursor - rows + 1, cursor + rows - 1)
        return text

    @staticmethod
    def _path_near_pointer(term, event):
        """A folded path that reaches the clicked row, or None.

        VTE matches one logical line at a time, so once an app has folded
        its own output the rows after the break carry no match at all, and
        no regex can reach them however it is written -- measured. Ask VTE
        for the match on the rows above instead: match_check takes screen
        coordinates, the one numbering that needs no anchor of ours.

        The rejoin has to reach this row to count, or a click on a blank
        line under a folded path would open it too.
        """
        try:
            height = term.get_char_height() or 1
            cols = term.get_column_count()
            style = term.get_style_context()
            pad = style.get_padding(style.get_state()).top
        except (AttributeError, TypeError):
            return None
        # Take the border off first: a click in the top pixel of a row would
        # otherwise read as the row above, which is a different line.
        row = int(max(0, event.y - pad) // height)
        want = getattr(term, "tabit_path_tag", -1)
        # Any column inside the path returns the same match, so probe a
        # stride rather than every column. The right margin can be blank
        # and the left is the app's own indent, so neither edge alone does.
        stride = max(1, cols // 12)
        # Every column inside one match returns the same text, so the
        # rejoin below would otherwise run a dozen times on it.
        tried = set()
        for up in range(1, PATH_REJOIN_LINES + 1):
            head = row - up
            if head < 0:
                break
            for col in range(cols - 1, 0, -stride):
                try:
                    got = term.match_check(col, head)
                except (AttributeError, TypeError):
                    return None
                text, tag = got if isinstance(got, tuple) else (got, -1)
                if not text or tag != want or (text, up) in tried:
                    continue
                tried.add((text, up))
                joined, lines = Tabit._rejoin_path_n(term, text)
                if lines < up:
                    continue
                found = Tabit._resolve_term_path(joined)
                if found is not None and os.path.isfile(found[0]):
                    return joined
        return None

    @staticmethod
    def _rejoin_path(term, raw):
        """A path an app broke over two lines, as one path again."""
        return Tabit._rejoin_path_n(term, raw)[0]

    @staticmethod
    def _rejoin_path_n(term, raw):
        """_rejoin_path, plus how many line breaks it crossed.

        A fold often lands on a slash, which leaves a real directory behind
        -- `.../scratchpad` of `.../scratchpad/fig3.png`. That resolves, so
        resolving is not enough to stop here; only a file is.
        """
        got = Tabit._resolve_term_path(raw)
        if got is not None and os.path.isfile(got[0]):
            return raw, 0
        # A fold that landed on a slash leaves a real directory behind, so
        # only a file is worth trading it for. A fold mid-name leaves
        # nothing, and then any real path is an improvement.
        want_file = got is not None

        def better(cand):
            found = Tabit._resolve_term_path(cand)
            if found is None:
                return False
            return os.path.isfile(found[0]) or not want_file

        return _rejoin_wrapped_n(
            Tabit._term_screen_text(term), raw, better)

    def _on_preview_policy(self, webview, decision, dtype):
        """A clicked link leaves the preview for the browser: the pane has no
        address bar or Back, so a page loaded in it could pass as tabit."""
        if dtype != WebKit2.PolicyDecisionType.NAVIGATION_ACTION:
            return False
        action = decision.get_navigation_action()
        uri = action.get_request().get_uri() or ""
        if action.get_navigation_type() != WebKit2.NavigationType.LINK_CLICKED:
            # a refresh tag or an iframe in the note must not load a site
            if uri.split(":", 1)[0].lower() in ("http", "https"):
                decision.ignore()
                return True
            return False
        here = (webview.get_uri() or "").partition("#")[0]
        if here and uri.partition("#")[0] == here:
            return False                    # an anchor in this note: scroll
        decision.ignore()
        self._open_uri(uri)
        return True

    @staticmethod
    def _open_uri(uri):
        """Hand a URI to the desktop's default handler.

        Deliberately without a launch context. Gtk.show_uri_on_window builds
        a GdkAppLaunchContext, which sets DESKTOP_STARTUP_ID; a browser with
        StartupNotify=true that is already running then passes the URL to its
        existing process and exits without mapping a window, so the startup
        sequence never completes and the desktop leaves a busy cursor over
        tabit until it times out.
        """
        try:
            Gio.AppInfo.launch_default_for_uri(uri, None)
        except GLib.Error:
            pass

    @staticmethod
    def _resolve_term_path(raw):
        """Terminal text -> (path, line), or None when no such file exists."""
        path, line = _split_path_line(raw)
        path = os.path.abspath(os.path.expanduser(path))
        if not os.path.exists(path):
            # A file may really end in a dot, so the exact string wins; this
            # only catches the period a sentence left on a path.
            trimmed = path.rstrip(TERM_URL_TRAILING)
            if trimmed == path or not os.path.exists(trimmed):
                return None
            path = trimmed
        return path, line

    @staticmethod
    def _is_browser_page(path):
        """Whether Ctrl+click would render this rather than edit it."""
        return os.path.isfile(path) and path.lower().endswith(RENDER_SUFFIXES)

    @staticmethod
    def _opens_full_width(path):
        """Whether the preview takes the whole tab rather than half of it.

        Anything opened to be read does: a page, a picture, and markdown,
        which is written as a document even though it is also text. The
        preview toggle still brings the source back where there is one.
        """
        return (Tabit._is_browser_page(path)
                or path.lower().endswith(MARKDOWN_SUFFIXES))

    @staticmethod
    def _has_source(path):
        """Whether a rendered file also has text worth showing beside it."""
        return path.lower().endswith(HTML_SUFFIXES)

    @staticmethod
    def _is_binary_render(path):
        """A rendered file with no text behind it: an image, or a PDF."""
        return (path.lower().endswith(RENDER_SUFFIXES)
                and not path.lower().endswith(HTML_SUFFIXES))

    def _open_path(self, raw, in_browser=False):
        """Open a path from terminal text. False when there is nothing there.

        A text file becomes a note tab, which is instant and stays inside
        tabit; anything else goes to the desktop's own handler. in_browser
        is the right-click escape hatch for handing a page to the browser.
        """
        got = self._resolve_term_path(raw)
        if got is None:
            return False
        path, line = got
        if in_browser:
            return self._open_in_browser(path)
        render = HAS_WEBKIT and self._is_browser_page(path)
        reading = render or (HAS_WEBKIT and
                             path.lower().endswith(MARKDOWN_SUFFIXES))
        if render or (os.path.isfile(path) and _is_text_file(path)
                      and not self._note_file_too_big(path)):
            row = self._add_note_session(path=path)
            if row is None:
                return True
            if reading:
                # It is meant to be read, so it opens read. The preview
                # toggle still swaps in the source where there is one.
                self._note_set_preview(row, True)
            if line and not render:
                row._goto_src = GLib.timeout_add(
                    80, self._note_goto_line, row, line)
            return True
        if os.path.isfile(path) and _is_text_file(path):
            # Text, but too big or too long-lined for the note editor.
            # Handing it to the desktop hands the same freeze to whatever
            # opens it, which is another GtkSourceView -- and that is what
            # happened: a 1.4MB single-line file locked up Text Editor.
            # The chooser already asks what to do with one of these.
            self._open_big_file(path)
            return True
        try:
            self._open_uri(GLib.filename_to_uri(path))
        except GLib.Error:
            return False
        return True

    @staticmethod
    def _open_in_browser(path):
        """Show a local page in the browser, not in the text/html handler.

        Another app can claim text/html — on this desktop Grok Bot does —
        and then the generic handler opens a local page somewhere the user
        never meant. The browser that handles http is what "open it" means.
        """
        try:
            uri = GLib.filename_to_uri(path)
        except GLib.Error:
            return False
        app = Gio.AppInfo.get_default_for_uri_scheme("http")
        if app is None:
            Tabit._open_uri(uri)
            return True
        try:
            app.launch_uris([uri], None)
        except GLib.Error:
            Tabit._open_uri(uri)
        return True

    @staticmethod
    def _note_goto_line(row, line):
        """Put the cursor on a 1-based line of a note that just opened."""
        row._goto_src = None
        buf = getattr(row, "buffer", None)
        view = getattr(row, "view", None)
        if buf is None or view is None:
            return False
        it = buf.get_iter_at_line(max(0, line - 1))
        buf.place_cursor(it)
        view.scroll_to_iter(it, 0.0, True, 0.0, 0.3)
        return False

    @staticmethod
    def _rejoin_path_at(term, event, raw):
        """Rejoin by text first, then by the rows under the pointer."""
        joined = Tabit._rejoin_path(term, raw)
        if joined != raw:
            return joined
        found = Tabit._resolve_term_path(joined)
        if found is not None and os.path.isfile(found[0]):
            return joined
        return Tabit._path_near_pointer(term, event) or joined

    def _on_term_button(self, term, event):
        """Ctrl+click opens a link; right-click is the terminal menu."""
        if event.type != Gdk.EventType.BUTTON_PRESS:
            return False
        if event.button == 1 and event.state & Gdk.ModifierType.CONTROL_MASK:
            # Plain click has to stay selection/focus, so links take Ctrl.
            target, is_path = self._term_link_at_event(term, event)
            if target:
                if is_path:
                    self._open_path(target)
                else:
                    self._open_uri(target)
                return True
            return False
        if event.button != 3:
            return False
        menu = Gtk.Menu()
        target, is_path = self._term_link_at_event(term, event)
        if target:
            open_it = Gtk.MenuItem(
                label="Open Path" if is_path else "Open Link")
            open_it.connect(
                "activate",
                lambda *_: (self._open_path(target) if is_path
                            else self._open_uri(target)))
            copy_it = Gtk.MenuItem(
                label="Copy Path" if is_path else "Copy Link")
            copy_it.connect("activate",
                            lambda *_: self._copy_to_clipboard(target))
            menu.append(open_it)
            found = self._resolve_term_path(target) if is_path else None
            if found is not None and self._is_browser_page(found[0]):
                web_it = Gtk.MenuItem(label="Open in Browser")
                web_it.connect(
                    "activate",
                    lambda *_: self._open_path(target, in_browser=True))
                menu.append(web_it)
            menu.append(copy_it)
            menu.append(Gtk.SeparatorMenuItem())
        copy = Gtk.MenuItem(label="Copy")
        copy.set_sensitive(term.get_has_selection())
        copy.connect("activate",
                     lambda *_: term.copy_clipboard_format(Vte.Format.TEXT))
        paste = Gtk.MenuItem(label="Paste")
        paste.connect("activate", lambda *_: term.paste_clipboard())
        select_all = Gtk.MenuItem(label="Select All")
        select_all.connect("activate", lambda *_: term.select_all())
        for item in (copy, paste, select_all):
            menu.append(item)
        menu.show_all()
        menu.popup_at_pointer(event)
        return True

    def _on_term_drag_data_received(self, widget, context, x, y, selection_data, info, time):
        uris = selection_data.get_uris()
        if uris:
            paths = []
            for uri in uris:
                path = GLib.filename_from_uri(uri)[0]
                paths.append(shlex.quote(path))
            text = " ".join(paths)
            widget.feed_child(text.encode("utf-8"))
            widget.grab_focus()
        context.finish(True, False, time)

    def _on_note_drag_data_received(self, widget, context, x, y, selection_data, info, time):
        uris = selection_data.get_uris()
        if uris:
            for uri in uris:
                path = GLib.filename_from_uri(uri)[0]
                if os.path.isfile(path):
                    self._add_note_session(path=path)
        context.finish(True, False, time)



    @staticmethod
    def _load_settings():
        data = dict(DEFAULT_SETTINGS)
        try:
            with open(SETTINGS_FILE) as f:
                raw = json.load(f)
            if isinstance(raw, dict):
                # a hand edit of the wrong type ("11" for a size) would
                # crash every start: such a value reads as the default
                # (true is an int to Python, NaN is a float: neither a size)
                num = (int, float)

                def fits(d, v):
                    if isinstance(d, bool) or not isinstance(d, num):
                        return isinstance(v, type(d))
                    # NaN fails both sides; a huge int never becomes float
                    return (isinstance(v, num) and not isinstance(v, bool)
                            and -1e9 < v < 1e9)
                data.update({k: v for k, v in raw.items()
                             if k not in DEFAULT_SETTINGS
                             or fits(DEFAULT_SETTINGS[k], v)})
            elif not _set_aside(SETTINGS_FILE):   # JSON, but not settings
                Tabit._settings_unreadable = True
        except ValueError:
            if not _set_aside(SETTINGS_FILE):
                Tabit._settings_unreadable = True
        except FileNotFoundError:
            pass
        except OSError as e:
            Tabit._settings_unreadable = True
            print(f"[tabit] cannot read {SETTINGS_FILE} ({e}); "
                  "settings will not be saved this run", file=sys.stderr)
        return data

    @staticmethod
    def _save_settings(data):
        cur = Tabit._load_settings()
        if getattr(Tabit, "_settings_unreadable", False):
            return                          # would write defaults over it
        cur.update(data)
        _write_json(SETTINGS_FILE, cur)

    def _apply_note_wrap_setting(self, wrap_on):
        mode = Gtk.WrapMode.WORD_CHAR if wrap_on else Gtk.WrapMode.NONE
        for row in self.listbox.get_children():
            if getattr(row, "kind", None) == "note" and row.view is not None:
                row.view.set_wrap_mode(mode)

    def _fetch_latest_release_info(self, cur_ver="v1.5.4", channel=None):
        if channel is None:
            try:
                channel = self._load_settings().get("update_channel")
            except Exception:
                channel = "stable"
        ch = _normalize_update_channel(channel)
        # 100: the python channel's v2 releases sit behind many v3 ones
        url = "https://api.github.com/repos/ChrisLi826/tabit/releases?per_page=100"
        req = urllib.request.Request(url, headers={"User-Agent": "tabit-app"})
        with urllib.request.urlopen(req, timeout=8) as resp:
            if resp.status == 200:
                raw_releases = json.loads(resp.read().decode("utf-8"))
                releases = _select_channel_releases(raw_releases, ch)
                if not releases:
                    self._last_release_meta = {"tag": "", "channel": ch, "asset_url": "", "prerelease": False}
                    return "", "", "", ""
                top = releases[0]
                latest_tag = top.get("tag_name", "")
                cur_v_parsed = _parse_release_version(cur_ver)
                latest_v_parsed = _parse_release_version(latest_tag)
                combined_notes = []
                if latest_v_parsed > cur_v_parsed:
                    for rel in releases:
                        tag = rel.get("tag_name", "")
                        body = (rel.get("body") or "").strip()
                        rel_label = _release_display_name(tag, rel.get("name", ""))
                        rel_v_parsed = _parse_release_version(tag)
                        if rel_v_parsed > cur_v_parsed:
                            header = f"========================================\n📦 Release {rel_label}\n========================================"
                            combined_notes.append(f"{header}\n\n{body}")
                        elif rel_v_parsed == cur_v_parsed and not combined_notes:
                            header = f"========================================\n📦 Release {rel_label} (Current)\n========================================"
                            combined_notes.append(f"{header}\n\n{body}")
                            break
                else:
                    body = (top.get("body") or "").strip()
                    rel_label = _release_display_name(latest_tag, top.get("name", ""))
                    marker = "Current" if latest_v_parsed == cur_v_parsed else ch.title()
                    header = f"========================================\n📦 Release {rel_label} ({marker})\n========================================"
                    combined_notes.append(f"{header}\n\n{body}" if body else header)

                final_body = "\n\n\n".join(combined_notes) if combined_notes else (top.get("body", "") or "")
                latest_name = top.get("name", "") or latest_tag
                self._last_release_meta = {
                    "tag": latest_tag,
                    "channel": ch,
                    "asset_url": _pick_release_asset(top),
                    "prerelease": bool(top.get("prerelease")),
                }
                return latest_tag, final_body, top.get("html_url", ""), latest_name
        return "", "", "", ""

    def _trigger_update_check(self, manual=True, status_label=None, notes_btn=None, parent_dialog=None, channel=None):
        if status_label:
            status_label.set_markup("<span color='#7dcfff'>Checking for updates...</span>")
        if notes_btn:
            notes_btn.set_visible(False)

        def thread_fn():
            try:
                ch = _normalize_update_channel(
                    channel if channel is not None else self._load_settings().get("update_channel"))
                cur_ver = _get_current_version()
                cur_label = _get_version_display()
                try:
                    latest_tag, body, html_url, latest_name = self._fetch_latest_release_info(cur_ver, channel=ch)
                except TypeError:
                    latest_tag, body, html_url, latest_name = self._fetch_latest_release_info(cur_ver)
                latest_label = _release_display_name(latest_tag, latest_name)
                meta = getattr(self, "_last_release_meta", None)
                asset_url = meta.get("asset_url", "") if isinstance(meta, dict) and meta.get("tag") == latest_tag else ""
                cur_v = _parse_release_version(cur_ver)
                lat_v = _parse_release_version(latest_tag) if latest_tag else cur_v
                is_newer = bool(latest_tag) and lat_v > cur_v
                is_downgrade = bool(latest_tag) and lat_v < cur_v
                allow_pull = (ch == "stable" and not is_downgrade and not asset_url)

                def on_done():
                    if status_label:
                        if is_newer:
                            status_label.set_markup(
                                f"<span color='#ff9e64'>New {ch.title()} version <b>{GLib.markup_escape_text(latest_label)}</b> available!</span>")
                        elif is_downgrade:
                            status_label.set_markup(
                                f"<span color='#ff9e64'>{ch.title()} version <b>{GLib.markup_escape_text(latest_label)}</b> available (switch/downgrade).</span>")
                        elif latest_tag:
                            status_label.set_markup(
                                f"<span color='#9ece6a'>✓ You are using the latest {ch.title()} version.</span>")
                        else:
                            status_label.set_text(f"No {ch.title()} release found.")

                    if notes_btn and body:
                        notes_btn.set_visible(True)
                        notes_btn.set_tooltip_text(f"View release notes for {latest_label or cur_label}")
                        if hasattr(notes_btn, "_notes_handler_id"):
                            notes_btn.disconnect(notes_btn._notes_handler_id)
                        notes_btn._notes_handler_id = notes_btn.connect(
                            "clicked", lambda _b, t=latest_label or cur_label, b=body: self._show_release_notes_dialog(t, b, parent=parent_dialog))

                    if is_newer:
                        self._show_update_dialog(
                            latest_tag, body, parent=parent_dialog, new_label=latest_label,
                            channel=ch, is_downgrade=False, asset_url=asset_url, allow_pull=allow_pull)
                    elif manual and is_downgrade:
                        self._show_update_dialog(
                            latest_tag, body, parent=parent_dialog, new_label=latest_label,
                            channel=ch, is_downgrade=True, asset_url=asset_url, allow_pull=allow_pull)
                    elif manual and not is_newer and not is_downgrade and latest_tag:
                        self._note_msg(
                            Gtk.MessageType.INFO,
                            "Already Up to Date",
                            f"You are currently using {cur_label}, which matches the latest {ch.title()} release.",
                            parent=parent_dialog)

                GLib.idle_add(on_done)
            except Exception as e:
                # Bind the text now: Python clears `e` when the except block
                # ends, and this callback runs later on the GTK thread.
                err = str(e)

                def on_err():
                    if status_label:
                        status_label.set_text("Check failed (network error).")
                    if manual:
                        self._note_msg(Gtk.MessageType.ERROR, "Update Check Failed",
                                       err, parent=parent_dialog)
                GLib.idle_add(on_err)

        threading.Thread(target=thread_fn, daemon=True).start()

    def _show_release_notes_dialog(self, title, notes_body, parent=None):
        win = parent or self
        dialog = Gtk.Dialog(title=f"Release Notes — {title}", transient_for=win,
                            modal=bool(parent))
        self._open_dialogs.add(dialog)
        dialog.set_default_size(620, 440)
        dialog.add_button("Close", Gtk.ResponseType.CLOSE)
        box = dialog.get_content_area()
        box.set_spacing(10)
        for side in ("top", "bottom", "start", "end"):
            getattr(box, f"set_margin_{side}")(14)

        head = Gtk.Label(xalign=0)
        head.set_markup(f"<big><b>Release Notes for {GLib.markup_escape_text(title)}</b></big>")
        box.pack_start(head, False, False, 0)

        frame = Gtk.Frame()
        sc = Gtk.ScrolledWindow()
        sc.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        sc.set_min_content_height(320)
        sc.set_min_content_width(580)

        lbl = Gtk.Label(label=notes_body or "No release notes provided.", xalign=0, yalign=0, selectable=True)
        lbl.set_line_wrap(True)
        lbl.set_margin_top(10)
        lbl.set_margin_bottom(10)
        lbl.set_margin_start(12)
        lbl.set_margin_end(12)
        sc.add(lbl)
        frame.add(sc)
        box.pack_start(frame, True, True, 0)

        def _on_rel_notes_resp(dlg, _r):
            self._open_dialogs.discard(dlg)
            dlg.destroy()
        dialog.connect("response", _on_rel_notes_resp)
        dialog.show_all()

    def _show_update_dialog(self, new_ver, notes_body, parent=None, new_label=None,
                            channel="stable", is_downgrade=False, asset_url="", allow_pull=True):
        win = parent or self
        ch = _normalize_update_channel(channel)
        new_disp = new_label or new_ver
        cur_disp = _get_version_display()
        title_prefix = "Switch Version" if is_downgrade else "Update Available"
        btn_label = "🔄 Switch Now" if is_downgrade else "🚀 Update Now"
        dialog = Gtk.Dialog(title=f"{title_prefix} — {new_disp}", transient_for=win,
                            modal=bool(parent))
        self._open_dialogs.add(dialog)
        dialog.set_default_size(620, 450)
        dialog.add_buttons("Later", Gtk.ResponseType.CANCEL, btn_label, Gtk.ResponseType.OK)
        dialog.set_default_response(Gtk.ResponseType.OK)
        box = dialog.get_content_area()
        box.set_spacing(10)
        for side in ("top", "bottom", "start", "end"):
            getattr(box, f"set_margin_{side}")(14)

        head = Gtk.Label(xalign=0)
        if is_downgrade:
            head.set_markup(
                f"<big><b>Switch tabit to the {ch.title()} channel?</b></big>\n"
                f"Target version: <b>{GLib.markup_escape_text(new_disp)}</b> "
                f"(Current: {GLib.markup_escape_text(cur_disp)})")
        else:
            head.set_markup(
                f"<big><b>A new {ch.title()} version of tabit is available!</b></big>\n"
                f"New version: <b>{GLib.markup_escape_text(new_disp)}</b> "
                f"(Current: {GLib.markup_escape_text(cur_disp)})")
        box.pack_start(head, False, False, 0)

        if notes_body:
            frame = Gtk.Frame(label="Release Notes")
            sc = Gtk.ScrolledWindow()
            sc.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
            sc.set_min_content_height(260)
            sc.set_min_content_width(580)
            lbl = Gtk.Label(label=notes_body, xalign=0, yalign=0, selectable=True)
            lbl.set_line_wrap(True)
            lbl.set_margin_top(10)
            lbl.set_margin_bottom(10)
            lbl.set_margin_start(12)
            lbl.set_margin_end(12)
            sc.add(lbl)
            frame.add(sc)
            box.pack_start(frame, True, True, 0)

        def _on_update_resp(dlg, res):
            self._open_dialogs.discard(dlg)
            dlg.destroy()
            if res == Gtk.ResponseType.OK:
                self._perform_update(
                    parent=parent, target_ver=new_ver, channel=ch,
                    asset_url=asset_url, allow_pull=allow_pull)
        dialog.connect("response", _on_update_resp)
        dialog.show_all()

    @staticmethod
    def _sudo_askpass_path(tabit_dir=None):
        """Locate an executable SUDO_ASKPASS helper (GUI password dialog).

        Prefer the native Rust `sudo_askpass` binary when installed, falling
        back to `sudo_askpass.py` (chmod +x or via a small python3 wrapper).
        """
        here = os.path.dirname(os.path.abspath(__file__))
        native_candidates = []
        if tabit_dir:
            native_candidates.append(os.path.join(tabit_dir, "sudo_askpass"))
        native_candidates.extend([
            os.path.expanduser("~/.local/share/tabit/sudo_askpass"),
            os.path.join(here, "sudo_askpass"),
            os.path.join(here, "rust", "target", "release", "sudo_askpass"),
        ])
        for npath in native_candidates:
            if npath and os.path.isfile(npath) and os.access(npath, os.X_OK):
                return npath

        candidates = []
        if tabit_dir:
            candidates.append(os.path.join(tabit_dir, "sudo_askpass.py"))
        candidates.extend([
            os.path.expanduser("~/.local/share/tabit/sudo_askpass.py"),
            os.path.join(here, "sudo_askpass.py"),
            os.path.expanduser("~/tabit/sudo_askpass.py"),
        ])
        py = None
        for path in candidates:
            if path and os.path.isfile(path):
                py = path
                break
        if not py:
            return None
        try:
            os.chmod(py, 0o755)
        except OSError:
            pass
        if os.access(py, os.X_OK):
            return py
        # Not executable (noexec mount, etc.) — shell wrapper via python3
        wrap = os.path.join(
            GLib.get_user_cache_dir() if hasattr(GLib, "get_user_cache_dir")
            else os.path.expanduser("~/.cache"),
            "tabit-sudo-askpass",
        )
        try:
            os.makedirs(os.path.dirname(wrap), exist_ok=True)
            with open(wrap, "w") as f:
                f.write(
                    "#!/bin/sh\n"
                    f'exec {shlex.quote(sys.executable)} {shlex.quote(py)} "$@"\n'
                )
            os.chmod(wrap, 0o755)
            if os.access(wrap, os.X_OK):
                return wrap
        except OSError:
            pass
        return None

    @staticmethod
    def _fetch_release_source(tag, log_fn=None, asset_url=""):
        """Download a GitHub release tarball (or prebuilt asset) and return its root dir.

        Used when there is no local git checkout, switching channels, or when a
        release ships a prebuilt archive (install.sh + tabit binary / tabit.py).
        """
        def _log(msg):
            if log_fn:
                log_fn(msg)

        tag = (tag or "").strip()
        asset_url = str(asset_url or "").strip()
        if not tag and not asset_url:
            raise RuntimeError("No release tag to download")

        cache_root = os.path.join(
            GLib.get_user_cache_dir() if hasattr(GLib, "get_user_cache_dir")
            else os.path.expanduser("~/.cache"),
            "tabit-update",
        )
        if os.path.isdir(cache_root):
            shutil.rmtree(cache_root)
        os.makedirs(cache_root, exist_ok=True)

        if asset_url and asset_url.startswith(_TRUSTED_RELEASE_PREFIX):
            url = asset_url
        else:
            url = f"https://github.com/ChrisLi826/tabit/archive/refs/tags/{tag}.tar.gz"
        tarball = os.path.join(cache_root, f"{tag or 'release'}.tar.gz")
        _log(f">>> download {url}")
        req = urllib.request.Request(url, headers={"User-Agent": "tabit-app"})
        with urllib.request.urlopen(req, timeout=120) as resp:
            with open(tarball, "wb") as out:
                shutil.copyfileobj(resp, out)
        _log(f">>> extract {tarball}")
        with tarfile.open(tarball, "r:gz") as tar:
            # Python 3.12+: avoid path-traversal from crafted archives
            if hasattr(tarfile, "data_filter"):
                tar.extractall(cache_root, filter="data")
            else:
                tar.extractall(cache_root)

        for root, _dirs, files in os.walk(cache_root):
            if "install.sh" in files and ("tabit.py" in files or "tabit" in files):
                try:
                    os.chmod(os.path.join(root, "install.sh"), 0o755)
                except OSError:
                    pass
                _log(f">>> source ready at {root}")
                return root
        raise RuntimeError(
            f"Downloaded {tag or url} but could not find install.sh in the archive")

    def _update_install(self, target_ver, log, step=None, installing=None,
                        askpass=True, channel="stable", asset_url="", allow_pull=None):
        """Get the new source and run its install.sh; raise on failure.

        log(msg) gets every line, step(text, short) the download stage and
        installing() the install stage. askpass=False (from the phone): no
        password window on a desk nobody is at; the caller has checked that
        sudo needs none.
        """
        ch = _normalize_update_channel(channel)
        if allow_pull is None:
            allow_pull = (ch == "stable" and not asset_url)
        # Step 1: the checkout, or the release tarball when there is
        # none (~/.local/bin install), work in progress, or channel/asset switch
        tabit_dir = _update_source_dir(
            _get_tabit_repo_dir(), target_ver or "", log,
            step or (lambda _t, _s: None),
            lambda ver, lg: self._fetch_release_source(ver, lg, asset_url=asset_url),
            allow_pull=bool(allow_pull))

        # Step 2: install.sh (sudo via GUI askpass when needed)
        if installing:
            installing()
        log("\n>>> ./install.sh")
        env = os.environ.copy()
        env["DEBIAN_FRONTEND"] = "noninteractive"
        if askpass:
            log("    (if apt needs root, a password window will open)")
            helper = self._sudo_askpass_path(tabit_dir)
            if helper:
                env["SUDO_ASKPASS"] = helper
                # Some sudo builds also honor this for -A
                env["SUDO_ASKPASS_REQUIRE"] = "force"
                log(f"    SUDO_ASKPASS={helper}")
            else:
                log("    [warn] sudo_askpass.py not found; "
                    "sudo may fail without a TTY")
        else:
            env.pop("SUDO_ASKPASS", None)

        p2 = subprocess.Popen(
            ["./install.sh"],
            cwd=tabit_dir,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            env=env,
            # Leave stdin closed so sudo cannot hang on a dead TTY;
            # password comes only via SUDO_ASKPASS.
            stdin=subprocess.DEVNULL,
        )
        for line in p2.stdout:
            line_str = line.strip()
            if line_str:
                log(line_str)
        p2.wait()
        if p2.returncode != 0:
            raise RuntimeError(
                "install.sh failed with exit code "
                + str(p2.returncode)
                + " (password cancelled or apt error?)")

    def _restart_self(self):
        """Close the way the window does (ask about unsaved notes, save
        sessions, stop Remote/Cloud), then start tabit again. Returns only
        when it did not restart."""
        if self._on_delete_event():
            return False                    # a note's save question said Cancel
        try:
            os.execv(sys.executable, [sys.executable] + sys.argv)
        except OSError as e:
            # still running: undo the half quit, or a closed tab
            # keeps its tmux session and Remote stays off
            self._shutting_down = False
            self._remote_sync()
            self._note_msg(Gtk.MessageType.ERROR,
                           "Could not restart tabit", str(e))
        return False

    def _perform_update(self, parent=None, target_ver=None,
                        channel="stable", asset_url="", allow_pull=None):

        win = parent or self
        dialog = Gtk.Dialog(title="Updating tabit...", transient_for=win,
                            modal=bool(parent))
        dialog.set_default_size(540, 340)
        self._open_dialogs.add(dialog)

        box = dialog.get_content_area()
        box.set_spacing(10)
        for side in ("top", "bottom", "start", "end"):
            getattr(box, f"set_margin_{side}")(14)

        head = Gtk.Label(xalign=0)
        head.set_markup("<big><b>Updating tabit...</b></big>")
        box.pack_start(head, False, False, 0)

        status_lbl = Gtk.Label(label="Initializing update...", xalign=0)
        status_lbl.set_line_wrap(True)
        status_lbl.set_line_wrap_mode(Pango.WrapMode.WORD_CHAR)
        box.pack_start(status_lbl, False, False, 0)

        progress = Gtk.ProgressBar()
        progress.set_fraction(0.1)
        progress.set_show_text(True)
        progress.set_text("10% - Initializing")
        box.pack_start(progress, False, False, 0)

        # Log Terminal View
        log_frame = Gtk.Frame(label="Output Log")
        sc = Gtk.ScrolledWindow()
        sc.set_policy(Gtk.PolicyType.AUTOMATIC, Gtk.PolicyType.AUTOMATIC)
        sc.set_min_content_height(150)

        text_view = Gtk.TextView()
        text_view.set_editable(False)
        text_view.set_cursor_visible(False)
        text_view.set_monospace(True)
        text_view.set_wrap_mode(Gtk.WrapMode.WORD_CHAR)
        buf = text_view.get_buffer()

        sc.add(text_view)
        log_frame.add(sc)
        box.pack_start(log_frame, True, True, 0)

        restart_btn = Gtk.Button(label="🚀 Restart tabit Now")
        restart_btn.get_style_context().add_class("suggested-action")
        restart_btn.set_no_show_all(True)
        restart_btn.hide()

        close_btn = Gtk.Button(label="Close")
        close_btn.set_sensitive(False)

        dialog.add_action_widget(restart_btn, Gtk.ResponseType.OK)
        dialog.add_action_widget(close_btn, Gtk.ResponseType.CLOSE)

        def append_log(msg):
            end_iter = buf.get_end_iter()
            buf.insert(end_iter, msg + "\n")
            mark = buf.create_mark(None, buf.get_end_iter(), False)
            text_view.scroll_to_mark(mark, 0.0, True, 0.0, 1.0)

        def do_bg_update():
            try:
                def step(text, short):
                    GLib.idle_add(lambda: status_lbl.set_markup(
                        "<b>Step 1/2:</b> " + GLib.markup_escape_text(text)))
                    GLib.idle_add(lambda: progress.set_fraction(0.35))
                    GLib.idle_add(lambda: progress.set_text("35% - " + short))

                def installing():
                    GLib.idle_add(lambda: status_lbl.set_markup(
                        "<b>Step 2/2:</b> Installing… "
                        "(a password dialog may appear for apt)"))
                    GLib.idle_add(lambda: progress.set_fraction(0.75))
                    GLib.idle_add(lambda: progress.set_text("75% - ./install.sh"))

                self._update_install(
                    target_ver, lambda m: GLib.idle_add(append_log, m),
                    step=step, installing=installing,
                    channel=channel, asset_url=asset_url, allow_pull=allow_pull)

                def on_success():
                    status_lbl.set_markup(
                        "<span color='#9ece6a'><b>✓ Update Completed Successfully!</b></span>")
                    progress.set_fraction(1.0)
                    progress.set_text("100% - Done")
                    append_log(
                        "\n>>> Success! tabit has been updated "
                        "to the latest version.")
                    close_btn.set_sensitive(True)
                    restart_btn.show()

                GLib.idle_add(on_success)
            except Exception as ex:
                # Same reason as on_err above: `ex` is gone by the time this
                # runs, so keep the message, not the exception object.
                err = str(ex)

                def on_fail():
                    status_lbl.set_markup(
                        f"<span color='#f7768e'><b>❌ Update Failed:</b> "
                        f"{GLib.markup_escape_text(err)}</span>")
                    append_log(f"\n[ERROR] {err}")
                    close_btn.set_sensitive(True)
                    restart_btn.hide()

                GLib.idle_add(on_fail)

        def _on_update_progress_resp(dlg, resp):
            self._open_dialogs.discard(dlg)
            dlg.destroy()
            if resp == Gtk.ResponseType.OK:
                self._restart_self()

        dialog.connect("response", _on_update_progress_resp)
        dialog.show_all()
        threading.Thread(target=do_bg_update, daemon=True).start()

    def _check_weekly_auto_update(self):
        s = self._load_settings()
        last_check = s.get("last_update_check_time", 0)
        now = time.time()
        # 604800 seconds = 7 days
        if now - last_check >= 604800:
            self._save_settings({"last_update_check_time": now})
            self._trigger_update_check(manual=False)

    def _on_edit_settings(self, _btn):
        if self._raise_open_dialog("settings"):
            return
        s = self._load_settings()
        dialog = Gtk.Dialog(title="Settings", transient_for=self, modal=True)
        self._register_dialog("settings", dialog)
        dialog.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                           "Save", Gtk.ResponseType.OK)
        dialog.set_default_response(Gtk.ResponseType.OK)
        box = dialog.get_content_area()
        box.set_spacing(8)
        box.set_margin_top(4)
        box.set_margin_bottom(12)
        box.set_margin_start(12)
        box.set_margin_end(12)

        # 獲取系統等寬字型
        context = self.get_pango_context()
        mono_fonts = []
        try:
            for f in context.list_families():
                if f.is_monospace():
                    mono_fonts.append(f.get_name())
        except Exception:
            pass
        if not mono_fonts:
            mono_fonts = ["Monospace", "Courier New", "DejaVu Sans Mono", "Liberation Mono"]
        mono_fonts.sort()

        # 預覽 Demo Entry 與 Frame (使用 Entry 確保與 Note 編輯器字型比例 100% 一致)
        demo_frame = Gtk.Frame(label="Font Preview")
        demo_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4, margin=8)
        demo_entry = Gtk.Entry(text="Tabit Font Preview — The quick brown fox jumps over 1234567890")
        demo_entry.set_editable(False)
        demo_entry.set_can_focus(False)
        demo_box.pack_start(demo_entry, True, True, 0)
        demo_frame.add(demo_box)

        # 更新預覽函數
        def update_preview(*_a):
            t_font = (term_font_combo.get_active_text() or term_font_combo.get_child().get_text() or "").strip() or "Monospace"
            t_sz = term_size_spin.get_value()
            font_desc = Pango.FontDescription.from_string(f"{t_font} {t_sz}")
            demo_entry.override_font(font_desc)

        # 客製化 [- 12 +] 微調按鈕
        def make_custom_spin(initial_val, min_val, max_val):
            sbox = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=0)
            sbox.get_style_context().add_class("linked")
            dec_btn = Gtk.Button(label="−")
            entry = Gtk.Entry(text=str(initial_val), width_chars=4, xalign=0.5)
            inc_btn = Gtk.Button(label="+")
            
            def get_value():
                try:
                    v = int(entry.get_text() or initial_val)
                except ValueError:
                    v = initial_val
                return max(min_val, min(max_val, v))

            def on_changed(w):
                # Drop non-digits only. Clamping the range on every keystroke
                # made the field unusable: with a 100-200 range the first
                # digit typed is always below min, so it was rewritten to
                # "100", and the next keystroke landed above max -- whatever
                # you typed ended up as "200".
                text = w.get_text().strip()
                clean = "".join(c for c in text if c.isdigit())
                if clean != text:
                    w.set_text(clean)
                update_preview()

            def commit(*_a):
                # Settle the range once, when the user leaves the field.
                entry.set_text(str(get_value()))
                update_preview()

            entry.connect("changed", on_changed)
            entry.connect("activate", commit)
            entry.connect("focus-out-event", lambda *_a: (commit(), False)[1])

            def adjust(delta):
                entry.set_text(str(max(min_val,
                                       min(max_val, get_value() + delta))))
                update_preview()

            dec_btn.connect("clicked", lambda _: adjust(-1))
            inc_btn.connect("clicked", lambda _: adjust(1))
            sbox.pack_start(dec_btn, False, False, 0)
            sbox.pack_start(entry, False, False, 0)
            sbox.pack_start(inc_btn, False, False, 0)
            sbox.entry = entry
            sbox.get_value = get_value
            return sbox

        orig_theme = s.get("theme", "tokyo-night")
        orig_font = s.get("term_font", "Monospace")
        orig_sz = s.get("term_font_size", 12)

        theme_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        theme_lbl = Gtk.Label(label="Color theme template:", xalign=0)
        theme_combo = Gtk.ComboBoxText()
        theme_keys = list(COLOR_SCHEMES.keys())
        cur_theme = orig_theme
        active_idx = 0
        for idx, k in enumerate(theme_keys):
            theme_combo.append(k, COLOR_SCHEMES[k]["name"])
            if k == cur_theme:
                active_idx = idx
        theme_combo.set_active(active_idx)
        
        preview_theme_btn = Gtk.Button(label="🎨 Preview Theme")
        preview_theme_btn.set_tooltip_text("Temporarily apply theme to terminals, notes, and UI for preview. Click Save to keep changes.")
        
        def on_preview_theme(_b):
            sel_theme = theme_keys[theme_combo.get_active()]
            t_font = (term_font_combo.get_active_text() or term_font_combo.get_child().get_text() or "").strip() or "Monospace"
            t_sz = term_size_spin.get_value()
            self._apply_theme(sel_theme)
            self._apply_editor_font(t_font, t_sz)

        preview_theme_btn.connect("clicked", on_preview_theme)

        theme_box.pack_start(theme_lbl, False, False, 0)
        theme_box.pack_start(theme_combo, True, True, 0)
        theme_box.pack_start(preview_theme_btn, False, False, 0)

        ui_font_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        ui_font_lbl = Gtk.Label(label="UI font size (pt):", xalign=0)
        ui_font_spin = make_custom_spin(s.get("ui_font_size", 10), 6, 24)
        ui_font_box.pack_start(ui_font_lbl, False, False, 0)
        ui_font_box.pack_start(ui_font_spin, False, False, 0)

        term_font_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        term_font_lbl = Gtk.Label(label="Terminal font family:", xalign=0)
        term_font_combo = Gtk.ComboBoxText.new_with_entry()
        cur_font = s.get("term_font", "Monospace")
        active_font_idx = -1
        for idx, name in enumerate(mono_fonts):
            term_font_combo.append_text(name)
            if name == cur_font:
                active_font_idx = idx
        if active_font_idx != -1:
            term_font_combo.set_active(active_font_idx)
        else:
            term_font_combo.get_child().set_text(cur_font)
        term_font_combo.connect("changed", update_preview)
        term_font_box.pack_start(term_font_lbl, False, False, 0)
        term_font_box.pack_start(term_font_combo, True, True, 0)

        term_size_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        term_size_lbl = Gtk.Label(label="Terminal font size (pt):", xalign=0)
        term_size_spin = make_custom_spin(s.get("term_font_size", 12), 6, 28)
        term_size_box.pack_start(term_size_lbl, False, False, 0)
        term_size_box.pack_start(term_size_spin, False, False, 0)

        term_spacing_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        term_spacing_lbl = Gtk.Label(label="Terminal line spacing (%):", xalign=0)
        try:
            cur_line_spacing = float(s.get("term_line_spacing", 1.20))
        except (TypeError, ValueError):
            cur_line_spacing = 1.20
        cur_line_spacing = max(1.0, min(2.0, cur_line_spacing))
        term_spacing_spin = make_custom_spin(
            int(round(cur_line_spacing * 100)), 100, 200)
        term_spacing_spin.set_tooltip_text(
            "100% is VTE's compact default; 120% adds 20% more vertical "
            "space without changing the font size.")
        term_spacing_box.pack_start(term_spacing_lbl, False, False, 0)
        term_spacing_box.pack_start(term_spacing_spin, False, False, 0)

        wrap = Gtk.CheckButton(label="Word wrap notes (recommended)")
        wrap.set_active(bool(s.get("note_wrap", True)))
        wrap.set_tooltip_text(
            "When off, very long lines may lag. Default is on.")

        inherit = Gtk.CheckButton(
            label="New terminal / AI opens in the current tab's path")
        inherit.set_active(bool(s.get("shell_inherit_cwd", False)))
        inherit.set_tooltip_text(
            "+ Terminal (Ctrl+Shift+T) and + AI start in the focused "
            "tab's working directory instead of home. Default is off.")

        side_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        side_lbl = Gtk.Label(label="Tab list position:", xalign=0)
        side_combo = Gtk.ComboBoxText()
        # id, label
        side_opts = [
            ("left", "Left"),
            ("right", "Right"),
            ("center", "Center (when split)"),
        ]
        cur_side = s.get("sidebar_position", "left") or "left"
        if cur_side not in ("left", "right", "center"):
            cur_side = "left"
        side_active = 0
        for i, (sid, lab) in enumerate(side_opts):
            side_combo.append(sid, lab)
            if sid == cur_side:
                side_active = i
        side_combo.set_active(side_active)
        side_combo.set_tooltip_text(
            "Where the session list sits.\n"
            "• Left / Right: always available\n"
            "• Center: between the two content panes when split is on "
            "(falls back to Left when not split)")
        side_box.pack_start(side_lbl, False, False, 0)
        side_box.pack_start(side_combo, True, True, 0)

        ai_fresh = Gtk.CheckButton(
            label="New +AI tabs: start fresh after tabit reopens")
        ai_fresh.set_active(bool(s.get("ai_fresh_on_restore", False)))
        ai_fresh.set_tooltip_text(
            "Default for “Resume when tabit reopens” in the +AI dialog "
            "(ticked here = unticked there). Each tab keeps its own "
            "choice; change one from its rename popover. Default is off "
            "(they continue).")
        ai_tmux = Gtk.CheckButton(
            label="+AI run in tmux (default on)")
        ai_tmux.set_active(bool(s.get("ai_use_tmux", True)))
        ai_tmux.set_tooltip_text(
            "Pre-ticks “Run inside tmux” in the +AI dialog. "
            "You can still uncheck it there for one session. Default is on.")
        ai_notify = Gtk.CheckButton(
            label="Notify me when an agent finishes or needs input")
        ai_notify.set_active(bool(s.get("ai_notify", True)))
        ai_notify.set_tooltip_text(
            "A desktop popup when an AI tab goes from working to done, "
            "to needs-input, or to replied with background work still running, "
            "with a button that switches to it. Nothing "
            "pops for the tab you are looking at. Default is on.")
        ai_sleep = Gtk.CheckButton(
            label="Memory low: put idle AI tabs to sleep, longest idle first")
        ai_sleep.set_active(bool(s.get("ai_sleep_on_pressure", True)))
        ai_sleep.set_tooltip_text(
            "When memory pressure stays high, tabit stops the agent of the AI "
            "tab used longest ago, one at a time, before the system kills "
            "something itself. Only a tab that waits for you, is not on "
            "screen, and resumes its conversation. The tab stays: open it "
            "and it goes on with the same conversation. Default is on.")
        urg_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        urg_lbl = Gtk.Label(label="Notification urgency:", xalign=0)
        urg_combo = Gtk.ComboBoxText()
        urg_opts = [
            ("critical", "Stays until you dismiss it"),
            ("normal", "Goes away on its own"),
            ("low", "Quiet — straight to the tray"),
        ]
        cur_urg = (s.get("ai_notify_urgency") or "critical").lower()
        if cur_urg not in [o for o, _ in urg_opts]:
            cur_urg = "critical"
        urg_active = 0
        for i, (uid, lab) in enumerate(urg_opts):
            urg_combo.append(uid, lab)
            if uid == cur_urg:
                urg_active = i
        urg_combo.set_active(urg_active)
        urg_combo.set_tooltip_text(
            "How hard the popup insists, which is what decides how long it "
            "stays.\n"
            "• Stays until you dismiss it: shows through Do Not Disturb "
            "too. Default — an agent blocked on you should not scroll past\n"
            "• Goes away on its own: the desktop decides how long "
            "(4 seconds on GNOME)\n"
            "• Quiet: no banner on some desktops, just the tray")
        urg_box.pack_start(urg_lbl, False, False, 0)
        urg_box.pack_start(urg_combo, True, True, 0)
        tg_sec = self._tg_load_secrets()
        tg_on = Gtk.CheckButton(label="Also send it to Telegram")
        tg_on.set_active(bool(s.get("telegram_enabled", False)))
        tg_on.set_tooltip_text(
            "The same news, on your phone, through a Telegram bot. The "
            "token is kept in its own file, not in settings.json.")
        tg_grid = Gtk.Grid(row_spacing=4, column_spacing=6, margin_start=22)
        tg_token = Gtk.Entry(text=tg_sec.get("bot_token") or "",
                             width_chars=30)
        tg_token.set_visibility(False)          # it is a key, not a name
        tg_token.set_placeholder_text("123456789:AA…  (from @BotFather)")
        tg_chat = Gtk.Entry(text=str(tg_sec.get("chat_id") or ""),
                            width_chars=30)
        tg_chat.set_placeholder_text("your chat id  (from @userinfobot)")
        tg_when = Gtk.ComboBoxText()
        for wid, lab in (("away", "Only when tabit is not in front"),
                         ("always", "Always")):
            tg_when.append(wid, lab)
        tg_when.set_active_id(
            "always" if s.get("telegram_when") == "always" else "away")
        tg_when.set_tooltip_text(
            "“Not in front” means this window does not have the keyboard "
            "focus. That is not the same as you being away: leave tabit "
            "focused and walk off, and nothing reaches your phone.\n"
            "The answer to a task you sent from Telegram comes back "
            "either way — you asked for it from there.")
        tg_reply = Gtk.CheckButton(label="Answer /status from the phone")
        tg_reply.set_active(bool(s.get("telegram_reply", False)))
        tg_reply.set_tooltip_text(
            "Read messages sent to the bot, and reply to /status with "
            "every AI tab and what it is doing. Only your own 1:1 chat "
            "is listened to. Nothing can be typed into a tab yet.")
        tg_quote = Gtk.CheckButton(
            label="Include the agent's last lines in the message")
        tg_quote.set_active(bool(s.get("telegram_quote", False)))
        tg_quote.set_tooltip_text(
            "Without this a message says an agent wants you, but not what "
            "it asked, so you cannot answer from the phone. With it, the "
            "last few lines of that terminal travel through Telegram — "
            "and a console can have secrets on it. Default is off.")
        tg_ask = Gtk.CheckButton(
            label="A task asks the agent to write its answer to a file")
        tg_ask.set_active(bool(s.get("telegram_ask_file", True)))
        tg_ask.set_tooltip_text(
            "A task sent from Telegram gets one line added, telling the "
            "agent where to write its reply. tabit sends that file back "
            "under the task. Without it, all that comes back is the last "
            "lines of the screen, which for a full-screen agent is a "
            "redraw and not an answer.")
        tg_find = Gtk.Button(label="Find it")
        tg_find.set_tooltip_text(
            "Send your bot any message first, then press this: it reads "
            "who sent it. Turn off \u201cAnswer /status\u201d while you do, "
            "or Telegram refuses two readers at once.")

        def on_tg_find(_b):
            tok = tg_token.get_text().strip()
            if not tok:
                tg_result.set_text("Fill in the bot token first.")
                return
            tg_find.set_sensitive(False)
            tg_result.set_text("Looking\u2026")

            def work():
                # Telegram's most. Oldest first, so a short page can
                # hold a stranger and miss you.
                res, err = self._tg_call(tok, "getUpdates", {"limit": 100})
                GLib.idle_add(done, res, err)

            def done(res, err):
                tg_find.set_sensitive(True)
                if err:
                    tg_result.set_text(
                        "Turn off \u201cAnswer /status\u201d and try again"
                        if "onflict" in err else err)
                    return False
                found = self._tg_chats_from_updates(res)
                if not found:
                    tg_result.set_text(
                        "Nothing yet \u2014 send your bot a message first.")
                    return False
                if len(found) > 1:
                    # Not ours to pick: the wrong one gets your tabs.
                    tg_result.set_text(
                        "More than one person wrote to this bot: %s. "
                        "Type your own id in by hand." % ", ".join(
                            "%s (%s)" % (who, cid) for cid, who in found))
                    return False
                cid, who = found[0]
                tg_chat.set_text(cid)
                tg_result.set_text(
                    "Found %s. Check that this is you before you save."
                    % who)
                return False

            threading.Thread(target=work, daemon=True).start()

        tg_find.connect("clicked", on_tg_find)
        tg_help = Gtk.Expander(label="How do I set this up?")
        steps = Gtk.Label(xalign=0, margin_start=12, margin_top=4)
        steps.set_line_wrap(True)
        steps.set_max_width_chars(52)
        steps.set_markup(
            "<b>1.</b> In Telegram, open <b>@BotFather</b> and send "
            "<tt>/newbot</tt>. Answer its two questions. It replies with a "
            "token like <tt>123456789:AA\u2026</tt> \u2014 paste that "
            "above.\n"
            "<b>2.</b> Find your new bot by the name you gave it and send "
            "it anything. A bot cannot write to you until you have written "
            "to it once.\n"
            "<b>3.</b> Press <b>Find it</b> next to Chat id.\n"
            "<b>4.</b> Press <b>Send a test message</b>. Your phone should "
            "buzz.\n"
            "<b>5.</b> Press <b>Save</b>.\n\n"
            "That is the one-way half: tabit tells you when an agent "
            "finishes or wants you.\n\n"
            "To send work back, tick <b>Answer /status from the phone</b>, "
            "then right-click an AI tab in the tab list and choose "
            "<b>Telegram tasks\u2026</b> to give it a short name. Only tabs "
            "with a short name can be typed into from Telegram.")
        tg_help.add(steps)

        tg_test = Gtk.Button(label="Send a test message")
        tg_result = Gtk.Label(xalign=0)
        tg_result.get_style_context().add_class("session-sub")
        tg_result.set_ellipsize(Pango.EllipsizeMode.END)

        def on_tg_test(_b):
            tok = tg_token.get_text().strip()
            cid = tg_chat.get_text().strip()
            if not tok or not cid:
                tg_result.set_text("Fill in both fields first.")
                return
            tg_test.set_sensitive(False)
            tg_result.set_text("Sending…")

            def work():
                err = self._tg_post(tok, cid, "tabit: test message")
                GLib.idle_add(done, err)

            def done(err):
                tg_test.set_sensitive(True)
                tg_result.set_text(err or "Sent. Check your phone.")
                return False

            threading.Thread(target=work, daemon=True).start()

        tg_test.connect("clicked", on_tg_test)
        for r, (lab, w) in enumerate((("Bot token:", tg_token),
                                      ("Chat id:", tg_chat),
                                      ("Send:", tg_when))):
            tg_grid.attach(Gtk.Label(label=lab, xalign=0), 0, r, 1, 1)
            tg_grid.attach(w, 1, r, 1, 1)
        tg_grid.attach(tg_find, 2, 1, 1, 1)
        tg_grid.attach(tg_reply, 1, 3, 1, 1)
        tg_grid.attach(tg_quote, 1, 4, 1, 1)
        tg_grid.attach(tg_ask, 1, 5, 1, 1)
        tg_grid.attach(tg_test, 1, 6, 1, 1)
        tg_grid.attach(tg_result, 1, 7, 1, 1)

        def on_tg_toggled(*_a):
            tg_grid.set_sensitive(tg_on.get_active())

        tg_on.connect("toggled", on_tg_toggled)
        on_tg_toggled()

        ai_bypass = Gtk.CheckButton(
            label="Claude +AI: --dangerously-skip-permissions (bypass)")
        ai_bypass.set_active(bool(s.get("ai_claude_bypass", False)))
        ai_bypass.set_tooltip_text(
            "Pre-ticks the +AI bypass checkbox so new Claude tabs start "
            "in bypass instead of auto. Uncheck in +AI for one session.")

        # Claude accounts: each logs in on its own, +AI picks one per tab.
        # They share settings, CLAUDE.md, skills and the session list.
        acct_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4,
                           margin_top=8)
        acct_rows = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        acct_head = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        acct_progs = ["claude"] + (["codex"] if shutil.which("codex") else [])
        acct_title = Gtk.Label(label="AI accounts" if len(acct_progs) > 1
                               else "Claude accounts", xalign=0)
        acct_title.set_tooltip_text(
            "Each account logs in on its own, and +AI picks one per tab. "
            "They share settings, instructions, skills and the session "
            "list, so a session can go on under another account.")
        acct_again = Gtk.Button.new_from_icon_name("view-refresh-symbolic",
                                                   Gtk.IconSize.MENU)
        acct_again.set_relief(Gtk.ReliefStyle.NONE)
        acct_again.set_tooltip_text("Check the logins again")
        acct_head.pack_start(acct_title, True, True, 0)
        acct_head.pack_start(acct_again, False, False, 0)
        acct_new = Gtk.Entry(placeholder_text="new account name, e.g. work")
        acct_add = Gtk.Button(label="Add")
        acct_msg = Gtk.Label(xalign=0)
        acct_msg.get_style_context().add_class("session-sub")
        acct_msg.set_line_wrap(True)
        acct_add_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        acct_prog = Gtk.ComboBoxText()     # which program a new account is for
        for p in acct_progs:
            acct_prog.append(p, p.capitalize())
        acct_prog.set_active_id("claude")
        if len(acct_progs) > 1:
            acct_add_row.pack_start(acct_prog, False, False, 0)
        acct_add_row.pack_start(acct_new, True, True, 0)
        acct_add_row.pack_start(acct_add, False, False, 0)
        for w in (acct_head, acct_rows, acct_add_row, acct_msg):
            acct_box.pack_start(w, False, False, 0)

        def acct_login(run, name):
            # in a tab: the browser page opens from there, and a code, if
            # Claude asks for one, is typed there
            prog = os.path.basename(run.rstrip("/"))
            self._add_session(
                f"{prog.capitalize()} login · {name}",
                ["/bin/sh", "-c", f"{shlex.quote(run)} "
                 f"{'login' if prog == 'codex' else 'auth login'}; "
                 'exec "${SHELL:-sh}"'], ICON_COMMAND)
            # Settings is modal: the tab takes typing once it closes
            acct_msg.set_text(f"A tab to log in to “{name}” is open. Close "
                              "Settings, finish there (a browser page, maybe "
                              "a code to paste), then reopen Settings to see it.")

        def acct_remove(prog, name):
            if prog == "codex":
                # its background server stops with it, and a codex on it with that
                in_use = [r for r in self._session_rows()
                          if not getattr(r, "dead", False)
                          and (self._ai_cli_path_of(getattr(r, "argv", None)) or ("",))[0]
                          == dict(self._codex_accounts()).get(name)]
                if in_use:
                    acct_msg.set_text(f"“{name}” is in use by {len(in_use)} tab(s): "
                                      "switch them to another account or close them first.")
                    return
            ask = Gtk.MessageDialog(
                transient_for=dialog, modal=True,
                message_type=Gtk.MessageType.QUESTION,
                buttons=Gtk.ButtonsType.NONE,
                text=f"Remove {prog.capitalize()} account “{name}”?")
            ask.format_secondary_text(
                "This computer forgets its login. Tabs that use it stop "
                "working after they close. Sessions and settings stay: they "
                "are shared.")
            ask.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                            "Remove", Gtk.ResponseType.OK)
            ask.set_default_response(Gtk.ResponseType.CANCEL)
            go = ask.run() == Gtk.ResponseType.OK
            ask.destroy()
            if go:
                self._ai_account_remove(prog, name)
                acct_refresh()

        def acct_fill(found):
            for c in acct_rows.get_children():
                acct_rows.remove(c)
            for name, run, st in found:
                prog = os.path.basename(run.rstrip("/"))
                who = (f"{st.get('email') or 'logged in'}"
                       f"{' · ' + st['subscriptionType'] if st.get('subscriptionType') else ''}"
                       if st.get("loggedIn") else "not logged in")
                r = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6,
                            margin_start=12)
                tag = f"{prog.capitalize()} · " if len(acct_progs) > 1 else ""
                lbl = Gtk.Label(label=f"{tag}{name or 'Default'} — {who}", xalign=0)
                lbl.set_ellipsize(Pango.EllipsizeMode.END)
                r.pack_start(lbl, True, True, 0)
                if not st.get("loggedIn"):
                    b = Gtk.Button(label="Log in")
                    b.connect("clicked", lambda _b, c=run, n=name or "Default":
                              acct_login(c, n))
                    r.pack_start(b, False, False, 0)
                if name:
                    b = Gtk.Button.new_from_icon_name("user-trash-symbolic",
                                                      Gtk.IconSize.MENU)
                    b.set_relief(Gtk.ReliefStyle.NONE)
                    b.set_tooltip_text("Remove this account")
                    b.connect("clicked", lambda _b, p=prog, n=name: acct_remove(p, n))
                    r.pack_start(b, False, False, 0)
                acct_rows.pack_start(r, False, False, 0)
            acct_rows.show_all()
            return False

        def acct_refresh(*_a):
            def work():
                found = [(name, run, self._ai_auth_status(run)) for prog in acct_progs
                         for name, run in [("", prog)] + self._ai_accounts(prog)]
                GLib.idle_add(acct_fill, found)
            threading.Thread(target=work, daemon=True).start()

        def acct_on_add(*_a):
            name = acct_new.get_text().strip()
            try:
                run = self._ai_account_add(acct_prog.get_active_id() or "claude", name)
            except (ValueError, OSError) as e:
                acct_msg.set_text(f"Not added: {e}")
                return
            acct_new.set_text("")
            acct_refresh()
            acct_login(run, name)

        acct_again.connect("clicked", acct_refresh)
        acct_add.connect("clicked", acct_on_add)
        acct_new.connect("activate", acct_on_add)
        acct_refresh()

        remote_on = Gtk.CheckButton(
            label="Show tabit in a browser: this computer and my Tailscale devices")
        remote_on.set_active(bool(s.get("remote_enabled")))
        remote_on.set_tooltip_text(
            "A read-only status page (groups, tabs, AI status) for your "
            "phone or another computer. Tailscale Serve publishes it to "
            "your own tailnet only; nothing goes through any cloud.")
        remote_send = Gtk.CheckButton(
            label="Allow typing into tabs from that page")
        remote_send.set_margin_start(22)
        remote_send.set_active(bool(s.get("remote_send")))
        remote_send.set_tooltip_text(
            "The page can then show any terminal tab's screen and type into "
            "it: text, a keyboard mode and keys (Enter, Esc, Tab, arrows, "
            "Ctrl+C ...). For a shell or a serial console that is a remote "
            "shell from your phone. Off by default.")
        remote_on.connect("toggled",
                          lambda b: remote_send.set_sensitive(b.get_active()))
        remote_send.set_sensitive(remote_on.get_active())
        remote_files = Gtk.CheckButton(
            label="Allow opening files from that page")
        remote_files.set_margin_start(22)
        remote_files.set_active(bool(s.get("remote_files")))
        remote_files.set_tooltip_text(
            "Tap a path in an AI screen, or a note tab, to read the file on "
            "the phone: Markdown laid out, HTML without scripts, images, "
            "text. Only under home and /tmp, at most 8 MB, never key or "
            "password folders and files (.ssh, .gnupg, *.key, .env ...).")
        remote_on.connect("toggled",
                          lambda b: remote_files.set_sensitive(b.get_active()))
        remote_files.set_sensitive(remote_on.get_active())
        # the uploads folder: its size, and deleting the old ones
        def up_text():
            u = uploads_usage()
            return (f"Uploads from the pages and Nearby: {_size_label(u['bytes'])} in "
                    f"{u['files']} files, {u['days']} days (~/.local/share/tabit/uploads)")
        up_lbl = Gtk.Label(label=up_text(), xalign=0)
        up_lbl.set_line_wrap(True)
        up_lbl.set_max_width_chars(60)
        up_auto = Gtk.CheckButton(label="Every hour, delete files older than")
        up_auto.set_active(bool(s.get("uploads_auto_clean")))
        up_auto.set_tooltip_text("Chats that show a deleted file can no longer "
                                 "open it. Applies after Save.")
        # − days +: GTK's SpinButton puts both buttons after the number
        up_days = Gtk.Entry()
        up_days.set_width_chars(5)
        up_days.set_alignment(0.5)
        up_days.set_input_purpose(Gtk.InputPurpose.DIGITS)
        up_days.set_text(str(_keep_days(s)))

        def days_val():
            t = up_days.get_text().strip()
            return min(3650, max(1, int(t))) if t.isdigit() else _keep_days(s)

        def bump(step):
            up_days.set_text(str(min(3650, max(1, days_val() + step))))
        up_days.connect("focus-out-event",
                        lambda *_a: up_days.set_text(str(days_val())) or False)
        up_minus, up_plus = Gtk.Button(label="−"), Gtk.Button(label="+")
        up_minus.connect("clicked", lambda _b: bump(-1))
        up_plus.connect("clicked", lambda _b: bump(1))
        up_spin = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL)
        up_spin.get_style_context().add_class("linked")
        for w in (up_minus, up_days, up_plus):
            up_spin.pack_start(w, False, False, 0)
        up_now = Gtk.Button(label="Delete them now")
        up_now.set_tooltip_text("Delete the files older than these days now")

        def on_up_now(_b):
            days = days_val()
            up_days.set_text(str(days))
            ask = Gtk.MessageDialog(transient_for=dialog, modal=True,
                                    message_type=Gtk.MessageType.QUESTION,
                                    buttons=Gtk.ButtonsType.OK_CANCEL,
                                    text=f"Delete uploads older than {days} days now?")
            ask.format_secondary_text("Chats that show them can no longer open them.")
            go = ask.run() == Gtk.ResponseType.OK
            ask.destroy()
            if not go:
                return
            up_now.set_sensitive(False)

            def run():
                gone = uploads_clean(days)

                def done():
                    up_lbl.set_text(up_text() + (
                        f"\nDeleted {gone['files']} files ({_size_label(gone['bytes'])})."
                        if gone["files"] else f"\nNothing older than {days} days."))
                    up_now.set_sensitive(True)
                GLib.idle_add(done)
            threading.Thread(target=run, daemon=True).start()
        up_now.connect("clicked", on_up_now)
        up_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        up_row.pack_start(up_auto, False, False, 0)
        up_row.pack_start(up_spin, False, False, 0)
        up_row.pack_start(Gtk.Label(label="days"), False, False, 0)
        up_row.pack_start(up_now, False, False, 12)
        remote_note = Gtk.Label(xalign=0, margin_start=22)
        remote_note.set_line_wrap(True)
        remote_note.set_max_width_chars(52)
        remote_note.get_style_context().add_class("session-sub")
        # the address, or the step the setup waits for, as a link to open
        # or copy (as the dialog opens; it does not follow later changes)
        remote_link = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4,
                              margin_start=22)
        pending = getattr(self, "_remote_pending", None)
        link_url = self._remote_url or (pending[1] if pending else "")
        if link_url:
            link_lbl = Gtk.Label(xalign=0)
            link_lbl.set_line_wrap(True)
            link_lbl.set_max_width_chars(52)
            link_lbl.set_markup(
                ("Open it at " if self._remote_url else
                 GLib.markup_escape_text(f"Setup waits for you: {pending[0]} at ")
                 ) + self._link_markup(link_url))
            link_lbl.connect("activate-link",
                             lambda _l, uri: (self._open_uri(uri), True)[1])
            remote_link.pack_start(link_lbl, False, False, 0)
            remote_link.pack_start(self._copy_name_button(link_url, "Copy the link"),
                                   False, False, 0)
        # this computer's own address: works without Tailscale; its key opens it
        local_link = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4,
                             margin_start=22)
        if self._local_url:
            loc_lbl = Gtk.Label(xalign=0)
            loc_lbl.set_line_wrap(True)
            loc_lbl.set_max_width_chars(52)
            loc_lbl.set_markup("On this computer: " + self._link_markup(
                self._local_url, self._local_url.split("?")[0]))
            loc_lbl.set_tooltip_text("Works without Tailscale. The link carries a "
                                     "key; the browser keeps it after the first open.")
            loc_lbl.connect("activate-link",
                            lambda _l, uri: (self._open_uri(uri), True)[1])
            local_link.pack_start(loc_lbl, False, False, 0)
            local_link.pack_start(self._copy_name_button(self._local_url, "Copy the link (with its key)"),
                                  False, False, 0)
        # which Tailscale account Remote lets in, and a way to change it
        ts_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6,
                         margin_start=22)
        ts_lbl = Gtk.Label(label="Tailscale account: …", xalign=0)
        ts_lbl.set_line_wrap(True)
        ts_lbl.set_max_width_chars(40)
        ts_switch = Gtk.MenuButton(label="Switch account")
        ts_switch.set_tooltip_text("Use another Tailscale account on this "
                                   "computer. Remote then lets in that one.")
        ts_menu = Gtk.Menu()
        ts_switch.set_popup(ts_menu)
        ts_logout = Gtk.Button(label="Log out")
        ts_logout.set_tooltip_text("Log this computer out of Tailscale.")
        ts_row.pack_start(ts_lbl, True, True, 0)
        ts_row.pack_start(ts_switch, False, False, 0)
        ts_row.pack_start(ts_logout, False, False, 0)
        for w in (ts_switch, ts_logout):
            w.set_sensitive(False)          # until the account is known

        def ts_show(current, others, note=""):
            if not tsst_alive[0]:
                return False                # the window closed meanwhile
            ts_lbl.set_text((f"Tailscale account: {current}" if current else
                             "Tailscale: not logged in here")
                            + (f"\n{note}" if note else ""))
            for child in ts_menu.get_children():
                ts_menu.remove(child)
            for acct in others:
                item = Gtk.MenuItem(label=acct)
                item.connect("activate", lambda _i, a=acct: ts_run(
                    ["tailscale", "switch", a], f"switching to {a}…"))
                ts_menu.append(item)
            if others:
                ts_menu.append(Gtk.SeparatorMenuItem())
            more = Gtk.MenuItem(label="Log in with another account…")
            more.connect("activate", lambda _i: ts_login())
            ts_menu.append(more)
            ts_menu.show_all()
            ts_switch.set_sensitive(bool(shutil.which("tailscale")))
            ts_logout.set_sensitive(bool(current))
            return False

        def ts_refresh(note=""):
            def work():
                current, others = self._tailscale_accounts()
                GLib.idle_add(ts_show, current, others, note)
            threading.Thread(target=work, daemon=True).start()

        def ts_run(argv, doing):
            ts_lbl.set_text(f"Tailscale: {doing}")

            def job():
                try:
                    self._tailscale_account_cmd(argv)
                    note = ""
                except (OSError, RuntimeError, subprocess.SubprocessError) as e:
                    note = f"failed: {e}"
                GLib.idle_add(self._remote_restart)
                ts_refresh(note)
                if tsst_alive[0]:
                    tsst_check((0, 3))      # the status row above
            self._remote_ts(job)

        def ts_login():
            # a new account next to the ones known here: its login page
            # opens in the browser, and Remote follows once it is done
            ts_lbl.set_text("Tailscale: log in with the other account in "
                            "the browser page that opens…")

            def job():
                argv = ["tailscale", "login"]
                env = None
                user = os.environ.get("USER") or GLib.get_user_name()
                try:
                    prefs = json.loads(subprocess.run(
                        ["tailscale", "debug", "prefs"], stdin=subprocess.DEVNULL,
                        capture_output=True, text=True, timeout=10).stdout or "{}")
                except (OSError, subprocess.SubprocessError, ValueError):
                    prefs = {}
                if prefs.get("OperatorUser") != user:
                    askpass = self._sudo_askpass_path()
                    env = dict(os.environ, **({"SUDO_ASKPASS": askpass} if askpass else {}))
                    argv = ["sudo", "-A"] + argv
                note = ""
                try:
                    p = subprocess.Popen(argv, stdin=subprocess.DEVNULL, env=env,
                                         stdout=subprocess.PIPE,
                                         stderr=subprocess.STDOUT, text=True)
                    timer = threading.Timer(600, p.terminate)   # a login left open
                    timer.start()
                    opened = False
                    for line in p.stdout:
                        url = next((w for w in line.split()
                                    if w.startswith("https://login.tailscale.com/")), "")
                        if url and not opened:
                            opened = True
                            GLib.idle_add(lambda u=url: (self._open_uri(u), False)[1])
                    code = p.wait()
                    timer.cancel()
                    if code != 0:
                        note = "the login did not finish"
                except OSError as e:
                    note = f"failed: {e}"
                if not note:
                    GLib.idle_add(self._remote_restart)
                ts_refresh(note)
                if tsst_alive[0]:
                    tsst_check((0, 3))      # the status row above
            self._remote_ts(job)

        def ts_do_logout(_b):
            d = Gtk.MessageDialog(
                transient_for=dialog, modal=True,
                message_type=Gtk.MessageType.QUESTION,
                buttons=Gtk.ButtonsType.NONE,
                text="Log this computer out of Tailscale?")
            d.format_secondary_text(
                "Remote stops working until it logs in again. With Remote "
                "on, tabit then asks to log in, with any account.")
            d.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                          "Log out", Gtk.ResponseType.OK)
            d.set_default_response(Gtk.ResponseType.CANCEL)
            resp = d.run()
            d.destroy()
            if resp == Gtk.ResponseType.OK:
                ts_run(["tailscale", "logout"], "logging out…")

        ts_logout.connect("clicked", ts_do_logout)
        ts_refresh()

        # Tailscale itself: on, off or broken, and a way to turn it off or
        # on, or to restart it. Here only, never on the phone: an off from
        # there would cut the phone off.
        tsst_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6,
                           margin_start=22)
        tsst_lbl = Gtk.Label(label="Tailscale: …", xalign=0)
        tsst_lbl.set_line_wrap(True)
        tsst_lbl.set_max_width_chars(40)
        tsst_onoff = Gtk.Button(label="Turn off")
        tsst_restart = Gtk.Button(label="Restart")
        tsst_restart.set_tooltip_text("Restart the Tailscale service on this "
                                      "computer. Asks for your password.")
        tsst_again = Gtk.Button(label="↻")
        tsst_again.set_tooltip_text("Check again")
        tsst_row.pack_start(tsst_lbl, True, True, 0)
        for w in (tsst_onoff, tsst_restart, tsst_again):
            w.set_valign(Gtk.Align.CENTER)
            tsst_row.pack_start(w, False, False, 0)
        for w in (tsst_onoff, tsst_restart):
            w.set_no_show_all(True)
            w.hide()
        tsst_alive = [True]
        dialog.connect("destroy", lambda *_a: tsst_alive.__setitem__(0, False))
        tsst_now = {"state": None}
        tsst_gen = [0]          # a look started before an action does not show

        def tsst_show(info, note="", gen=None):
            if not tsst_alive[0] or (gen is not None and gen != tsst_gen[0]):
                return False
            tsst_now["state"] = info["state"]
            if info["state"] == "ok" and self._load_settings().get("tailscale_off"):
                self._save_settings({"tailscale_off": False})   # on again some other way
            lines = [f"Tailscale: {info['text']}"] + info["notes"] + ([note] if note else [])
            tsst_lbl.set_text("\n".join(lines))
            tsst_onoff.set_label("Turn on" if info["state"] == "off" else "Turn off")
            tsst_onoff.set_visible(info["state"] in ("ok", "offline", "starting", "off"))
            tsst_restart.set_visible(info["state"] != "missing")
            for w in (tsst_onoff, tsst_restart, tsst_again):
                w.set_sensitive(True)
            return False

        def tsst_check(delays=(0,), note=""):
            # after a change it takes some seconds to settle: look a few times
            gen = tsst_gen[0]

            def work():
                for d in delays:
                    time.sleep(d)
                    if not tsst_alive[0] or gen != tsst_gen[0]:
                        return
                    GLib.idle_add(tsst_show, self._tailscale_state(), note, gen)
            threading.Thread(target=work, daemon=True).start()

        def tsst_run(doing, act, restart_remote):
            if not tsst_alive[0]:
                return
            tsst_gen[0] += 1
            tsst_lbl.set_text(f"Tailscale: {doing}")
            for w in (tsst_onoff, tsst_restart, tsst_again):
                w.set_sensitive(False)

            def job():
                note = ""
                try:
                    act()
                except (OSError, RuntimeError, subprocess.SubprocessError) as e:
                    note = f"failed: {e}"
                if restart_remote and not note:
                    GLib.idle_add(self._remote_restart)
                tsst_check((0, 3, 6), note)
                if not note and tsst_alive[0]:
                    ts_refresh()            # the account row below, too
            self._remote_ts(job)

        def tsst_do_onoff(_b):
            if tsst_now["state"] == "off":
                def on():
                    self._tailscale_up()
                    GLib.idle_add(self._save_settings, {"tailscale_off": False})   # only once it is on
                tsst_run("turning on…", on, True)
                return
            d = Gtk.MessageDialog(
                transient_for=dialog, modal=True,
                message_type=Gtk.MessageType.QUESTION,
                buttons=Gtk.ButtonsType.NONE,
                text="Turn Tailscale off on this computer?")
            d.format_secondary_text(
                "Remote stops working, and so does anything that reaches "
                "this computer through Tailscale (an exit node too), until "
                "you turn it on here again.")
            d.add_buttons("Cancel", Gtk.ResponseType.CANCEL,
                          "Turn off", Gtk.ResponseType.OK)
            d.set_default_response(Gtk.ResponseType.CANCEL)
            resp = d.run()
            d.destroy()
            if resp == Gtk.ResponseType.OK:
                def off():
                    self._tailscale_account_cmd(["tailscale", "down"])
                    GLib.idle_add(self._save_settings, {"tailscale_off": True})    # only once it is off
                # Remote starts again too: it then says Tailscale is off
                tsst_run("turning off…", off, True)

        tsst_onoff.connect("clicked", tsst_do_onoff)
        def restart():
            self._sudo(["systemctl", "restart", "tailscaled"], 120)
            # Remote starts again once Tailscale knows its user: just after
            # a start it does not, and Remote would wait a minute
            for _i in range(20):
                time.sleep(1)
                try:
                    st = json.loads(subprocess.run(
                        ["tailscale", "status", "--json"], stdin=subprocess.DEVNULL,
                        capture_output=True, text=True, timeout=10).stdout or "{}")
                except (OSError, ValueError, subprocess.SubprocessError):
                    continue
                # known, or up and off / logged out: no user is coming
                if self._tailscale_owner(st) or (isinstance(st, dict) and st.get(
                        "BackendState") in ("Stopped", "NeedsLogin", "NeedsMachineAuth")):
                    return

        tsst_restart.connect("clicked", lambda _b: tsst_run(
            "restarting… (it may ask for your password)", restart, True))
        tsst_again.connect("clicked", lambda _b: tsst_check())
        tsst_check()

        remote_note.set_text(
            ("" if link_url else
             (getattr(self, "_remote_detail", "") or
              ("Turning this on sets Tailscale up here (it asks first: "
               "install, start, log in) if it is not ready. The phone needs "
               "the Tailscale app on the same account."
               if not shutil.which("tailscale") else
               "Needs Tailscale on the phone too, logged in to the same "
               "account.")) + "\n")
            + "Only your own login can open "
            "it. tabit takes over Tailscale Serve on port 443 of this host. "
            "The link for this computer works without Tailscale.")

        ver_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)

        cur_v = _get_version_display()
        ver_lbl = Gtk.Label(xalign=0)
        ver_lbl.set_markup(f"Version: <b>{cur_v}</b>")

        chk_btn = Gtk.Button(label="Check for Updates")
        chk_btn.set_tooltip_text("Check GitHub releases for the latest version")

        notes_btn = Gtk.Button(label="📜 Release Notes")
        notes_btn.set_no_show_all(True)
        notes_btn.set_visible(False)

        status_lbl = Gtk.Label(label="", xalign=0)

        ch_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        ch_box.pack_start(Gtk.Label(label="Release channel:", xalign=0), False, False, 0)
        ch_combo = Gtk.ComboBoxText()
        ch_combo.append("stable", "Stable (official releases)")
        ch_combo.append("develop", "Develop (includes pre-releases)")
        ch_combo.append("python", "Python (tabit 2, the previous version)")
        ch_combo.set_active_id(_normalize_update_channel(s.get("update_channel")))
        ch_box.pack_start(ch_combo, False, False, 0)

        ch_hint = Gtk.Label(
            label="Stable tracks official releases; Develop includes pre-releases; Python goes back to tabit 2. Switching channels can upgrade or downgrade.",
            xalign=0)
        ch_hint.set_line_wrap(True)
        ch_hint.get_style_context().add_class("session-sub")

        def _on_channel_changed(_cb):
            self._save_settings({"update_channel": ch_combo.get_active_id() or "stable"})
            status_lbl.set_text("")
            notes_btn.set_visible(False)

        ch_combo.connect("changed", _on_channel_changed)
        chk_btn.connect(
            "clicked",
            lambda _b: self._trigger_update_check(
                manual=True, status_label=status_lbl, notes_btn=notes_btn,
                parent_dialog=dialog, channel=ch_combo.get_active_id() or "stable"))

        ver_box.pack_start(ver_lbl, False, False, 0)
        ver_box.pack_start(chk_btn, False, False, 0)
        ver_box.pack_start(notes_btn, False, False, 0)
        ver_box.pack_start(status_lbl, False, False, 0)

        hint = Gtk.Label(
            label="Stored in ~/.config/tabit/settings.json",
            xalign=0)
        hint.get_style_context().add_class("session-sub")
        # One page per group instead of one long column. The dialog had
        # grown past a thousand pixels, which is taller than the window
        # it settles on some screens; a notebook puts every page at the
        # height of the tallest one. The section headings come out with
        # it -- the tab already says what the page is.
        notebook = Gtk.Notebook()
        pages = (
            ("Appearance", (theme_box, ui_font_box, term_font_box,
                            term_size_box, term_spacing_box, demo_frame,
                            side_box)),
            ("Sessions", (wrap, inherit)),
            ("AI", (ai_fresh, ai_tmux, ai_notify, urg_box, ai_sleep, ai_bypass, acct_box)),
            # tg_help sits outside the grid on purpose: the grid greys
            # out when Telegram is off, which is when somebody needs it.
            ("Telegram", (tg_on, tg_grid, tg_help)),
        ) + (("Remote", (remote_on, remote_send, remote_files, tsst_row, ts_row,
                          remote_link, local_link, remote_note,
                          up_lbl, up_row)),) + (
            ("About", (ver_box, ch_box, ch_hint)),
        )
        for name, widgets in pages:
            page = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8,
                           margin=10)
            for w in widgets:
                page.pack_start(w, False, False, 0)
            notebook.append_page(page, Gtk.Label(label=name))

        # The footer used to sit under one long column where it was true
        # of everything above it. Under a page it has to say where that
        # page's answers go, and the bot token is the one that does not
        # go to settings.json.
        def on_settings_page(_nb, _page, num):
            hint.set_text(
                "Switches here go to ~/.config/tabit/settings.json; the "
                "bot token to ~/.config/tabit/telegram.json (owner only)"
                if pages[num][0] == "Telegram"
                else "Stored in ~/.config/tabit/settings.json")

        notebook.connect("switch-page", on_settings_page)
        box.pack_start(notebook, True, True, 0)
        box.pack_start(hint, False, False, 0)
        update_preview()

        def _on_settings_response(dlg, resp):
            if resp == Gtk.ResponseType.OK:
                selected_theme = theme_keys[theme_combo.get_active()]
                ui_sz = ui_font_spin.get_value()
                t_font = (term_font_combo.get_active_text() or term_font_combo.get_child().get_text() or "").strip() or "Monospace"
                t_sz = term_size_spin.get_value()
                t_line_spacing = term_spacing_spin.get_value() / 100.0
                side_id = side_combo.get_active_id() or "left"
                if side_id not in ("left", "right", "center"):
                    side_id = "left"

                self._save_settings({"theme": selected_theme,
                                     "note_wrap": wrap.get_active(),
                                     "shell_inherit_cwd": inherit.get_active(),
                                     "ai_fresh_on_restore": ai_fresh.get_active(),
                                     "ai_use_tmux": ai_tmux.get_active(),
                                     "ai_notify": ai_notify.get_active(),
                                     "ai_sleep_on_pressure": ai_sleep.get_active(),
                                     "ai_notify_urgency":
                                         urg_combo.get_active_id()
                                         or "critical",
                                     "ai_claude_bypass": ai_bypass.get_active(),
                                     "telegram_enabled": tg_on.get_active(),
                                     "telegram_when":
                                         tg_when.get_active_id() or "away",
                                     "telegram_reply": tg_reply.get_active(),
                                     "telegram_quote": tg_quote.get_active(),
                                     "telegram_ask_file": tg_ask.get_active(),
                                     "remote_enabled": remote_on.get_active(),
                                     "remote_send": remote_send.get_active(),
                                     "remote_files": remote_files.get_active(),
                                     "uploads_auto_clean": up_auto.get_active(),
                                     "uploads_keep_days": days_val(),
                                     "ui_font_size": ui_sz,
                                     "term_font": t_font,
                                     "term_font_size": t_sz,
                                     "term_line_spacing": t_line_spacing,
                                     "sidebar_position": side_id,
                                     "update_channel": ch_combo.get_active_id() or "stable"})
                old_tg = self._tg_load_secrets()
                self._tg_save_secrets(tg_token.get_text(),
                                      tg_chat.get_text())
                if old_tg != self._tg_load_secrets():
                    # message ids are per chat: an old id must not send a
                    # reply in the new chat to the tab it meant before
                    self._tg_msg_row = {}
                self._remote_fresh()            # Save is a fresh go: may ask again
                self._remote_sync()
                self._uploads_tick()            # on now: the old ones go at once
                self._sidebar_position = side_id
                self._apply_sidebar_layout()
                self._apply_note_wrap_setting(wrap.get_active())
                self._apply_theme(selected_theme)
                self._apply_editor_font(t_font, t_sz)
            else:
                # Revert theme and font preview if user cancels
                self._apply_theme(orig_theme)
                self._apply_editor_font(orig_font, orig_sz)
            self._open_dialogs.discard(dlg)
            dlg.destroy()

        dialog.connect("response", _on_settings_response)
        dialog.show_all()

    def _add_key_row(self, grid, dialog, col, r, action, label, accels,
                     buttons):
        """One shortcut row: its name plus the button that re-binds it."""
        lbl = Gtk.Label(label=label, xalign=0)
        lbl.set_margin_start(36 if col else 12)  # indent under the group header
        grid.attach(lbl, col, r, 1, 1)
        btn = Gtk.Button(label=self._accel_label_from_name(accels[action]))
        btn.set_hexpand(True)
        buttons[action] = btn
        grid.attach(btn, col + 1, r, 1, 1)

        def capture(_b, act=action, b=btn):
            b.set_label("Press a key…")
            # grab keyboard on the dialog for one key
            def on_key(_w, event):
                if event.type != Gdk.EventType.KEY_PRESS:
                    return True
                name = (Gdk.keyval_name(event.keyval) or "").lower()
                if name in ("escape",):
                    b.set_label(self._accel_label_from_name(accels[act]))
                    dialog.disconnect(handler_id)
                    return True
                if name in ("control_l", "control_r", "shift_l", "shift_r",
                            "alt_l", "alt_r", "super_l", "super_r",
                            "meta_l", "meta_r"):
                    return True  # wait for the real key
                mods = event.state & MOD_MASK
                key = event.keyval
                accels[act] = Gtk.accelerator_name(key, mods)
                b.set_label(self._accel_label(key, mods))
                dialog.disconnect(handler_id)
                return True
            handler_id = dialog.connect("key-press-event", on_key)

        btn.connect("clicked", capture)

    def _on_edit_keys(self, _btn):
        if self._raise_open_dialog("keys"):
            return
        dialog = Gtk.Dialog(title="Keyboard shortcuts", transient_for=self,
                            modal=True)
        self._register_dialog("keys", dialog)
        dialog.add_buttons("Reset defaults", Gtk.ResponseType.APPLY,
                           "Cancel", Gtk.ResponseType.CANCEL,
                           "Save", Gtk.ResponseType.OK)
        dialog.set_default_response(Gtk.ResponseType.OK)
        grid = Gtk.Grid(row_spacing=8, column_spacing=12, margin=12)
        # store GTK accel names; show human labels on buttons
        accels = {}
        for action, _label, default, _group in KEY_ACTIONS:
            key, mods = self._keys.get(action, self._parse_accel(default))
            accels[action] = Gtk.accelerator_name(key, mods)

        buttons = {}
        # Two columns of whole groups, so related shortcuts stay together;
        # a flat split down the middle used to separate them.
        for col_index, column in enumerate(
                _split_key_groups(_key_action_groups())):
            col = col_index * 2
            r = 0
            for group_name, items in column:
                header = self._section(group_name)
                if col:
                    header.set_margin_start(24)  # gap between the two columns
                if r:
                    header.set_margin_top(10)    # air above the next group
                grid.attach(header, col, r, 2, 1)
                r += 1
                for action, label, _default in items:
                    self._add_key_row(grid, dialog, col, r, action, label,
                                      accels, buttons)
                    r += 1

        hint = Gtk.Label(
            label="Click a shortcut, then press the new key combo.\n"
                  "Esc cancels capture. Stored in ~/.config/tabit/keys.json",
            xalign=0)
        hint.set_margin_top(8)
        box = dialog.get_content_area()
        box.add(grid)
        box.add(hint)
        action_labels = {a: lab for a, lab, _d, _g in KEY_ACTIONS}

        def collisions():
            """[(accel text, [action names])] for combos bound more than once.

            Compare the way _match_action does — normalised keyval + masked
            modifiers — so this catches exactly the pairs where one action
            would silently shadow the other.
            """
            seen = {}
            for action, _label, _d, _g in KEY_ACTIONS:
                pair = self._parse_accel(accels[action])
                if pair is None:
                    continue
                combo = (self._norm_keyval(pair[0]), pair[1] & MOD_MASK)
                seen.setdefault(combo, []).append(action)
            return [(self._accel_label(*combo),
                     [action_labels[a] for a in acts])
                    for combo, acts in seen.items() if len(acts) > 1]

        def _on_keys_response(dlg, resp):
            if resp == Gtk.ResponseType.APPLY:
                for action, _label, default, _group in KEY_ACTIONS:
                    accels[action] = default
                    buttons[action].set_label(self._accel_label_from_name(default))
                return  # Keep dialog open for further edits
            if resp == Gtk.ResponseType.OK:
                dups = collisions()
                if dups:
                    self._note_msg(
                        Gtk.MessageType.WARNING,
                        "Two actions share one shortcut",
                        "Only the first one would ever fire. "
                        "Change one of these, then save again:\n\n"
                        + "\n".join(f"{accel}  —  {' / '.join(acts)}"
                                    for accel, acts in dups),
                        parent=dlg)
                    return  # keep the dialog open so the user can fix it
                self._save_keys({a: accels[a] for a, _l, _d, _g in KEY_ACTIONS})
            self._open_dialogs.discard(dlg)
            dlg.destroy()

        dialog.connect("response", _on_keys_response)
        dialog.show_all()

    # --- misc ---------------------------------------------------------------

    @staticmethod
    def _section(text):
        label = Gtk.Label(label=text)
        label.set_xalign(0)
        label.get_style_context().add_class("section")
        return label


def _nvm_alias_target(nvm_dir, name="default", _depth=0):
    """Resolve an nvm alias file, which may point at another alias."""
    if _depth > 4:
        return ""
    try:
        with open(os.path.join(nvm_dir, "alias", name)) as f:
            val = f.read().strip()
    except OSError:
        return ""
    if not val:
        return ""
    head = val.lstrip("v")
    if head[:1].isdigit():
        return head
    return _nvm_alias_target(nvm_dir, val, _depth + 1)  # lts/* or named alias


def _nvm_bin_dirs():
    """Node bin dir nvm would put on PATH, as plain path work.

    nvm is a shell function loaded from .bashrc, so a desktop launch never
    runs it: no node, and none of the CLIs installed through npm (codex,
    gemini). The default alias holds a version prefix ("20"), not a
    directory name, so match on version components — a string prefix would
    let "20" pick up v22.
    """
    nvm_dir = os.environ.get("NVM_DIR") or os.path.join(
        GLib.get_home_dir(), ".nvm")
    versions = os.path.join(nvm_dir, "versions", "node")
    try:
        installed = [d for d in os.listdir(versions) if d.startswith("v")]
    except OSError:
        return []

    def ver(name):
        out = []
        for bit in name.lstrip("v").split("."):
            try:
                out.append(int(bit))
            except ValueError:
                out.append(-1)
        return out

    installed.sort(key=ver)
    picked = None
    alias = _nvm_alias_target(nvm_dir)
    want = ver(alias) if alias else []
    if want:
        for name in reversed(installed):
            if ver(name)[:len(want)] == want:
                picked = name
                break
    if picked is None and installed:
        picked = installed[-1]
    if not picked:
        return []
    bin_dir = os.path.join(versions, picked, "bin")
    return [bin_dir] if os.path.isdir(bin_dir) else []


def _ensure_user_path():
    # Desktop launch gives a stripped PATH. +Command and AI tabs run
    # non-interactive sh (no .bashrc), so tools in ~/.local/bin (e.g.
    # screen.sh) are missing, and so is everything nvm exports from
    # .bashrc (node and the npm-installed agent CLIs).
    wanted = [os.path.join(GLib.get_home_dir(), ".local", "bin")]
    wanted += _nvm_bin_dirs()
    path = os.environ.get("PATH", "")
    have = path.split(":")
    add = [d for d in wanted if d not in have]
    if add:
        os.environ["PATH"] = ":".join(add) + (":" + path if path else "")


def _ensure_tmux_path():
    """Give an already-running tmux server our PATH additions too.

    AI tabs live in tmux sessions that outlive tabit on purpose, so the
    server may have been started by an older tabit holding the stripped
    desktop PATH. New sessions take the server's environment, not ours,
    so without this an agent CLI stays missing however often tabit is
    restarted. Merge what the server lacks instead of replacing its PATH:
    the server may have been started from a real terminal whose PATH is
    the richer one.
    """
    for sock in ((), TMUX_AI_SOCKET):
        # no server yet: the one tabit starts inherits our env
        line = "".join(_tmux_lines([*sock, "show-environment", "-g", "PATH"], 3)).strip()
        if not line.startswith("PATH="):
            continue
        server_path = line[len("PATH="):]
        have = server_path.split(":")
        add = [d for d in os.environ.get("PATH", "").split(":")
               if d and d not in have]
        if not add:
            continue
        merged = ":".join(add) + (":" + server_path if server_path else "")
        try:
            subprocess.run(["tmux", *sock, "set-environment", "-g", "PATH", merged],
                           capture_output=True, timeout=3)
        except (OSError, subprocess.SubprocessError):
            pass


def _uptime_s():
    """Seconds since boot, the clock /proc gives a process's start in."""
    try:
        with open("/proc/uptime") as f:
            return float(f.read().split()[0])
    except (OSError, ValueError, IndexError):
        return 0.0


# When this tabit (not the pid) started. A child it forks later starts at
# or after this, on the same clock, as /proc rounds both down alike.
_RUN_START_S = _uptime_s()
_CLK_TCK = os.sysconf("SC_CLK_TCK")


def _child_pids():
    """Pids of this process's children, from every thread."""
    pids = set()
    try:
        tasks = os.listdir("/proc/self/task")
    except OSError:
        return []
    for t in tasks:
        try:
            with open("/proc/self/task/%s/children" % t) as f:
                pids.update(int(x) for x in f.read().split())
        except (OSError, ValueError):
            pass
    return sorted(pids)


def _proc_state_start(pid):
    """(state letter, start in seconds since boot) of a process, or None."""
    try:
        with open("/proc/%d/stat" % pid) as f:
            st = f.read()
        rest = st[st.rfind(")") + 2:].split()
        return rest[0], int(rest[19]) / _CLK_TCK
    except (OSError, ValueError, IndexError):
        return None


def _reap_old_children(since=None, pids=None):
    """Wait for the exited children an earlier tabit started; gives how many.

    A restart execs tabit in place, so the processes the old one spawned
    (tab clients, screen, helpers) stay this pid's children. The new tabit
    never waits for them, and each one that exits stays a zombie: about 50
    per restart. Children this run started are left to whoever spawned
    them, which waits for them itself. pids limits it to those (for tests)."""
    since = _RUN_START_S if since is None else since
    n = 0
    for pid in _child_pids() if pids is None else pids:
        got = _proc_state_start(pid)
        if got and got[0] == "Z" and got[1] < since:
            try:
                if os.waitpid(pid, os.WNOHANG)[0] == pid:
                    n += 1
            except OSError:             # gone, or not ours after all: skip it
                pass
    return n


def _reap_tick(again):
    """_reap_old_children() for a GLib timer. A callback that raises is
    dropped for good, so a failure here only skips this round."""
    try:
        _reap_old_children()
    except Exception as e:
        print("[tabit] reaping old children: %r" % e, file=sys.stderr)
    return again


def _ensure_screen_sh():
    # write the bundled screen.sh out so the "screen" serial backend works
    # without anything in ~/.local/bin; rewrite only when it changed
    try:
        if os.path.isfile(SCREEN_SH_PATH):
            with open(SCREEN_SH_PATH) as f:
                if f.read() == SCREEN_SH:
                    return
        os.makedirs(CONFIG_DIR, exist_ok=True)
        with open(SCREEN_SH_PATH, "w") as f:
            f.write(SCREEN_SH)
        os.chmod(SCREEN_SH_PATH, 0o755)
    except OSError:
        pass  # serial "screen" will fail visibly if this could not be written


def _raise_request_path():
    return os.path.join(GLib.get_user_runtime_dir(), "tabit.raise")


def _request_existing_tabit_raise():
    """Signal the running instance to present() its window (no wmctrl needed)."""
    path = _raise_request_path()
    try:
        with open(path, "w") as f:
            f.write(str(time.time()))
        # Give the other process a moment to notice (it polls every 400ms)
        time.sleep(0.6)
        return True
    except OSError:
        return False


# Set by a running claude for the commands it starts. A tabit started from
# a claude terminal passed them on to every tab, and a claude in a tab then
# took itself for a child session and saved no transcript: its session could
# not be resumed or listed. Settings such as CLAUDE_CONFIG_DIR stay.
CLAUDE_SESSION_ENV = (
    "CLAUDECODE", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED", "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH", "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN", "CLAUDE_PID", "CLAUDE_EFFORT",
    "CLAUDE_PLUGIN_DATA", "AI_AGENT", "CODEX_COMPANION_SESSION_ID")


def _drop_claude_session_env(env=None):
    env = os.environ if env is None else env
    for name in CLAUDE_SESSION_ENV:
        env.pop(name, None)
    return env


def main():
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    GLib.set_prgname("tabit")
    _drop_claude_session_env()
    _ensure_user_path()
    _ensure_tmux_path()
    _ensure_screen_sh()

    # one instance is enough; the lock dies with the process
    lock = open(os.path.join(GLib.get_user_runtime_dir(), "tabit.lock"), "w")
    try:
        fcntl.lockf(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        # Re-clicking the launcher: ask the live instance to raise itself
        if _request_existing_tabit_raise():
            sys.exit(0)
        try:
            d = Gtk.MessageDialog(
                message_type=Gtk.MessageType.WARNING,
                buttons=Gtk.ButtonsType.OK,
                text="tabit is already running",
            )
            d.format_secondary_text(
                "Could not signal the existing process.\n"
                "If you do not see the window, end the old process and remove "
                "the lock, then start again:\n"
                "  killall -9 tabit 2>/dev/null; "
                "rm -f \"$XDG_RUNTIME_DIR/tabit.lock\""
            )
            d.run()
            d.destroy()
        except Exception:
            pass
        sys.exit("tabit is already running")

    # ask for the dark theme variant; the WM reads this to draw a dark
    # title bar (via the _GTK_THEME_VARIANT hint) instead of the pale one
    settings = Gtk.Settings.get_default()
    if settings is not None:
        settings.set_property("gtk-application-prefer-dark-theme", True)

    init_theme = Tabit._load_settings().get("theme", "tokyo-night")
    css = get_theme_css(init_theme)
    if isinstance(css, str):
        css = css.encode("utf-8")
    try:
        CSS_PROVIDER.load_from_data(css)
    except TypeError:
        CSS_PROVIDER.load_from_data(css.decode("utf-8") if isinstance(css, bytes) else css)
    Gtk.StyleContext.add_provider_for_screen(
        Gdk.Screen.get_default(), CSS_PROVIDER,
        Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)

    install_glib_dispatcher()
    try:
        try:
            win = Tabit()
            win.show_all()
            try:
                win.present()
            except Exception:
                pass
        except Exception as ex:
            try:
                d = Gtk.MessageDialog(
                    message_type=Gtk.MessageType.ERROR,
                    buttons=Gtk.ButtonsType.OK,
                    text="tabit failed to start",
                )
                d.format_secondary_text(f"{type(ex).__name__}: {ex}")
                d.run()
                d.destroy()
            except Exception:
                pass
            raise

        Gtk.main()
    finally:
        uninstall_glib_dispatcher()


if __name__ == "__main__":
    main()
