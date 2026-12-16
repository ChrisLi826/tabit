#!/usr/bin/env python3
"""Kill tabit's own tmux on intentional single-tab close — never on exited or app quit."""
import os
import sys
import unittest
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT)

import gi
gi.require_version("Gtk", "3.0")
gi.require_version("Vte", "2.91")

from tabit import Tabit  # noqa: E402


class _FakeRow:
    def __init__(self, argv=None):
        self.argv = argv or []


class TestRowTmuxSession(unittest.TestCase):
    def test_plain_tmux_argv(self):
        row = _FakeRow(["tmux", "new-session", "-A", "-s", "conn-abc"])
        self.assertEqual(Tabit._row_tmux_session(Tabit, row), "conn-abc")

    def test_ai_wrapped_argv(self):
        argv = Tabit._ai_tmux_argv(
            ["/bin/sh", "-c", "cd /tmp; exec claude"], "ai-claude-tmp-abc123")
        row = _FakeRow(argv)
        self.assertEqual(
            Tabit._row_tmux_session(Tabit, row), "ai-claude-tmp-abc123")

    def test_non_tmux_shell(self):
        row = _FakeRow(["/bin/bash"])
        self.assertIsNone(Tabit._row_tmux_session(Tabit, row))


class TestKillRowTmuxSession(unittest.TestCase):
    def setUp(self):
        # Minimal stand-in: only the kill helper + shutdown flag.
        self.win = Tabit.__new__(Tabit)
        self.win._shutting_down = False
        self.rows = []                      # the other tabs open in tabit
        self.win._session_rows = lambda: self.rows
        # the socket probe is tested in test_tmux_socket.py
        p = mock.patch("tabit._tmux_sock",
                       lambda n: ["-L", "tabit"] if n.startswith("ai-") else [])
        p.start()
        self.addCleanup(p.stop)

    def test_kills_named_session(self):
        row = _FakeRow(["tmux", "attach-session", "-t", "ai-dev"])
        with mock.patch("tabit.subprocess.run") as run:
            Tabit._kill_row_tmux_session(self.win, row)
            run.assert_called_once()
            args = run.call_args[0][0]
            # "=ai-dev:" is the exact name: a bare "ai-dev" would hit "ai-dev2"
            self.assertEqual(args, ["tmux", "-L", "tabit", "kill-session", "-t", "=ai-dev:"])
        self.assertTrue(row._tmux_session_killed)

    def test_kills_the_session_the_tab_started_in(self):
        # the rename dialog changed argv for the next start only
        row = _FakeRow(["/bin/bash"])
        row._live_tmux = "ai-S"
        with mock.patch("tabit.subprocess.run") as run:
            Tabit._kill_row_tmux_session(self.win, row)
            self.assertEqual(run.call_args[0][0],
                             ["tmux", "-L", "tabit", "kill-session", "-t", "=ai-S:"])
        row = _FakeRow(["tmux", "new-session", "-A", "-s", "ai-S"])
        row._live_tmux = None               # started as a plain shell
        with mock.patch("tabit.subprocess.run") as run:
            Tabit._kill_row_tmux_session(self.win, row)
            run.assert_not_called()

    def test_keeps_a_session_another_tab_holds(self):
        row = _FakeRow(["tmux", "attach-session", "-t", "ai-dev"])
        self.rows = [row, _FakeRow(["tmux", "new-session", "-A", "-s", "ai-dev"])]
        with mock.patch("tabit.subprocess.run") as run:
            Tabit._kill_row_tmux_session(self.win, row)
            run.assert_not_called()
        self.rows = [row]                   # the last one: now it goes
        with mock.patch("tabit.subprocess.run") as run:
            Tabit._kill_row_tmux_session(self.win, row)
            run.assert_called_once()

    def test_idempotent_second_call(self):
        row = _FakeRow(["tmux", "attach-session", "-t", "ai-dev"])
        with mock.patch("tabit.subprocess.run") as run:
            Tabit._kill_row_tmux_session(self.win, row)
            Tabit._kill_row_tmux_session(self.win, row)
            self.assertEqual(run.call_count, 1)

    def test_a_command_with_remote_tmux_kills_nothing_here(self):
        # the tmux these talk to is on another host (or is just text)
        for cmd in ("ssh -t server tmux attach-session -t conn-prod",
                    "ssh -t server tmux new-session -A -s ai-work bash",
                    "echo kill-session -t conn-abc"):
            row = _FakeRow(["/bin/sh", "-c", cmd])
            with mock.patch("tabit.subprocess.run") as run:
                Tabit._kill_row_tmux_session(self.win, row)
                run.assert_not_called()

    def test_detaches_the_users_own_session(self):
        # a session tabit did not make for the tab is only detached
        for argv in (["tmux", "attach-session", "-t", "dev"],
                     ["tmux", "new-session", "-A", "-s", "work"]):
            row = _FakeRow(argv)
            with mock.patch("tabit.subprocess.run") as run:
                Tabit._kill_row_tmux_session(self.win, row)
                run.assert_not_called()
        row = _FakeRow(["/bin/bash"])
        row._live_tmux = "S"                # tmux typed into a shell tab
        with mock.patch("tabit.subprocess.run") as run:
            Tabit._kill_row_tmux_session(self.win, row)
            run.assert_not_called()

    def test_skips_during_app_shutdown(self):
        """Full app quit must leave sessions Attach-able after restart."""
        self.win._shutting_down = True
        row = _FakeRow(["tmux", "attach-session", "-t", "ai-keep-me"])
        with mock.patch("tabit.subprocess.run") as run:
            Tabit._kill_row_tmux_session(self.win, row)
            run.assert_not_called()
        self.assertFalse(getattr(row, "_tmux_session_killed", False))

    def test_skips_non_tmux_row(self):
        row = _FakeRow(["bash", "-l"])
        with mock.patch("tabit.subprocess.run") as run:
            Tabit._kill_row_tmux_session(self.win, row)
            run.assert_not_called()


class TestCloseVsExitedVsShutdownContract(unittest.TestCase):
    """Source-level: close kills; exited does not; quit never kills."""

    def _src(self):
        with open(os.path.join(ROOT, "tabit.py")) as f:
            return f.read()

    def _method_block(self, src, name):
        start = src.index(f"def {name}")
        end = src.index("\n    def ", start + 1)
        return src[start:end]

    def test_close_session_kills(self):
        block = self._method_block(self._src(), "_close_session")
        self.assertIn("self._kill_row_tmux_session(row)", block)

    def test_child_exited_does_not_kill(self):
        """Tab becoming exited must leave the tmux session for the user."""
        block = self._method_block(self._src(), "_on_child_exited")
        self.assertNotIn("_kill_row_tmux_session(", block)
        self.assertNotIn('["tmux", "kill-session"', block)
        self.assertIn("row.dead = True", block)

    def test_delete_event_sets_shutting_down_and_does_not_kill(self):
        src = self._src()
        self.assertIn("self._shutting_down = True", src)
        block = self._method_block(src, "_on_delete_event")
        self.assertNotIn("_kill_row_tmux_session(", block)
        self.assertNotIn('["tmux", "kill-session"', block)
        self.assertIn("_shutting_down = True", block)


class TestRetargetTmuxRows(unittest.TestCase):
    """A renamed session: tabs follow it, and nothing but the name changes."""

    def retarget(self, argv, old, new):
        win = Tabit.__new__(Tabit)
        row = _FakeRow(list(argv))
        win._session_rows = lambda: [row]
        win._save_sessions_soon = lambda: None
        Tabit._retarget_tmux_rows(win, old, new)
        return row.argv

    def test_plain_argv_changes_only_the_name(self):
        self.assertEqual(self.retarget(["tmux", "new-session", "-A", "-s", "tmux"], "tmux", "work"),
                         ["tmux", "new-session", "-A", "-s", "work"])

    def test_sh_c_string(self):
        self.assertEqual(self.retarget(["/bin/sh", "-c", "tmux attach-session -t old || true"], "old", "new"),
                         ["/bin/sh", "-c", "tmux attach-session -t new || true"])
        self.assertEqual(self.retarget(["/bin/sh", "-c", "tmux attach-session -t 'old'"], "old", "a b"),
                         ["/bin/sh", "-c", "tmux attach-session -t 'a b'"])
        self.assertEqual(self.retarget(["/bin/sh", "-c", "tmux attach-session -t old2"], "old", "new"),
                         ["/bin/sh", "-c", "tmux attach-session -t old2"])
        self.assertEqual(self.retarget(["/bin/sh", "-c", "tmux attach-session -t =old:"], "old", "new"),
                         ["/bin/sh", "-c", "tmux attach-session -t =new:"])

    def test_ai_wrapper_uses_exact_targets(self):
        argv = Tabit._ai_tmux_argv(["/bin/sh", "-c", "cd /tmp; exec claude"], "ai-a")
        self.assertIn("has-session -t =ai-a:", argv[2])
        self.assertIn("attach-session -t =ai-a:", argv[2])
        self.assertIn("new-session -d -s ai-a ", argv[2])
        self.assertEqual(Tabit._tmux_session_from_argv(argv), "ai-a")
        self.assertEqual(Tabit._tmux_session_from_argv(
            ["tmux", "attach-session", "-t", "=dev:"]), "dev")
        moved = self.retarget(argv, "ai-a", "ai-b")
        self.assertIn("attach-session -t =ai-b:", moved[2])
        self.assertNotIn("ai-a", moved[2])

    def test_live_session_follows_a_rename(self):
        win = Tabit.__new__(Tabit)
        row = _FakeRow(["/bin/bash"])
        row._live_tmux = "old"
        win._session_rows = lambda: [row]
        win._save_sessions_soon = lambda: None
        Tabit._retarget_tmux_rows(win, "old", "new")
        self.assertEqual(row._live_tmux, "new")


if __name__ == "__main__":
    unittest.main()
