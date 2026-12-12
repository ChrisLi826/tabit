#!/usr/bin/env python3
"""Memory-diet regressions: pipe GLib dispatcher, lazy WebKit preview,
bounded chat event memory + disk backfill, and tmux VTE scrollback cap.
"""
import json
import os
import re
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, ROOT)

import gi
gi.require_version("Gtk", "3.0")
gi.require_version("Vte", "2.91")
from gi.repository import GLib, Gtk  # noqa: E402

import tabit  # noqa: E402
import tabit_chat as tc  # noqa: E402


def _pump(ms=10):
    deadline = time.monotonic() + ms / 1000.0
    while Gtk.events_pending():
        Gtk.main_iteration()
    while time.monotonic() < deadline:
        while Gtk.events_pending():
            Gtk.main_iteration()
        time.sleep(0.005)


def _rwxp_pss_kb():
    tot = 0
    with open("/proc/self/smaps") as f:
        cur = False
        for line in f:
            m = re.match(
                r"^[0-9a-f]+-[0-9a-f]+\s+(\S+)\s+\S+\s+\S+\s+\d+\s*(.*)$",
                line)
            if m:
                cur = (not m.group(2).strip()) and ("x" in m.group(1))
            elif cur and line.startswith("Pss:"):
                tot += int(line.split()[1])
    return tot


class TestGlibDispatcher(unittest.TestCase):
    def setUp(self):
        self.disp = tabit.install_glib_dispatcher()

    def tearDown(self):
        tabit.uninstall_glib_dispatcher()

    def test_idle_timeout_cancel_and_exception(self):
        hits = []
        GLib.idle_add(lambda v: (hits.append(v), False)[1], "a")

        def cross():
            GLib.idle_add(lambda: (hits.append("thread"), False)[1])

        t = threading.Thread(target=cross)
        t.start()
        t.join()

        rep = []

        def repeat():
            rep.append(1)
            return len(rep) < 3

        GLib.timeout_add(10, repeat)
        cancelled = []
        cid = GLib.timeout_add_seconds(1, lambda: (cancelled.append(1), False)[1])
        self.assertTrue(GLib.source_remove(cid))

        orig_hook = sys.excepthook
        errs = []
        sys.excepthook = lambda et, ev, tb: errs.append((et, str(ev)))
        try:
            def boom():
                raise RuntimeError("expected test boom")

            GLib.idle_add(boom)
            deadline = time.monotonic() + 1.5
            while time.monotonic() < deadline and (
                    len(hits) < 2 or len(rep) < 3 or len(errs) < 1):
                _pump(20)
        finally:
            sys.excepthook = orig_hook

        self.assertIn("a", hits)
        self.assertIn("thread", hits)
        self.assertEqual(len(rep), 3)
        self.assertEqual(cancelled, [])
        self.assertEqual(errs, [(RuntimeError, "expected test boom")])

    def test_zero_rwxp_growth_across_thousands_of_idles(self):
        # Warm up once before measuring baseline.
        done = [0]
        GLib.idle_add(lambda: (done.__setitem__(0, 1), False)[1])
        _pump(20)
        before = _rwxp_pss_kb()

        count = [0]
        for _ in range(3000):
            GLib.idle_add(lambda: (count.__setitem__(0, count[0] + 1), False)[1])
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline and count[0] < 3000:
            _pump(20)
        self.assertEqual(count[0], 3000)
        after = _rwxp_pss_kb()
        self.assertLessEqual(after - before, 8)


class _FakeWidget:
    def __init__(self):
        self.parent = None
        self.destroyed = False
        self.no_show_all = False
        self.visible = False
        self.focused = False
        self.settings = _FakeSettings()
        self.uri = None
        self.html = None

    def get_parent(self):
        return self.parent

    def set_no_show_all(self, val):
        self.no_show_all = bool(val)

    def show_all(self):
        self.visible = True

    def hide(self):
        self.visible = False

    def grab_focus(self):
        self.focused = True

    def connect(self, *_a):
        return 1

    def get_settings(self):
        return self.settings

    def set_settings(self, s):
        self.settings = s

    def load_uri(self, u):
        self.uri = u

    def load_html(self, doc, _base):
        self.html = doc

    def destroy(self):
        self.destroyed = True


class _FakeSettings:
    def __init__(self):
        self.file_access = False

    def set_allow_file_access_from_file_urls(self, v):
        self.file_access = bool(v)


class _FakePaned:
    def __init__(self, source):
        self.child1 = source
        self.child2 = None
        self.pos = None

    def get_child1(self):
        return self.child1

    def pack2(self, widget, **_k):
        widget.parent = self
        self.child2 = widget

    def remove(self, widget):
        if self.child2 is widget:
            self.child2 = None
        widget.parent = None

    def get_allocated_width(self):
        return 800

    def set_position(self, p):
        self.pos = p


class _FakeBuf:
    def get_bounds(self):
        return 0, 0

    def get_text(self, *_a):
        return "# Title\n\nhello"


class TestLazyWebkitPreview(unittest.TestCase):
    def test_preview_webview_created_only_when_visible_and_destroyed_on_switch(self):
        created = []

        def make_wv():
            w = _FakeWidget()
            created.append(w)
            return w

        fake_wk = mock.Mock()
        fake_wk.WebView.side_effect = make_wv

        source = _FakeWidget()
        row_a = type("Row", (), {
            "kind": "note",
            "file_path": "/tmp/a.md",
            "buffer": _FakeBuf(),
            "view": _FakeWidget(),
            "webview": None,
            "content_paned": _FakePaned(source),
            "preview_on": False,
            "yaml_on": False,
            "_preview_pos_set": False,
            "preview_btn": None,
            "yaml_btn": None,
        })()
        other_row = type("Row", (), {"kind": "term"})()

        app = type("App", (), {
            "_left_row": row_a,
            "_right_row": None,
            "_split_on": False,
            "_restoring_sessions": False,
            "_session_rows": lambda s: [row_a, other_row],
            "_is_row_visible": tabit.Tabit._is_row_visible,
            "_ensure_note_webview": tabit.Tabit._ensure_note_webview,
            "_destroy_note_webview": tabit.Tabit._destroy_note_webview,
            "_sync_note_webviews": tabit.Tabit._sync_note_webviews,
            "_note_render_preview": tabit.Tabit._note_render_preview,
            "_note_set_preview": tabit.Tabit._note_set_preview,
            "_opens_full_width": lambda _s, _p: False,
            "_is_browser_page": lambda _s, _p: False,
            "_has_source": lambda _s, _p: True,
            "_md_to_html": lambda _s, t, _p: f"<p>{t}</p>",
            "_set_page_scripts": lambda _s, *_a: None,
            "_on_preview_policy": lambda *_a: False,
        })()

        with mock.patch.object(tabit, "HAS_WEBKIT", True), \
             mock.patch.object(tabit, "WebKit2", fake_wk):
            # Initial state: no WebView until preview is turned on.
            self.assertIsNone(row_a.webview)
            self.assertEqual(len(created), 0)

            tabit.Tabit._note_set_preview(app, row_a, True)
            self.assertEqual(len(created), 1)
            self.assertIs(row_a.webview, created[0])
            self.assertTrue(created[0].visible)

            # Switch away from note tab: WebView is destroyed, preview_on kept.
            app._left_row = other_row
            tabit.Tabit._sync_note_webviews(app)
            self.assertIsNone(row_a.webview)
            self.assertTrue(created[0].destroyed)
            self.assertTrue(row_a.preview_on)

            # Switch back to note tab: WebView is materialized again.
            app._left_row = row_a
            tabit.Tabit._sync_note_webviews(app)
            self.assertEqual(len(created), 2)
            self.assertIs(row_a.webview, created[1])

            # Turn preview off: WebView is destroyed.
            tabit.Tabit._note_set_preview(app, row_a, False)
            self.assertIsNone(row_a.webview)
            self.assertTrue(created[1].destroyed)


class TestBoundedChatEvents(unittest.TestCase):
    def test_memory_cap_and_disk_backfill(self):
        with tempfile.TemporaryDirectory() as tmp:
            mgr = tc.ChatManager(root=tmp)
            code, out = mgr.create({"cwd": tmp})
            self.assertEqual(code, 200)
            chat = mgr.get(out["chat"]["id"])
            total = tc.MEM_EVENTS + 150
            chat.emit({"t": "user", "text": "first question at seq 1"})
            chat.emit({"t": "tool", "name": "Write",
                       "detail": json.dumps({"file_path": "/tmp/early.py"})})
            chat.emit({"t": "done", "cost": 0.25})
            for i in range(4, total + 1):
                chat.emit({"t": "notice", "text": f"note {i}"})

            # Live instance trims in-memory events to MEM_EVENTS.
            self.assertEqual(len(chat.events), tc.MEM_EVENTS)
            self.assertEqual(chat.seq, total)
            self.assertEqual(chat.summary()["last"], "first question at seq 1")

            # Reload from disk into a fresh ChatManager.
            mgr2 = tc.ChatManager(root=tmp)
            reloaded = mgr2.chats[chat.id]
            self.assertEqual(len(reloaded.events), tc.MEM_EVENTS)
            self.assertEqual(reloaded.seq, total)
            self.assertEqual(reloaded.events[0]["seq"], total - tc.MEM_EVENTS + 1)

            # before() pulls older events cleanly from disk.
            oldest_mem = reloaded.events[0]["seq"]
            older = reloaded.before(oldest_mem, limit=100)
            self.assertEqual(len(older), 100)
            self.assertEqual(older[-1]["seq"], oldest_mem - 1)

            # quote(), library(), and summary() still see seq 1..3 on disk.
            q = reloaded.quote(1)
            self.assertIsNotNone(q)
            self.assertIn("first question", q["snip"])
            lib = reloaded.library()
            self.assertEqual(lib["turns"], 1)
            self.assertEqual([f["path"] for f in lib["files"]], ["/tmp/early.py"])
            self.assertEqual(reloaded.summary()["last"], "first question at seq 1")


class TestScrollbackPolicy(unittest.TestCase):
    def test_tmux_tabs_use_reduced_scrollback(self):
        fake = type("F", (), {
            "_ai_tmux_unwrap": tabit.Tabit._ai_tmux_unwrap,
            "_tmux_session_from_argv": staticmethod(
                tabit.Tabit._tmux_session_from_argv),
        })()
        self.assertEqual(
            tabit.Tabit._scrollback_lines_for_argv(fake, ["bash"]),
            tabit.PLAIN_SCROLLBACK_LINES)
        self.assertEqual(
            tabit.Tabit._scrollback_lines_for_argv(fake, ["ssh", "host"]),
            tabit.PLAIN_SCROLLBACK_LINES)
        self.assertEqual(
            tabit.Tabit._scrollback_lines_for_argv(
                fake, ["tmux", "attach", "-t", "ai-work"]),
            tabit.TMUX_SCROLLBACK_LINES)
        self.assertEqual(
            tabit.Tabit._scrollback_lines_for_argv(
                fake, ["/bin/sh", "-c", "tmux new-session -A -s ai-work 'claude'"]),
            tabit.TMUX_SCROLLBACK_LINES)


if __name__ == "__main__":
    unittest.main()
