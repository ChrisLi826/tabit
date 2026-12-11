#!/usr/bin/env python3
"""Claude AI tabs report their status through Claude Code hooks."""
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import types
import unittest
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT)

import gi
gi.require_version("Gtk", "3.0")
gi.require_version("Vte", "2.91")

import agent_status as as_  # noqa: E402
import tabit  # noqa: E402

T = tabit.Tabit
HOOKS = ["--settings", tabit.CLAUDE_HOOKS_FILE]


class TestHookArgv(unittest.TestCase):
    """Every claude in the command loads tabit's hooks, and a rebuild keeps one copy."""

    def test_claude_gets_the_hooks_file(self):
        argv = T._ai_argv("claude", "/tmp/x", ["--resume abc"])
        self.assertEqual(argv[2].count("--settings"), 2)   # the try and the exec
        self.assertIn(tabit.CLAUDE_HOOKS_FILE, argv[2])

    def test_other_cli_does_not(self):
        argv = T._ai_argv("codex", "/tmp/x", ["resume --last"])
        self.assertNotIn("--settings", argv[2])

    def test_round_trip_keeps_one_copy(self):
        for bypass in (False, True):
            argv = T._ai_argv("claude", "/tmp/x", ["--resume abc"], bypass=bypass)
            tries = T._ai_tries_of(argv[2])
            self.assertEqual(tries, ["--resume abc"])
            self.assertEqual(T._ai_argv("claude", "/tmp/x", tries, bypass=bypass), argv)

    def test_tmux_round_trip(self):
        inner = T._ai_argv("claude", "/tmp/x", [])
        argv = T._ai_tmux_argv(inner, "ai-claude-x-123456")
        self.assertEqual(T._ai_cli_path_of(argv), ("claude", "/tmp/x"))
        again = T._ai_argv_with_session(argv, "abc")
        self.assertEqual(again, T._ai_argv_with_session(again, "abc"))
        self.assertEqual(T._ai_tmux_unwrap(again)[0][2].count("--settings"), 2)


class TestHookCommand(unittest.TestCase):
    """The shell command a hook runs writes the state tabit reads."""

    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.dir = d.name
        self.tx = os.path.join(self.dir, "s.jsonl")
        with open(self.tx, "w") as f:
            f.write("x" * 10)
        self.hooks = tabit._claude_hooks_settings(self.dir)["hooks"]

    def run_hook(self, event, payload, env=None):
        cmd = self.hooks[event][0]["hooks"][0]["command"]
        e = {k: v for k, v in os.environ.items() if k not in ("TMUX", "TMUX_PANE")}
        e.update(env or {"TABIT_AGENT": "k1"})
        # dash where it is there: the /bin/sh of most systems, and stricter
        r = subprocess.run([shutil.which("dash") or "/bin/sh", "-c", cmd], input=json.dumps(
            payload, separators=(",", ":")), text=True, env=e, timeout=10)
        self.assertEqual(r.returncode, 0)

    def state(self, key="k1"):
        with open(os.path.join(self.dir, key)) as f:
            return f.read().split("\n")

    def test_tool_use_is_working(self):
        self.run_hook("PreToolUse", {"transcript_path": self.tx, "tool_name": "Bash"})
        self.assertEqual(self.state()[:3], ["working", self.tx, "10"])

    def test_a_question_is_blocked(self):
        for tool in ("AskUserQuestion", "ExitPlanMode"):
            self.run_hook("PreToolUse", {"transcript_path": self.tx, "tool_name": tool})
            self.assertEqual(self.state()[0], "blocked", tool)

    def test_each_prompt_brings_the_tabs_roster(self):
        # a second UserPromptSubmit command prints <key>.roster once per change:
        # unchanged prompts stay silent, and SessionStart clears the sent mark
        cmd = self.hooks["UserPromptSubmit"][0]["hooks"][1]["command"]
        start_cmd = self.hooks["SessionStart"][0]["hooks"][0]["command"]
        e = {k: v for k, v in os.environ.items() if k not in ("TMUX", "TMUX_PANE")}
        e["TABIT_AGENT"] = "k1"
        sh = shutil.which("dash") or "/bin/sh"
        r = subprocess.run([sh, "-c", cmd], input="{}", text=True, env=e, capture_output=True, timeout=10)
        self.assertEqual((r.returncode, r.stdout), (0, ""))            # no roster: nothing
        with open(os.path.join(self.dir, "k1.roster"), "w") as f:
            f.write('{"hookSpecificOutput": {}}')
        r = subprocess.run([sh, "-c", cmd], input="{}", text=True, env=e, capture_output=True, timeout=10)
        self.assertEqual((r.returncode, r.stdout), (0, '{"hookSpecificOutput": {}}'))
        # unchanged roster on the next prompt prints nothing
        r = subprocess.run([sh, "-c", cmd], input="{}", text=True, env=e, capture_output=True, timeout=10)
        self.assertEqual((r.returncode, r.stdout), (0, ""))
        # updated roster prints once again
        with open(os.path.join(self.dir, "k1.roster"), "w") as f:
            f.write('{"hookSpecificOutput": {"n": 2}}')
        r = subprocess.run([sh, "-c", cmd], input="{}", text=True, env=e, capture_output=True, timeout=10)
        self.assertEqual((r.returncode, r.stdout), (0, '{"hookSpecificOutput": {"n": 2}}'))
        # SessionStart clears .roster.sent so a fresh session sees the roster again
        subprocess.run([sh, "-c", start_cmd], input="{}", text=True, env=e, check=True, timeout=10)
        r = subprocess.run([sh, "-c", cmd], input="{}", text=True, env=e, capture_output=True, timeout=10)
        self.assertEqual((r.returncode, r.stdout), (0, '{"hookSpecificOutput": {"n": 2}}'))

    def test_compaction_is_not_the_end_of_a_turn(self):
        self.assertEqual(self.hooks["SessionStart"][0]["matcher"],
                         "startup|resume|clear")
        compact = self.hooks["SessionStart"][1]
        self.assertEqual(compact["matcher"], "compact")
        with open(os.path.join(self.dir, "k1"), "w") as f:
            f.write("working\n")
        sent = os.path.join(self.dir, "k1.roster.sent")
        roster = os.path.join(self.dir, "k1.roster")
        with open(sent, "w") as f:
            f.write('{"hookSpecificOutput": {}}')
        with open(roster, "w") as f:
            f.write('{"hookSpecificOutput": {}}')
        e = {k: v for k, v in os.environ.items() if k not in ("TMUX", "TMUX_PANE")}
        e["TABIT_AGENT"] = "k1"
        sh = shutil.which("dash") or "/bin/sh"
        subprocess.run([sh, "-c", compact["hooks"][0]["command"]], input="{}", text=True,
                       env=e, check=True, timeout=10)
        self.assertEqual(self.state()[0], "working")
        self.assertFalse(os.path.exists(sent))
        prompt_cmd = self.hooks["UserPromptSubmit"][0]["hooks"][1]["command"]
        r = subprocess.run([sh, "-c", prompt_cmd], input="{}", text=True, env=e, capture_output=True, timeout=10)
        self.assertEqual((r.returncode, r.stdout), (0, '{"hookSpecificOutput": {}}'))

    def test_events(self):
        for event, want in (("SessionStart", "idle"), ("UserPromptSubmit", "working"),
                            ("PermissionRequest", "blocked"), ("PostToolUse", "working"),
                            ("Stop", "idle"), ("StopFailure", "idle")):
            self.run_hook(event, {"transcript_path": self.tx})
            self.assertEqual(self.state()[0], want, event)

    # Claude Code 2.1.301: Stop lists the background tasks still running,
    # and every event from a sub-agent carries its agent_id
    RUNNING = [{"id": "a1", "type": "subagent", "status": "running",
                "description": "x", "agent_type": "general-purpose"}]

    def test_stop_with_a_subagent_running_is_background(self):
        for event in ("Stop", "StopFailure"):
            self.run_hook(event, {"transcript_path": self.tx,
                                  "background_tasks": self.RUNNING})
            self.assertEqual(self.state()[0], "background", event)

    def test_stop_keeps_what_still_runs_and_drops_it_when_nothing_does(self):
        bg = os.path.join(self.dir, "k1.bg")
        self.run_hook("Stop", {"transcript_path": self.tx, "background_tasks": self.RUNNING})
        with open(bg) as f:
            self.assertEqual(json.load(f)["background_tasks"], self.RUNNING)
        row = types.SimpleNamespace(argv=[], _agent_key="k1")
        with mock.patch.object(tabit, "AGENT_HOOK_DIR", self.dir):
            self.assertEqual(T._agent_hook_bg(row), ["subagent: x [general-purpose] (a1)"])
        self.run_hook("Stop", {"transcript_path": self.tx, "background_tasks": []})
        self.assertFalse(os.path.exists(bg))
        with mock.patch.object(tabit, "AGENT_HOOK_DIR", self.dir):
            self.assertEqual(T._agent_hook_bg(row), [])

    def test_a_new_session_or_prompt_drops_the_old_list(self):
        bg = os.path.join(self.dir, "k1.bg")
        for event in ("SessionStart", "UserPromptSubmit"):
            self.run_hook("Stop", {"transcript_path": self.tx, "background_tasks": self.RUNNING})
            self.assertTrue(os.path.exists(bg))
            self.run_hook(event, {"transcript_path": self.tx})
            self.assertFalse(os.path.exists(bg), event)

    def test_a_new_list_with_the_same_state_reaches_the_tooltip(self):
        # still background, but other work runs now: the tooltip follows
        img = mock.Mock()
        img.get_visible.return_value = True
        row = mock.Mock(agent_status="background", agent_status_lbl=img,
                        agent_status_glyph=None, _agent_bg=["shell: a (b1)"])
        row.get_tooltip_text.return_value = "tab · agent: old"
        app = mock.Mock(_agent_bg_tip=T._agent_bg_tip, _set_row_agent_tip=T._set_row_agent_tip)
        app._agent_hook_bg.return_value = ["shell: b (b2)"]
        T._set_agent_status(app, row, "background")
        tip = "↻ Replied — background work still running\n• shell: b (b2)"
        img.set_tooltip_text.assert_called_once_with(tip)
        row.set_tooltip_text.assert_called_once_with("tab · agent: " + tip)
        self.assertEqual(row._agent_bg, ["shell: b (b2)"])
        img.reset_mock()
        T._set_agent_status(app, row, "background")       # nothing new: nothing done
        img.set_tooltip_text.assert_not_called()
        app._notify_agent_status.assert_not_called()

    def test_a_shell_that_ended_no_longer_counts(self):
        # Claude Code can keep a lost shell as running; its output file,
        # which a live shell holds open, tells it has ended
        tasks = [{"id": "b1", "type": "shell", "status": "running", "command": "a"},
                 {"id": "b2", "type": "shell", "status": "running", "command": "b"},
                 {"id": "b3", "type": "shell", "status": "running", "command": "c"},
                 {"id": "a1", "type": "subagent", "status": "running"}]
        out = "/tmp/claude-1/x/s1/tasks/%s.output"
        found = lambda pat: [out % pat.rsplit("/", 1)[1][:-7]] if "b3" not in pat else []
        with mock.patch.object(tabit.glob, "glob", side_effect=found), \
                mock.patch.object(tabit, "_claude_live_outputs", return_value={out % "b1"}):
            got = tabit._bg_tasks_alive(tasks, "s1")
        # b2 ended; b3 has no file to tell by, a sub-agent none at all
        self.assertEqual([t["id"] for t in got], ["b1", "b3", "a1"])
        # a monitor holds no file of its own: it always counts
        mon = [{"id": "m1", "type": "monitor", "status": "running", "command": "x"}]
        with mock.patch.object(tabit, "_claude_live_outputs") as scan, \
                mock.patch.object(tabit.glob, "glob", return_value=["/f"]):
            self.assertEqual(tabit._bg_tasks_alive(tasks[3:], "s1"), tasks[3:])
            self.assertEqual(tabit._bg_tasks_alive(mon, "s1"), mon)
            scan.assert_not_called()                # nothing to look up

    def test_an_artifact_comment_watch_is_no_work(self):
        watch = {"id": "s1", "type": "monitor", "status": "running",
                 "description": "live updates for artifact https://claude.ai/artifact/X"
                                " (re-armed on session resume)"}
        work = {"id": "a1", "type": "subagent", "status": "running", "description": "x"}
        self.assertEqual(tabit._bg_tasks_alive([watch], "s"), [])
        self.assertEqual(tabit._bg_tasks_alive([watch, work], "s"), [work])

    def test_background_with_all_ended_is_idle(self):
        self.run_hook("Stop", {"transcript_path": self.tx, "session_id": "s1",
                               "background_tasks": [{"id": "b1", "type": "shell",
                                                     "status": "running"}]})
        row = types.SimpleNamespace(argv=[], _agent_key="k1")
        with mock.patch.object(tabit, "AGENT_HOOK_DIR", self.dir), \
                mock.patch.object(tabit.glob, "glob", return_value=["/tmp/claude-1/x/s1/tasks/b1.output"]):
            with mock.patch.object(tabit, "_claude_live_outputs", return_value=set()):
                self.assertEqual(T._agent_hook_raw(row), "idle")
                self.assertEqual(T._agent_hook_bg(row), [])
            with mock.patch.object(tabit, "_claude_live_outputs",
                                   return_value={"/tmp/claude-1/x/s1/tasks/b1.output"}):
                self.assertEqual(T._agent_hook_raw(row), "background")
            os.remove(os.path.join(self.dir, "k1.bg"))      # a claude before that hook
            self.assertEqual(T._agent_hook_raw(row), "background")

    def test_task_lines(self):
        long = "x" * 100
        self.assertEqual(tabit._bg_task_lines([
            {"id": "b1", "type": "shell", "status": "running", "description": "wait",
             "command": "sleep 9"},
            {"id": "b2", "type": "shell", "status": "running", "command": "sleep  9\n"},
            {"id": "b3", "type": "shell", "status": "completed", "description": "done"},
            {"id": "m1", "type": "monitor", "status": "running", "description": long},
            {"id": "z", "type": "subagent", "status": "running"},
            {"id": "y", "type": "subagent", "status": "running", "agent_type": "Explore"},
            {"id": None, "type": "shell", "status": "running", "command": "ls"},
            "junk"]),
            ["shell: wait (b1)", "shell: sleep 9 (b2)",
             "monitor: " + "x" * 79 + "… (m1)", "subagent (z)", "subagent (y)",
             "shell: ls (?)"])
        self.assertEqual(tabit._bg_task_lines(None), [])

    def test_tcp_listen_ports_parses_listen_only(self):
        tcp = ("  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt uid timeout inode\n"
               "   0: 00000000:4A07 00000000:0000 0A 00000000:00000000 00:00000000 0 1000 0 1199539875\n"
               "   1: 0100007F:B497 0100007F:9999 01 00000000:00000000 00:00000000 0 1000 0 1172357660\n"
               "   2: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 0 1000 0 0\n")
        orig_open = open
        def fake_open(p, *a, **k):
            if p == "/proc/net/tcp":
                return io.StringIO(tcp)
            if p == "/proc/net/tcp6":
                return io.StringIO("")
            return orig_open(p, *a, **k)
        with mock.patch("builtins.open", side_effect=fake_open):
            self.assertEqual(tabit._tcp_listen_ports(), {"1199539875": 18951})

    def test_listening_server_is_not_background_but_still_listed(self):
        srv = {"id": "bmar1hlfa", "type": "shell", "status": "running",
               "description": "Run fwserve on 18951", "command": "python3 fwserve.py 18951"}
        job = {"id": "bwezsl63l", "type": "shell", "status": "running",
               "description": "Query events", "command": "python3 query.py"}
        out_srv = "/tmp/claude-1/x/s1/tasks/bmar1hlfa.output"
        out_job = "/tmp/claude-1/x/s1/tasks/bwezsl63l.output"
        self.run_hook("Stop", {"transcript_path": self.tx, "session_id": "s1",
                               "background_tasks": [srv]})
        row = types.SimpleNamespace(argv=[], _agent_key="k1")
        with mock.patch.object(tabit, "AGENT_HOOK_DIR", self.dir), \
                mock.patch.object(tabit.glob, "glob", side_effect=lambda p: (
                    [out_srv] if "bmar1hlfa" in p else [out_job] if "bwezsl63l" in p else [])), \
                mock.patch.object(tabit, "_claude_live_outputs", return_value={out_srv, out_job}), \
                mock.patch.object(tabit, "_claude_serving_outputs", return_value={out_srv: [18951]}):
            self.assertEqual(T._agent_hook_raw(row), "idle")
            items = T._agent_hook_bg_items(row)
            self.assertEqual(len(items), 1)
            self.assertTrue(items[0]["server"])
            self.assertEqual(items[0]["ports"], [18951])
            self.assertTrue(items[0]["stoppable"])
            got = tabit._bg_tasks_alive([srv, job], "s1")
            self.assertEqual([t["id"] for t in got], ["bwezsl63l"])

    def test_stop_bg_task_signals_writer_only_and_validates(self):
        self.assertEqual(tabit._stop_bg_task("s1", "../bad")[0], 400)
        with mock.patch.object(tabit.glob, "glob", return_value=[]):
            self.assertEqual(tabit._stop_bg_task("s1", "b1")[0], 404)
        out = "/tmp/claude-1/x/s1/tasks/b1.output"
        with mock.patch.object(tabit.glob, "glob", return_value=[out]), \
                mock.patch.object(tabit, "_claude_output_writer_pids", return_value={4242}), \
                mock.patch.object(tabit.os, "kill") as kill_fn, \
                mock.patch.object(tabit.threading, "Thread", return_value=mock.Mock()):
            code, body = tabit._stop_bg_task("s1", "b1")
        self.assertEqual(code, 200)
        self.assertEqual(body["stopped"], [4242])
        kill_fn.assert_called_once_with(4242, tabit.signal.SIGTERM)

    def test_output_writer_pids_skips_protected_processes_and_self(self):
        out = "/tmp/claude-1/x/s1/tasks/b1.output"
        me = os.getpid()
        fd_map = {str(me): ["1"], "100": ["1"], "101": ["1"], "102": ["3"]}
        comm_map = {"100": "claude\n", "101": "python3\n", "102": "python3\n"}
        orig_open = open
        def fake_open(p, *a, **k):
            for pid, val in comm_map.items():
                if p == f"/proc/{pid}/comm":
                    return io.StringIO(val)
                if p == f"/proc/{pid}/fdinfo/1":
                    return io.StringIO("flags:\t0100001\n")
                if p == f"/proc/{pid}/fdinfo/3":
                    return io.StringIO("flags:\t0100000\n")     # O_RDONLY: reader only
            return orig_open(p, *a, **k)
        with mock.patch.object(tabit.os, "listdir",
                               side_effect=lambda d: [str(me), "100", "101", "102"] if d == "/proc"
                               else fd_map.get(d.split("/")[2], [])), \
                mock.patch.object(tabit.os, "readlink", return_value=out), \
                mock.patch("builtins.open", side_effect=fake_open):
            self.assertEqual(tabit._claude_output_writer_pids(out), {101})

    def test_claude_bg_panel_match_and_prompt_empty(self):
        empty_box = [
            "────────────────────────",
            "\x1b[39m❯\xa0\x1b[2mpush\x1b[0m \x1b[2m上去\x1b[0m",
            "────────────────────────",
        ]
        self.assertTrue(tabit._claude_prompt_empty(empty_box))
        draft_box = [
            "────────────────────────",
            "\x1b[39m❯\xa0actual draft text",
            "────────────────────────",
        ]
        self.assertFalse(tabit._claude_prompt_empty(draft_box))
        pill_screen = [
            "────────────────────────",
            "  ◆ Opus 5.5",
            "  ⏵⏵ bypass · 1 shell · enter to view",
        ]
        m_pill = tabit._claude_bg_panel_match(pill_screen, ["sleep 60"])
        self.assertFalse(m_pill["open"])
        self.assertTrue(m_pill["pill_selected"])
        detail_screen = [
            "────────────────────────",
            "  Wait 60 seconds in the background",
            "  shell",
            "  Status:   running",
            "  Command:  sleep 60",
            "  ← to go back · x to stop · Enter/Space to close · Esc to close",
        ]
        m_detail = tabit._claude_bg_panel_match(detail_screen, ["Wait 60 seconds", "sleep 60"])
        self.assertEqual(m_detail["open"], True)
        self.assertEqual(m_detail["kill_key"], "x")
        self.assertTrue(m_detail["selected_matches"])
        m_miss = tabit._claude_bg_panel_match(detail_screen, ["other command"])
        self.assertFalse(m_miss["selected_matches"])
        scrollback_detail = [
            "❯ 請用 Bash 工具（run_in_background: true）在背景執行 other thing",
            "● 已啟動背景 sleep 120",
            "────────────────────────────────────────",
            "  Wait two minutes in the background",
            "  shell",
            "  Status:   running",
            "  Command:  sleep 120",
            "  ← to go back · x to stop · Enter/Space to close · Esc to close",
        ]
        m_sb_detail = tabit._claude_bg_panel_match(
            scrollback_detail, ["Wait two minutes in the background", "sleep 120"])
        self.assertTrue(m_sb_detail["open"])
        self.assertFalse(m_sb_detail["in_list"])
        self.assertEqual(m_sb_detail["kill_key"], "x")
        self.assertTrue(m_sb_detail["selected_matches"])
        detail_with_output_rule = [
            "❯ old unrelated prompt",
            "────────────────────────────────────────",
            "  Wait two minutes in the background",
            "  shell",
            "  Status:   running",
            "  Command:  sleep 120",
            "  Output",
            "  ────────────────────",
            "  ready",
            "  ← to go back · x to stop · Enter/Space to close · Esc to close",
        ]
        m_out_rule = tabit._claude_bg_panel_match(
            detail_with_output_rule, ["Wait two minutes in the background", "sleep 120"])
        self.assertTrue(m_out_rule["open"])
        self.assertFalse(m_out_rule["in_list"])
        self.assertTrue(m_out_rule["selected_matches"])
        list_with_scrollback = [
            "❯ old unrelated prompt",
            "────────────────────────────────────────",
            "  Background tasks",
            "  ❯ sleep 120 (shell)",
            "    fwserve.py (shell)",
            "  ↑/↓ to select · Enter to view · x to stop · Esc to close",
        ]
        m_list_sb = tabit._claude_bg_panel_match(list_with_scrollback, ["sleep 120"])
        self.assertTrue(m_list_sb["open"])
        self.assertTrue(m_list_sb["in_list"])
        self.assertTrue(m_list_sb["selected_matches"])
        for pill in ("  ⏵⏵ bypass · 1 shell · enter to…", "  ⏵⏵ bypass · 1 shell · enter t…"):
            m_narrow = tabit._claude_bg_panel_match(["────────", pill], ["sleep 120"])
            self.assertFalse(m_narrow["open"])
            self.assertTrue(m_narrow["pill_selected"])
        closed_with_scrollback = [
            "● Checked Background tasks panel earlier (Esc to close)",
            "────────────────────────────────────────",
            "❯ ",
            "────────────────────────────────────────",
            "  ◆ Opus 5.5",
            "  ⏵⏵ bypass · 1 shell · ↓ to man…",
        ]
        m_closed = tabit._claude_bg_panel_match(closed_with_scrollback, ["sleep 120"])
        self.assertFalse(m_closed["open"])
        self.assertFalse(m_closed["pill_selected"])

    def test_chat_tab_ops_bg_stop_schedules_valid_poll_method(self):
        self.run_hook("Stop", {"transcript_path": self.tx, "session_id": "s1",
                               "background_tasks": [{"id": "b1", "type": "shell", "status": "running"}]})
        row = types.SimpleNamespace(icon_name="tabit-ai-tmux", argv=[], _agent_key="k1",
                                    dead=False, _asleep=False, agent_status="background")
        app = mock.Mock(_tg_row_by_id=lambda _id: row,
                        _ai_tmux_unwrap=T._ai_tmux_unwrap,
                        _agent_hook_key=T._agent_hook_key,
                        _agent_hook_bg_meta=T._agent_hook_bg_meta,
                        _agent_hook_bg_stop=T._agent_hook_bg_stop,
                        _remote_call=lambda fn, timeout=10: fn(),
                        _poll_ai_agent_statuses=mock.Mock())
        with mock.patch.object(tabit, "AGENT_HOOK_DIR", self.dir), \
                mock.patch.object(tabit, "_stop_bg_task", return_value=(200, {"ok": True})), \
                mock.patch.object(tabit.GLib, "idle_add", side_effect=lambda fn: fn()):
            code, body = T._chat_tab_ops(app, "bg_stop", "tab1", {"task_id": "b1"})
        self.assertEqual((code, body), (200, {"ok": True}))
        app._poll_ai_agent_statuses.assert_called_once()

    def test_stop_with_a_shell_or_monitor_running_is_background(self):
        # Claude Code 2.1.318: a shell or a monitor it started wakes it again too
        for kind in ("shell", "monitor"):
            tasks = [{"id": "b1", "type": kind, "status": "running", "description": "x"}]
            self.run_hook("Stop", {"transcript_path": self.tx, "background_tasks": tasks})
            self.assertEqual(self.state()[0], "background", kind)

    def test_stop_with_nothing_running_is_idle(self):
        done = [{"id": "b1", "type": "shell", "status": "completed"}]
        other = [{"id": "d1", "type": "dream", "status": "running"}]
        for tasks in ([], done, other):
            self.run_hook("Stop", {"transcript_path": self.tx, "background_tasks": tasks})
            self.assertEqual(self.state()[0], "idle", tasks)

    def test_subagent_tool_use_leaves_the_state(self):
        self.run_hook("Stop", {"transcript_path": self.tx, "background_tasks": self.RUNNING})
        for event in ("PreToolUse", "PostToolUse", "PostToolUseFailure"):
            self.run_hook(event, {"transcript_path": self.tx, "tool_name": "Bash",
                                  "agent_id": "a1"})
            self.assertEqual(self.state()[0], "background", event)

    def test_subagent_asks_then_goes_back(self):
        for before, event, payload in (
                ("background", "Stop", {"background_tasks": self.RUNNING}),
                ("working", "UserPromptSubmit", {})):
            self.run_hook(event, {"transcript_path": self.tx, **payload})
            self.run_hook("PermissionRequest", {"transcript_path": self.tx, "agent_id": "a1"})
            self.assertEqual(self.state()[0], "blocked", before)
            self.run_hook("PostToolUse", {"transcript_path": self.tx, "agent_id": "a1"})
            self.assertEqual(self.state()[0], before)

    def test_another_subagent_does_not_answer(self):
        self.run_hook("Stop", {"transcript_path": self.tx, "background_tasks": self.RUNNING})
        self.run_hook("PermissionRequest", {"transcript_path": self.tx, "agent_id": "a1"})
        self.run_hook("PostToolUse", {"transcript_path": self.tx, "agent_id": "a2"})
        self.assertEqual(self.state()[0], "blocked")
        self.run_hook("PostToolUse", {"transcript_path": self.tx, "agent_id": "a1"})
        self.assertEqual(self.state()[0], "background")

    def test_subagent_asks_with_no_state_yet(self):
        self.run_hook("PermissionRequest", {"transcript_path": self.tx, "agent_id": "a1"})
        self.assertEqual(self.state()[:5:3], ["blocked", "background"])

    def test_subagent_does_not_undo_the_main_agent_asking(self):
        self.run_hook("PermissionRequest", {"transcript_path": self.tx})
        self.run_hook("PostToolUse", {"transcript_path": self.tx, "agent_id": "a1"})
        self.assertEqual(self.state()[0], "blocked")

    def ask(self, agent=None):
        self.run_hook("PermissionRequest", {"transcript_path": self.tx,
                                            **({"agent_id": agent} if agent else {})})

    def tool_end(self, agent=None):
        self.run_hook("PostToolUse", {"transcript_path": self.tx,
                                      **({"agent_id": agent} if agent else {})})

    def test_stop_keeps_a_subagent_asking(self):
        self.run_hook("UserPromptSubmit", {"transcript_path": self.tx})
        self.ask("a1")
        self.run_hook("Stop", {"transcript_path": self.tx, "background_tasks": self.RUNNING})
        self.assertEqual(self.state()[0:5:3] + [self.state()[4]],
                         ["blocked", "background", "a1"])
        self.tool_end("a1")
        self.assertEqual(self.state()[0], "background")

    def test_two_subagents_ask_at_once(self):
        self.run_hook("Stop", {"transcript_path": self.tx, "background_tasks": self.RUNNING})
        self.ask("a1")
        self.ask("a2")
        self.assertEqual(self.state()[4], "a1 a2")
        self.tool_end("a2")
        self.assertEqual((self.state()[0], self.state()[4]), ("blocked", "a1"))
        self.tool_end("a1")
        self.assertEqual(self.state()[0], "background")

    def test_main_agent_works_on_while_a_subagent_asks(self):
        self.run_hook("UserPromptSubmit", {"transcript_path": self.tx})
        self.ask("a1")
        self.tool_end()                 # the main agent's own tool
        self.assertEqual(self.state()[0:5:3], ["blocked", "working"])
        self.tool_end("a1")
        self.assertEqual(self.state()[0], "working")

    def test_main_and_subagent_both_ask(self):
        self.run_hook("UserPromptSubmit", {"transcript_path": self.tx})
        self.ask()                      # the main agent asks first
        self.ask("a1")
        self.tool_end("a1")             # the sub-agent is answered first
        self.assertEqual(self.state()[0], "blocked")   # the main one still asks
        self.tool_end()
        self.assertEqual(self.state()[0], "working")

    def test_subagent_then_main_agent_ask(self):
        self.run_hook("UserPromptSubmit", {"transcript_path": self.tx})
        self.ask("a1")
        self.ask()                      # the main agent asks after it
        self.tool_end("a1")
        self.assertEqual(self.state()[0], "blocked")   # the main one still asks
        self.tool_end()
        self.assertEqual(self.state()[0], "working")

    def test_a_typed_prompt_starts_afresh(self):
        self.ask("a1")                  # denied: no tool end ever comes
        self.run_hook("UserPromptSubmit", {"transcript_path": self.tx})
        self.assertEqual(self.state()[0:5:3] + [self.state()[4]], ["working", "", ""])

    def test_no_key_writes_nothing(self):
        self.run_hook("Stop", {"transcript_path": self.tx}, env={"TABIT_AGENT": ""})
        self.assertEqual(os.listdir(self.dir), ["s.jsonl"])


class TestHookRaw(unittest.TestCase):
    """Reading a state file, and seeing an Esc or a No in the transcript."""

    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.dir = d.name
        old = tabit.AGENT_HOOK_DIR
        tabit.AGENT_HOOK_DIR = self.dir
        self.addCleanup(setattr, tabit, "AGENT_HOOK_DIR", old)
        self.tx = os.path.join(self.dir, "s.jsonl")
        self.row = types.SimpleNamespace(_agent_key="k1", argv=["claude"])

    def write(self, state, before=b"", after=b""):
        with open(self.tx, "wb") as f:
            f.write(before)
        with open(os.path.join(self.dir, "k1"), "w") as f:
            f.write(f"{state}\n{self.tx}\n{len(before)}\n")
        with open(self.tx, "ab") as f:
            f.write(after)

    def raw(self):
        return T._agent_hook_raw(self.row)

    def test_no_file_means_no_hook(self):
        self.assertIsNone(self.raw())

    def test_plain_states(self):
        for s in ("working", "blocked", "idle", "background"):
            self.write(s)
            self.assertEqual(self.raw(), s)

    def test_esc_after_background_is_idle(self):
        # the sub-agents are done, claude went on and was stopped: no hook
        marker = b'{"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}\n'
        self.write("background", after=marker)
        self.assertEqual(self.raw(), "idle")

    def test_esc_before_background_does_not_count(self):
        marker = b'{"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}\n'
        self.write("background", before=marker)
        self.assertEqual(self.raw(), "background")

    def test_esc_after_the_event_is_idle(self):
        marker = b'{"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}\n'
        self.write("working", after=marker)
        self.assertEqual(self.raw(), "idle")
        self.write("blocked", after=marker.replace(b"user]", b"user for tool use]"))
        self.assertEqual(self.raw(), "idle")

    def test_old_esc_before_the_event_does_not_count(self):
        marker = b'{"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}\n'
        self.write("working", before=marker, after=b'{"type":"assistant"}\n')
        self.assertEqual(self.raw(), "working")

    def test_quoted_marker_does_not_count(self):
        quoted = b'{"type":"user","content":"\\"text\\":\\"[Request interrupted by user]\\""}\n'
        self.write("working", after=quoted)
        self.assertEqual(self.raw(), "working")

    def test_tmux_tab_key_is_its_session(self):
        inner = T._ai_argv("claude", "/tmp/x", [])
        row = types.SimpleNamespace(argv=T._ai_tmux_argv(inner, "ai-claude-x-1"))
        self.assertEqual(T._agent_hook_key(row), "ai-claude-x-1")


class TestHookBeatsScreen(unittest.TestCase):
    """With a hook state the screen only decides an Esc that left no trace."""

    # Claude Code v2.1.300 screens, while thinking and after an early Esc
    FOOT = ("─" * 40 + "\n❯ {}\n" + "─" * 40 + "\n"
            "  ◆ Haiku 5.5 │ ░░░░░░░░░░ 0% 1M │ $0.00\n  w2\n"
            "  ⏵⏵ bypass permissions on (shift+tab to cycle) · ← for agents\n")
    BUSY = "❯ Write an essay.\n· Simmering… (2s · thinking)\n" + FOOT.format("")
    # past a minute the timer reads "1m 5s"
    BUSY_LONG = ("❯ Write an essay.\n✻ Moonwalking… (1m 5s · ↓ 2.2k tokens · thinking)\n"
                 + FOOT.format(""))
    # claude asks: the busy line is not on screen
    ASKING = ("● Bash(mkdir newdir)\n  ⎿  Waiting…\n Do you want to proceed?\n"
              " ❯ 1. Yes\n   2. No\n")
    QUIET = "\n" + FOOT.format("Write an essay.")
    # Claude Code 2.1.301: the permission dialog, as a sub-agent's shows too
    DIALOG = ("● Bash(touch /tmp/t)\n  ⎿  Waiting…\n\n Bash command\n  touch /tmp/t\n"
              " Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and always allow access"
              " to /tmp from this project\n   3. No\n\n Esc to cancel · Tab to amend\n")
    # idle screens a loose "blocked" pattern took for a question
    NOT_ASKING = (
        "\n" + FOOT.replace("bypass permissions on", "accept edits on").format(""),
        "● Two agents still run. Do you want to merge once they finish?\n\n"
        + FOOT.format(""))
    # v2.1.301 drops the busy line while the reply text streams in
    STREAMING = ("● The Cat\n\n  One\n\n  At the end of the lane, an old bookshop.\n\n\n"
                 + FOOT.format(""))

    def run_update(self, state, screen, esc_age=None, event_age=10.0, pty_age=None,
                   scrolled=False, back="", busy_age=None, argv=None, seen_age=None):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        old = tabit.AGENT_HOOK_DIR
        tabit.AGENT_HOOK_DIR = d.name
        self.addCleanup(setattr, tabit, "AGENT_HOOK_DIR", old)
        path = os.path.join(d.name, "k1")
        with open(path, "w") as f:
            f.write(f"{state}\n\n0\n{back}\n")
        t = time.time() - event_age
        os.utime(path, (t, t))
        import agent_status as as_
        got = []
        row = types.SimpleNamespace(
            icon_name=tabit.ICON_AI, _agent_key="k1",
            argv=["claude"] if argv is None else argv, dead=False,
            term=object(), agent_status="idle", _agent_episode=as_.Episode(
                last_pty=0.0 if pty_age is None else time.time() - pty_age),
            _agent_display=as_.Display(ui="idle"), get_parent=lambda: object(),
            # Esc or Ctrl+C pressed in tabit that long ago
            _agent_esc_at=None if esc_age is None else time.time() - esc_age,
            _agent_hook_busy_at=None if busy_age is None else time.time() - busy_age,
            _agent_last_pty_activity=0.0 if pty_age is None else time.time() - pty_age)
        if seen_age is not None:        # this screen, unchanged since that long ago
            row._agent_hook_seen_text = screen
            row._agent_hook_seen_at = time.time() - seen_age
        self.row = row
        read = []

        def tail(*_a, **_k):
            read.append(1)
            return screen
        app = types.SimpleNamespace(
            _agent_status_mod=lambda: as_, _term_tail_text=tail,
            listbox=types.SimpleNamespace(get_selected_row=lambda: None),
            is_active=lambda: True, _AGENT_TAIL_LINES=40, _AGENT_READY_STABLE_S=1.0,
            _AGENT_HOOK_QUIET_S=T._AGENT_HOOK_QUIET_S, _AGENT_HOOK_STALE_S=T._AGENT_HOOK_STALE_S,
            _agent_hook_raw=T._agent_hook_raw, _agent_hook_scrolled=lambda r: scrolled,
            _set_agent_status=lambda r, s: got.append(s))
        app._agent_hook_still_busy = lambda *a: T._agent_hook_still_busy(app, *a)
        app._agent_hook_screen_says = lambda *a: T._agent_hook_screen_says(app, *a)
        app._ai_follow_session = lambda r: None
        T._update_agent_status(app, row)
        return got[-1], bool(read)

    def test_idle_does_not_read_the_screen(self):
        self.assertEqual(self.run_update("idle", self.BUSY), ("idle", False))

    # Claude Code asks this before a prompt to a long idle conversation goes in
    RESUME = (" This conversation has been inactive for 1h 8m and is 269.2k tokens long.\n"
              " Resuming it will use about 5% of your 5-hour usage limit.\n\n"
              " ❯ 1. Resume\n   2. Start a new conversation  Claude can look this one up\n\n"
              " Enter to confirm · Esc to resume\n")
    # Unnumbered home-folder workspace trust prompt with ASCII cursor
    TRUST_HOME = ("Accessing workspace:\n\n/home/eason\n\n"
                  "Quick safety check: Is this a project you created or one you trust?\n\n"
                  "Security guide\n\n"
                  "> No, exit\n  Yes, I trust this folder\n\n"
                  "Enter to confirm · Esc to cancel\n")

    def test_idle_asking_before_a_turn_is_blocked(self):
        # the screen changed after the idle hook: it is read
        self.assertEqual(self.run_update("idle", self.RESUME, pty_age=1), ("blocked", True))

    def test_idle_trust_prompt_before_turn_and_sessionstart_race(self):
        self.assertEqual(self.run_update("idle", self.TRUST_HOME, pty_age=1), ("blocked", True))
        # SessionStart hook landed 0.2s after the trust prompt was written
        self.assertEqual(
            self.run_update("idle", self.TRUST_HOME, event_age=10.0, pty_age=10.2),
            ("blocked", True),
        )

    def test_idle_sessionstart_race_reads_quiet_screen_only_once(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        old = tabit.AGENT_HOOK_DIR
        tabit.AGENT_HOOK_DIR = d.name
        self.addCleanup(setattr, tabit, "AGENT_HOOK_DIR", old)
        path = os.path.join(d.name, "k1")
        with open(path, "w") as f:
            f.write("idle\n\n0\n\n")
        now = time.time()
        os.utime(path, (now - 10.0, now - 10.0))
        import agent_status as as_
        T = tabit.Tabit
        got, read = [], []
        row = types.SimpleNamespace(
            icon_name=tabit.ICON_AI, _agent_key="k1", argv=["claude"], dead=False,
            term=object(), agent_status="idle",
            _agent_episode=as_.Episode(last_pty=now - 10.2),
            _agent_display=as_.Display(ui="idle"), get_parent=lambda: object(),
            _agent_esc_at=None, _agent_hook_busy_at=None,
            _agent_last_pty_activity=now - 10.2)
        app = types.SimpleNamespace(
            _agent_status_mod=lambda: as_,
            _term_tail_text=lambda *_a, **_k: (read.append(1), self.QUIET)[1],
            listbox=types.SimpleNamespace(get_selected_row=lambda: None),
            is_active=lambda: True, _AGENT_TAIL_LINES=40, _AGENT_READY_STABLE_S=1.0,
            _AGENT_HOOK_QUIET_S=T._AGENT_HOOK_QUIET_S, _AGENT_HOOK_STALE_S=T._AGENT_HOOK_STALE_S,
            _agent_hook_raw=T._agent_hook_raw, _agent_hook_scrolled=lambda r: False,
            _set_agent_status=lambda r, s: got.append(s))
        app._agent_hook_still_busy = lambda *a: T._agent_hook_still_busy(app, *a)
        app._agent_hook_screen_says = lambda *a: T._agent_hook_screen_says(app, *a)
        app._ai_follow_session = lambda r: None
        T._update_agent_status(app, row)
        T._update_agent_status(app, row)
        self.assertEqual(got, ["idle", "idle"])
        self.assertEqual(len(read), 1)

    AUTO_MODE = "\n".join([
        "─" * 80,
        "  Make auto mode your default permission mode?",
        "",
        "  Auto mode lets Claude handle permission prompts automatically. Claude checks",
        "  each tool call for risky actions and prompt injection before executing,",
        "  runs the ones it assesses as lower-risk, and blocks the rest.",
        "",
        "    Yes, set auto mode as my default permission mode",
        "  ❯ No, keep bypass permissions",
        "",
    ])

    def test_idle_footerless_modal_is_blocked(self):
        self.assertEqual(self.run_update("idle", self.AUTO_MODE, pty_age=1), ("blocked", True))
        self.assertTrue(as_.bottom_blocked(self.AUTO_MODE))
        self.assertFalse(as_.dialog_open(self.QUIET))
        for screen in self.NOT_ASKING:
            self.assertFalse(as_.dialog_open(screen), screen)

    def test_idle_with_a_changed_screen_and_no_question(self):
        self.assertEqual(self.run_update("idle", self.QUIET, pty_age=1)[0], "idle")

    def test_background_with_nobody_asking(self):
        for screen in (self.QUIET,) + self.NOT_ASKING:
            self.assertEqual(self.run_update("background", screen)[0], "background", screen)

    def test_background_while_a_subagent_asks_is_blocked(self):
        # Stop does not know a sub-agent is asking; the screen does
        self.assertEqual(self.run_update("background", self.DIALOG)[0], "blocked")

    def test_subagent_answered_goes_back(self):
        # approved or denied, the question is gone from the screen
        for screen in (self.QUIET,) + self.NOT_ASKING:
            self.assertEqual(self.run_update(
                "blocked", screen, back="background")[0], "background", screen)

    def test_subagent_still_asking_stays_blocked(self):
        self.assertEqual(self.run_update(
            "blocked", self.DIALOG, back="background")[0], "blocked")

    def test_main_agent_asking_needs_no_question_on_screen(self):
        # its own question ends with a hook; nothing to go back to
        self.assertEqual(self.run_update("blocked", self.QUIET)[0], "blocked")

    def test_blocked_while_claude_asks(self):
        self.assertEqual(self.run_update("blocked", self.ASKING)[0], "blocked")

    def test_blocked_then_approved_tool_runs(self):
        # no hook runs between the approval and the end of the tool
        self.assertEqual(self.run_update("blocked", self.BUSY)[0], "working")

    def test_working_hook_over_idle_looking_screen(self):
        # the screen rules read this busy screen as idle; the hook knows
        self.assertEqual(self.run_update("working", self.BUSY, esc_age=5)[0], "working")

    def test_turn_past_a_minute_stays_working(self):
        self.assertEqual(self.run_update("working", self.BUSY_LONG, esc_age=5)[0],
                         "working")

    def test_a_stalled_reply_with_no_esc_stays_working(self):
        # a reply that streams in shows no busy line; a pause in it is not
        # the end unless someone pressed Esc
        for screen in (self.STREAMING, self.QUIET):
            self.assertEqual(self.run_update("working", screen, event_age=60)[0],
                             "working")

    def test_a_screen_that_stays_still_with_no_busy_line_is_idle(self):
        # a turn stopped before claude answered, with the key unseen (pressed
        # before a restart): the hook still says working
        self.assertEqual(self.run_update("working", self.QUIET, event_age=600,
                                         seen_age=40)[0], "idle")

    def test_a_still_screen_is_not_idle_too_soon(self):
        self.assertEqual(self.run_update("working", self.QUIET, event_age=600,
                                         seen_age=20)[0], "working")
        # nor right after a hook event, or after the busy line went
        self.assertEqual(self.run_update("working", self.QUIET, event_age=10,
                                         seen_age=40)[0], "working")
        self.assertEqual(self.run_update("working", self.QUIET, event_age=600,
                                         seen_age=40, busy_age=10)[0], "working")

    def test_a_still_screen_with_a_busy_line_stays_working(self):
        self.assertEqual(self.run_update("working", self.BUSY, event_age=600,
                                         seen_age=40)[0], "working")

    def test_a_still_screen_scrolled_up_stays_working(self):
        # tmux shows old lines that do not move
        self.assertEqual(self.run_update("working", self.QUIET, event_age=600,
                                         seen_age=40, scrolled=True)[0], "working")

    def test_a_changed_screen_starts_the_wait_again(self):
        got = self.run_update("working", self.QUIET, event_age=600, seen_age=40)[0]
        self.assertEqual(got, "idle")
        self.row._agent_hook_seen_text = "something else"       # the screen moved
        self.row._agent_hook_seen_at = time.time() - 40
        self.assertTrue(T._agent_hook_still_busy(
            types.SimpleNamespace(_agent_status_mod=lambda: __import__("agent_status"),
                                  _agent_hook_screen_says=lambda *a: a[2],
                                  _AGENT_HOOK_STALE_S=T._AGENT_HOOK_STALE_S,
                                  _AGENT_HOOK_QUIET_S=T._AGENT_HOOK_QUIET_S),
            self.row, self.QUIET, time.time()))

    def test_esc_then_quiet_is_idle(self):
        self.assertEqual(self.run_update("working", self.QUIET, esc_age=5)[0], "idle")

    def test_esc_does_not_end_a_grok_turn(self):
        # Grok reports a cancel with StopCancelled. Esc does not stop it.
        argv = T._ai_argv("grok", "/tmp/x", [])
        self.assertEqual(
            self.run_update("working", self.QUIET, esc_age=5, argv=argv)[0],
            "working")

    def test_esc_just_now_is_still_working(self):
        self.assertEqual(self.run_update("working", self.QUIET, esc_age=1)[0], "working")

    def test_esc_before_the_last_event_does_not_count(self):
        self.assertEqual(self.run_update(
            "working", self.QUIET, esc_age=5, event_age=1)[0], "working")

    def test_typing_after_an_esc_does_not_hold_working(self):
        # the prompt claude put back after an early Esc, being typed into
        self.assertEqual(self.run_update(
            "working", self.QUIET, esc_age=5, pty_age=0.2)[0], "idle")

    def test_question_on_screen_beats_working(self):
        # another tool of the turn ended after claude asked: its hook
        # wrote working, but the question is still up
        self.assertEqual(self.run_update("working", self.DIALOG)[0], "blocked")

    def test_busy_line_after_an_esc_holds_working(self):
        # the key did not stop claude; it waits for the busy line to go
        self.assertEqual(self.run_update("working", self.BUSY, esc_age=5)[0], "working")
        self.assertEqual(self.run_update(
            "working", self.QUIET, esc_age=5, busy_age=1)[0], "working")


class TestScreenSaysOncePerEvent(unittest.TestCase):
    """tmux is asked once per hook event, not on every look."""

    def test_tmux_asked_once(self):
        calls = []
        row = types.SimpleNamespace(_agent_hook_mtime=5.0)
        app = types.SimpleNamespace(_agent_hook_scrolled=lambda r: calls.append(1) or False)
        for _ in range(5):
            self.assertTrue(T._agent_hook_screen_says(app, row, "answered", True))
        self.assertEqual(len(calls), 1)
        row._agent_hook_mtime = 6.0     # a new hook event asks again
        T._agent_hook_screen_says(app, row, "answered", True)
        self.assertEqual(len(calls), 2)

    def test_screen_still_decides(self):
        row = types.SimpleNamespace(_agent_hook_mtime=5.0)
        app = types.SimpleNamespace(_agent_hook_scrolled=lambda r: False)
        T._agent_hook_screen_says(app, row, "answered", True)
        self.assertFalse(T._agent_hook_screen_says(app, row, "answered", False))

    def test_scrolled_up_says_nothing(self):
        row = types.SimpleNamespace(_agent_hook_mtime=5.0)
        app = types.SimpleNamespace(_agent_hook_scrolled=lambda r: True)
        self.assertFalse(T._agent_hook_screen_says(app, row, "asking", True))


class TestInterruptKey(unittest.TestCase):
    """tabit sees Esc and Ctrl+C itself: claude runs no hook for them."""

    def press(self, keyval, ctrl=False, scrolled=False, key="k1", shift=False, alt=False):
        row = types.SimpleNamespace(_agent_key=key, argv=["claude"])
        app = types.SimpleNamespace(_agent_hook_key=T._agent_hook_key,
                                    _agent_hook_scrolled=lambda r: scrolled,
                                    _key_in_first_layout=T._key_in_first_layout)
        app._agent_note_interrupt = lambda r: T._agent_note_interrupt(app, r)
        mods = tabit.Gdk.ModifierType(0)
        if ctrl:
            mods |= tabit.Gdk.ModifierType.CONTROL_MASK
        if shift:
            mods |= tabit.Gdk.ModifierType.SHIFT_MASK
        if alt:
            mods |= tabit.Gdk.ModifierType.MOD1_MASK
        ev = types.SimpleNamespace(keyval=keyval, state=mods, is_modifier=0)
        self.assertFalse(T._on_ai_term_key(app, None, ev, row))  # the key goes on
        return getattr(row, "_agent_esc_at", None)

    def test_esc_and_ctrl_c(self):
        self.assertIsNotNone(self.press(tabit.Gdk.KEY_Escape))
        self.assertIsNotNone(self.press(tabit.Gdk.KEY_c, ctrl=True))

    def test_other_keys(self):
        self.assertIsNone(self.press(tabit.Gdk.KEY_c))
        self.assertIsNone(self.press(tabit.Gdk.KEY_Return))

    def test_ctrl_c_on_a_cyrillic_layout(self):
        # the C key gives Cyrillic es there; the first layout says c
        km = tabit.Gdk.Keymap.get_default()
        ok, keys = km.get_entries_for_keyval(tabit.Gdk.KEY_c) if km else (False, [])
        if not ok:
            self.skipTest("no keymap")
        ev = types.SimpleNamespace(keyval=tabit.Gdk.KEY_Cyrillic_es,
                                   hardware_keycode=keys[0].keycode)
        self.assertEqual(T._key_in_first_layout(ev), tabit.Gdk.KEY_c)

    def test_alt_is_not_an_interrupt(self):
        self.assertIsNone(self.press(tabit.Gdk.KEY_Escape, alt=True))

    def test_copy_is_not_an_interrupt(self):
        # Ctrl+Shift+C copies; claude never gets it
        for kv in (tabit.Gdk.KEY_c, tabit.Gdk.KEY_C):
            self.assertIsNone(self.press(kv, ctrl=True, shift=True))

    def test_scrolled_up_tmux_takes_the_key(self):
        self.assertIsNone(self.press(tabit.Gdk.KEY_Escape, scrolled=True))


class TestTmuxScrolled(unittest.TestCase):
    """tmux itself says whether a tab is scrolled up (copy mode)."""

    def setUp(self):
        # a tmux server of its own, never the one these tests may run in
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        env = {k: v for k, v in os.environ.items() if k not in ("TMUX", "TMUX_PANE")}
        env["TMUX_TMPDIR"] = d.name
        patcher = mock.patch.dict(os.environ, env, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(subprocess.run, ["tmux", "kill-server"], capture_output=True)
        subprocess.run(["tmux", "new-session", "-d", "-s", "ai-t-1", "sleep 60"], check=True)
        inner = T._ai_argv("claude", "/tmp/x", [])
        self.row = types.SimpleNamespace(argv=T._ai_tmux_argv(inner, "ai-t-1"))

    def test_at_the_bottom(self):
        self.assertFalse(T._agent_hook_scrolled(self.row))

    def test_scrolled_up(self):
        subprocess.run(["tmux", "copy-mode", "-t", "=ai-t-1:"], check=True)
        self.assertTrue(T._agent_hook_scrolled(self.row))

    def test_plain_tab_is_never_scrolled(self):
        self.assertFalse(T._agent_hook_scrolled(types.SimpleNamespace(argv=["claude"])))

    def test_unscroll_brings_it_back_to_the_bottom(self):
        # in copy mode tmux takes typed text as its own commands
        subprocess.run(["tmux", "copy-mode", "-t", "=ai-t-1:"], check=True)
        T._tmux_unscroll(self.row)
        self.assertFalse(T._agent_hook_scrolled(self.row))

    def test_unscroll_at_the_bottom_or_plain_does_nothing(self):
        T._tmux_unscroll(self.row)
        T._tmux_unscroll(types.SimpleNamespace(argv=["claude"]))
        self.assertFalse(T._agent_hook_scrolled(self.row))


if __name__ == "__main__":
    unittest.main()


class TestClaudeSessionEnv(unittest.TestCase):
    """A tabit started from a claude terminal must not pass its markers on."""

    def test_markers_go_settings_stay(self):
        env = {"CLAUDE_CODE_CHILD_SESSION": "1", "CLAUDECODE": "1",
               "CLAUDE_CODE_SESSION_ID": "x", "AI_AGENT": "claude-code",
               "CLAUDE_CONFIG_DIR": "/home/u/.claude", "CLAUDE_CODE_USE_BEDROCK": "1",
               "HOME": "/home/u"}
        tabit._drop_claude_session_env(env)
        self.assertEqual(env, {"CLAUDE_CONFIG_DIR": "/home/u/.claude",
                               "CLAUDE_CODE_USE_BEDROCK": "1", "HOME": "/home/u"})


class TestClaudeStatusLine(unittest.TestCase):
    """A Claude tab's status line keeps its usage, then shows the user's own."""

    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.dir = d.name
        self.script = os.path.join(self.dir, "claude-statusline.py")
        with open(self.script, "w") as f:
            f.write(tabit._claude_statusline_script(self.dir))
        os.chmod(self.script, 0o755)
        self.cfg = os.path.join(self.dir, "cfg")
        os.makedirs(self.cfg)

    def run_it(self, payload, own=None):
        if own is not None:
            with open(os.path.join(self.cfg, "settings.json"), "w") as f:
                json.dump({"statusLine": {"type": "command", "command": own}}, f)
        env = {"PATH": os.environ["PATH"], "TABIT_AGENT": "ai-x", "CLAUDE_CONFIG_DIR": self.cfg}
        return subprocess.run([self.script], input=json.dumps(payload), env=env,
                              capture_output=True, text=True, timeout=10).stdout

    def test_the_settings_name_it(self):
        self.assertEqual(tabit._claude_hooks_settings(self.dir)["statusLine"]["command"],
                         tabit.CLAUDE_STATUSLINE_FILE)

    def test_it_keeps_the_usage_and_shows_the_users_own_line(self):
        limits = {"five_hour": {"used_percentage": 13, "resets_at": 1}}
        out = self.run_it({"rate_limits": limits, "model": {"id": "x"}},
                          own="python3 -c 'import sys,json; print(\"MINE\", json.load(sys.stdin)[\"model\"][\"id\"])'")
        self.assertEqual(out, "MINE x\n")
        with open(os.path.join(self.dir, "ai-x.usage")) as f:
            self.assertEqual(json.load(f)["rate_limits"], limits)

    def test_no_line_of_the_users_own_shows_nothing(self):
        self.assertEqual(self.run_it({"model": {}}), "")
        self.assertFalse(os.path.exists(os.path.join(self.dir, "ai-x.usage")))   # no usage yet

    def test_it_never_runs_itself(self):
        self.assertEqual(self.run_it({}, own=self.script), "")
