#!/usr/bin/env python3
"""Memory low: before systemd-oomd kills something, tabit puts idle AI tabs
to sleep, the one used longest ago first. A sleeping tab stays, and opening
it goes on with the same conversation."""
import json
import os
import sys
import tempfile
import types
import unittest
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT)

import gi
gi.require_version("Gtk", "3.0")
gi.require_version("Vte", "2.91")

import tabit  # noqa: E402

T = tabit.Tabit
SID = "11111111-2222-3333-4444-555555555555"


def argv(sid=SID):
    inner = T._ai_argv("claude", "/w", [f"--resume {sid}"] if sid else [])
    return T._ai_tmux_argv(inner, "ai-claude-w-1")


def row(name, status="idle", busy=0.0, sid=SID, **kw):
    r = types.SimpleNamespace(kind="term", term=object(), icon_name=tabit.ICON_AI_TMUX,
                              dead=False, agent_status=status, argv=argv(sid),
                              title_text=name, _last_busy=busy, _agent_hook_tx="")
    r.__dict__.update(kw)
    return r


class App:
    """The parts of Tabit the memory watch uses."""
    _ai_last_used = T._ai_last_used
    _ai_can_sleep = T._ai_can_sleep
    _ai_sleep_tick = T._ai_sleep_tick
    _ai_session_of = T._ai_session_of
    _ai_cli_path_of = T._ai_cli_path_of
    _ai_is_claude = staticmethod(T._ai_is_claude)
    _claude_session_saved = staticmethod(lambda p, s: T._claude_session_saved(p, s))

    def __init__(self, rows, on=True):
        self.rows = rows
        self.on = on
        self.slept = []
        self._mem_high = 0
        self._mem_wait = 0.0
        self._left_row = self._right_row = None

    def _session_rows(self):
        return self.rows

    def _load_settings(self):
        return {"ai_sleep_on_pressure": self.on}

    def _ai_sleep(self, r, _p):
        self.slept.append(r.title_text)
        r._asleep = True


class TestPressure(unittest.TestCase):

    def test_reads_full_avg10(self):
        text = ("some avg10=41.50 avg60=3.00 avg300=1.00 total=9\n"
                "full avg10=33.25 avg60=2.00 avg300=0.50 total=8\n")
        with mock.patch("builtins.open", mock.mock_open(read_data=text)):
            self.assertEqual(tabit._mem_pressure(), 33.25)

    def test_none_when_unreadable(self):
        with mock.patch("builtins.open", side_effect=OSError):
            self.assertIsNone(tabit._mem_pressure())


class TestWhoCanSleep(unittest.TestCase):

    def setUp(self):
        p = mock.patch.object(T, "_claude_session_saved", return_value=True)
        self.saved = p.start()
        self.addCleanup(p.stop)

    def can(self, r, app=None):
        return (app or App([r]))._ai_can_sleep(r)

    def test_an_idle_or_done_tab_that_resumes_its_session(self):
        self.assertTrue(self.can(row("a", "idle")))
        self.assertTrue(self.can(row("a", "ready")))

    def test_never_a_busy_one(self):
        for st in ("working", "blocked", "background", "unknown", None):
            self.assertFalse(self.can(row("a", st)), st)

    def test_never_the_one_on_screen(self):
        r = row("a")
        app = App([r])
        app._right_row = r
        self.assertFalse(self.can(r, app))

    def test_never_one_that_would_not_come_back(self):
        self.assertFalse(self.can(row("a", sid=None)))          # starts fresh
        r = row("a")
        r._agent_hook_tx = "/x/99999999-2222-3333-4444-555555555555.jsonl"
        self.assertFalse(self.can(r))       # in another session than it resumes
        self.saved.return_value = False
        self.assertFalse(self.can(row("a")))    # claude never saved it

    def test_not_twice_nor_a_dead_or_plain_tab(self):
        self.assertFalse(self.can(row("a", _asleep=True)))
        self.assertFalse(self.can(row("a", dead=True)))
        self.assertFalse(self.can(row("a", icon_name="utilities-terminal")))
        self.assertFalse(self.can(row("a", _respawn=("x",))))


class TestTick(unittest.TestCase):

    def setUp(self):
        p = mock.patch.object(T, "_claude_session_saved", return_value=True)
        p.start()
        self.addCleanup(p.stop)
        self.p = mock.patch.object(tabit, "_mem_pressure", return_value=60.0)
        self.pressure = self.p.start()
        self.addCleanup(self.p.stop)
        self.now = mock.patch.object(tabit.time, "monotonic", return_value=1000.0)
        self.clock = self.now.start()
        self.addCleanup(self.now.stop)

    def test_longest_idle_first_after_two_looks(self):
        app = App([row("new", busy=300), row("old", busy=100), row("mid", busy=200)])
        self.assertTrue(app._ai_sleep_tick())
        self.assertEqual(app.slept, [])                 # one look is not enough
        app._ai_sleep_tick()
        self.assertEqual(app.slept, ["old"])

    def test_one_then_a_wait(self):
        app = App([row("a", busy=1), row("b", busy=2)])
        for _ in range(4):
            app._ai_sleep_tick()
        self.assertEqual(app.slept, ["a"])
        self.clock.return_value = 1000.0 + tabit.AI_SLEEP_WAIT_SEC
        app._ai_sleep_tick()
        self.assertEqual(app.slept, ["a", "b"])

    def test_moderate_pressure_waits_full_cooldown(self):
        self.pressure.return_value = 25.0
        app = App([row("a", busy=1), row("b", busy=2)])
        app._ai_sleep_tick()
        app._ai_sleep_tick()
        self.assertEqual(app.slept, ["a"])
        self.clock.return_value = 1000.0 + tabit.AI_SLEEP_URGENT_WAIT_SEC
        app._ai_sleep_tick()
        self.assertEqual(app.slept, ["a"])
        self.clock.return_value = 1000.0 + tabit.AI_SLEEP_WAIT_SEC
        app._ai_sleep_tick()
        self.assertEqual(app.slept, ["a", "b"])

    def test_urgent_pressure_uses_short_cooldown(self):
        self.pressure.return_value = 45.0
        app = App([row("a", busy=1), row("b", busy=2), row("c", busy=3)])
        app._ai_sleep_tick()
        app._ai_sleep_tick()
        self.assertEqual(app.slept, ["a"])
        self.clock.return_value = 1000.0 + tabit.AI_SLEEP_URGENT_WAIT_SEC
        app._ai_sleep_tick()
        self.assertEqual(app.slept, ["a", "b"])
        self.clock.return_value = 1000.0 + 2 * tabit.AI_SLEEP_URGENT_WAIT_SEC
        app._ai_sleep_tick()
        self.assertEqual(app.slept, ["a", "b", "c"])

    def test_escalating_to_urgent_cuts_moderate_cooldown_short(self):
        self.pressure.return_value = 25.0
        app = App([row("a", busy=1), row("b", busy=2)])
        app._ai_sleep_tick()
        app._ai_sleep_tick()
        self.assertEqual(app.slept, ["a"])
        self.pressure.return_value = 40.0
        self.clock.return_value = 1000.0 + tabit.AI_SLEEP_URGENT_WAIT_SEC
        app._ai_sleep_tick()
        self.assertEqual(app.slept, ["a", "b"])

    def test_low_pressure_starts_the_count_again(self):
        app = App([row("a")])
        app._ai_sleep_tick()
        self.pressure.return_value = 5.0
        app._ai_sleep_tick()
        self.pressure.return_value = 60.0
        app._ai_sleep_tick()
        self.assertEqual(app.slept, [])

    def test_off_in_settings(self):
        app = App([row("a")], on=False)
        for _ in range(3):
            app._ai_sleep_tick()
        self.assertEqual(app.slept, [])

    def test_the_conversation_file_counts_as_use(self):
        d = tempfile.mkdtemp()
        self.addCleanup(__import__("shutil").rmtree, d, True)
        tx = os.path.join(d, SID + ".jsonl")
        open(tx, "w").close()
        os.utime(tx, (500, 500))
        app = App([row("talked", busy=100, _agent_hook_tx=tx), row("quiet", busy=200)])
        app._ai_sleep_tick()
        app._ai_sleep_tick()
        self.assertEqual(app.slept, ["quiet"])


class TestSleepAndWake(unittest.TestCase):

    def gtk_row(self):
        r = row("a")
        r.term = mock.Mock()
        r.subtitle = mock.Mock()
        r.dot = mock.Mock()
        r.sub_text = "~/w"
        r._live_tmux = "ai-claude-w-1"
        r.get_style_context = mock.Mock()
        return r

    def test_sleep_ends_the_tmux_session_and_the_tab_stays_asleep(self):
        app = mock.Mock()
        r = self.gtk_row()
        with mock.patch.object(tabit, "_tmux_kill_session") as kill:
            T._ai_sleep(app, r, 40.0)
        kill.assert_called_once_with("ai-claude-w-1")
        self.assertTrue(r._asleep)
        # its attach ends: child-exited marks it asleep, not exited
        app._ai_mark_asleep = lambda rr: T._ai_mark_asleep(app, rr)
        T._on_child_exited(app, None, 0, r)
        self.assertTrue(r.dead and r._asleep)
        r.subtitle.set_text.assert_called_with("💤 asleep to free memory · open to wake")
        app._set_agent_status.assert_called_with(r, "exited", notify=False)

    def test_wake_runs_its_own_command_again(self):
        app = mock.Mock()
        app._ai_cd_path.return_value = "/nonexistent-dir"
        app._agent_hook_key.return_value = None
        r = self.gtk_row()
        r._asleep = r.dead = True
        T._ai_wake(app, r)
        self.assertFalse(r._asleep or r.dead)
        app._spawn_term.assert_called_once_with(r, r.argv, tabit.GLib.get_home_dir())
        r.subtitle.set_text.assert_called_with("~/w")

    def test_wake_drops_what_the_hooks_wrote_before_it_slept(self):
        # a tmux tab keeps its hook key: the old "idle" would let a chat
        # line in before the new claude is up
        with tempfile.TemporaryDirectory() as d, mock.patch.object(tabit, "AGENT_HOOK_DIR", d):
            for name in ("ai-claude-w-1", "ai-claude-w-1.bg", "other"):
                open(os.path.join(d, name), "w").write("idle\n")
            app = mock.Mock()
            app._ai_cd_path.return_value = "/nonexistent-dir"
            app._agent_hook_key.return_value = "ai-claude-w-1"
            app._chat_cli_of.return_value = "claude"
            r = self.gtk_row()
            r._asleep = r.dead = True
            r._agent_hook_mtime = 5.0
            T._ai_wake(app, r)
            self.assertEqual(os.listdir(d), ["other"])
            self.assertEqual(r._agent_hook_mtime, 0)
            # Grok's hooks write the same file; Codex has none of its own there
            for cli, kept in (("grok", False), ("codex", True)):
                open(os.path.join(d, "ai-claude-w-1"), "w").write("idle\n")
                app._chat_cli_of.return_value = cli
                r._asleep = r.dead = True
                T._ai_wake(app, r)
                self.assertIs("ai-claude-w-1" in os.listdir(d), kept, cli)

    def test_a_woken_tab_is_not_up_until_its_hooks_say_so(self):
        # its screen still shows the old prompt, which reads as idle
        with tempfile.TemporaryDirectory() as d, mock.patch.object(tabit, "AGENT_HOOK_DIR", d):
            app = mock.Mock(_WAKE_GRACE=30, _WAKE_NO_HOOKS=8)
            app._agent_hook_key.return_value = "k"
            r = row("a")
            self.assertFalse(T._ai_waking(app, r))              # never woken
            r._woke_at = tabit.time.monotonic()
            app._chat_cli_of.return_value = "claude"
            self.assertTrue(T._ai_waking(app, r))
            open(os.path.join(d, "k"), "w").write("idle\n")    # its SessionStart hook ran
            self.assertFalse(T._ai_waking(app, r))
            app._chat_cli_of.return_value = "codex"             # no hooks: a few seconds
            self.assertTrue(T._ai_waking(app, r))
            r._woke_at -= 9
            self.assertFalse(T._ai_waking(app, r))
            app._chat_cli_of.return_value = "claude"            # hooks that never write
            os.unlink(os.path.join(d, "k"))
            self.assertTrue(T._ai_waking(app, r))
            r._woke_at -= 30
            self.assertFalse(T._ai_waking(app, r))

    def test_a_chat_line_while_it_goes_to_sleep_wakes_it_once_it_has(self):
        app = mock.Mock()
        r = self.gtk_row()
        r._asleep, r.dead, r.icon_name = True, False, "claude"
        app._tg_row_by_id.return_value = r
        app._remote_call = lambda fn, timeout=None: fn()
        with mock.patch.object(tabit, "_is_ai_icon", return_value=True):
            self.assertEqual(T._chat_tab_ops(app, "wake", "a"), (200, {"ok": True}))
            # not ready meanwhile: a chat line waits instead of being typed
            r.agent_status = "idle"
            self.assertEqual(T._chat_tab_hook(app, "a")["status"], "unknown")
            # woken a moment ago: idle reads as not up yet, but a menu it shows stays
            r._asleep = False
            app._ai_waking.return_value = True
            self.assertEqual(T._chat_tab_hook(app, "a")["status"], "unknown")
            r.agent_status = "blocked"
            app._term_tail_text.return_value = "a menu"
            self.assertEqual(T._chat_tab_hook(app, "a")["status"], "blocked")
            r._asleep, r.agent_status = True, "idle"
        app._ai_wake.assert_not_called()
        app._ai_mark_asleep = lambda rr: T._ai_mark_asleep(app, rr)
        T._on_child_exited(app, None, 0, r)
        app._ai_wake.assert_called_once_with(r)
        self.assertFalse(r._wake_on_exit)

    def test_the_phone_is_told_it_sleeps(self):
        r = row("a", _asleep=True, dead=True)
        self.assertIn("asleep", T._ai_row_trouble(r))
        self.assertIn("asleep", T._remote_tab_trouble(mock.Mock(), r))

    def test_mark_exited_and_wake_restores_tab(self):
        app = mock.Mock()
        app._ai_cd_path.return_value = "/nonexistent-dir"
        app._agent_hook_key.return_value = None
        r = self.gtk_row()
        T._ai_mark_exited(app, r)
        self.assertTrue(r.dead)
        self.assertIsNone(r.pid)
        r.subtitle.set_text.assert_called_with("exited")
        app._set_agent_status.assert_called_with(r, "exited", notify=False)
        T._ai_wake(app, r)
        self.assertFalse(r.dead or r._asleep)
        app._spawn_term.assert_called_once_with(r, r.argv, tabit.GLib.get_home_dir())


class TestSaved(unittest.TestCase):

    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        old = tabit.SESSIONS_FILE
        tabit.SESSIONS_FILE = os.path.join(d.name, "sessions.json")
        self.addCleanup(setattr, tabit, "SESSIONS_FILE", old)

    def test_a_sleeping_tab_is_saved_asleep_an_exited_one_not(self):
        rows = [types.SimpleNamespace(title_text=n, sub_text="", argv=["x"], icon_name="x",
                                      dead=True, _asleep=a) for n, a in (("s", True), ("e", False))]
        app = types.SimpleNamespace(_session_rows=lambda: rows, _term_cwd=lambda _r: None)
        T._save_sessions(app)
        with open(tabit.SESSIONS_FILE) as f:
            got = json.load(f)
        self.assertEqual([(e["label"], e.get("asleep")) for e in got], [("s", True)])

    def test_an_exited_ai_tab_is_saved_exited_while_plain_exited_tab_is_dropped(self):
        rows = [
            types.SimpleNamespace(title_text="ai-exited", sub_text="", argv=["x"],
                                  icon_name=tabit.ICON_AI_TMUX, dead=True, _asleep=False),
            types.SimpleNamespace(title_text="ai-asleep", sub_text="", argv=["x"],
                                  icon_name=tabit.ICON_AI_TMUX, dead=True, _asleep=True),
            types.SimpleNamespace(title_text="ai-young", sub_text="", argv=["x"],
                                  icon_name=tabit.ICON_AI_TMUX, dead=True, _asleep=False,
                                  _died_young=True),
            types.SimpleNamespace(title_text="plain-exited", sub_text="", argv=["bash"],
                                  icon_name="utilities-terminal", dead=True, _asleep=False),
        ]
        app = types.SimpleNamespace(_session_rows=lambda: rows, _term_cwd=lambda _r: None)
        T._save_sessions(app)
        with open(tabit.SESSIONS_FILE) as f:
            got = json.load(f)
        self.assertEqual(
            [(e["label"], e.get("asleep"), e.get("exited")) for e in got],
            [
                ("ai-exited", None, True),
                ("ai-asleep", True, None),
                ("ai-young", None, None),
            ],
        )


if __name__ == "__main__":
    unittest.main()
