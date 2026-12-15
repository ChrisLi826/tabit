#!/usr/bin/env python3
"""Tabit Chat: raw claude events -> chat events, one chat, and groups.

A fake claude (tests/fake_claude.py) stands in for the real one. No GTK here.
"""
import base64
import json
import os
import shutil
import sys
import tempfile
import threading
import subprocess
import time
import unittest
import urllib.parse
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, ROOT)

import tabit_chat as tc  # noqa: E402

FAKE = os.path.join(HERE, "fake_claude.py")


def wait(cond, secs=8):
    end = time.time() + secs
    while time.time() < end:
        if cond():
            return True
        time.sleep(0.03)
    return False


class TestTranslate(unittest.TestCase):
    def setUp(self):
        with open(os.path.join(HERE, "fixtures", "chat", "real_write_allowed.jsonl")) as f:
            self.raw = [json.loads(line) for line in f]

    def test_real_stream_gives_text_tool_result_done(self):
        kinds = [e["t"] for r in self.raw for e in tc.translate(r)]
        self.assertIn("tool", kinds)
        self.assertIn("result", kinds)
        self.assertIn("text", kinds)
        self.assertEqual(kinds[-1], "done")
        self.assertIn("delta", kinds)

    def test_real_stream_has_one_permission_question(self):
        asks = [a for a in map(tc.ask_of, self.raw) if a]
        self.assertEqual(len(asks), 1)
        rid, tool, inp, suggest, use_id = asks[0]
        self.assertEqual(tool, "Write")
        self.assertIn("file_path", inp)
        self.assertTrue(use_id)

    def test_thinking_is_not_shown(self):
        for r in self.raw:
            for e in tc.translate(r):
                self.assertNotIn("thinking", json.dumps(e))

    def test_narration_is_shown_as_text(self):
        # a real progress note, as Claude Code saves it: a thinking block whose
        # signature is tagged "narration"; the terminal shows it as "● … · summary"
        sig = base64.b64encode(b"\x08\x04\x12\xd1\x0e\n\x11\x08\x13\x18\x028\x01B\tnarration" + b"\x00" * 40).decode()
        raw = {"type": "assistant", "message": {"content": [
            {"type": "thinking", "thinking": "The test restarted; results in 8 minutes.\n\n", "signature": sig}]}}
        self.assertEqual(tc.translate(raw), [{"t": "text", "text": "The test restarted; results in 8 minutes.", "note": True}])

    def test_real_thinking_stays_hidden_even_with_words(self):
        sig = base64.b64encode(b"\x08\x04\x12\xd1\x0e\n\x11\x08\x13\x18\x028\x01B\x08thinking" + b"\x00" * 40).decode()
        for block in ({"type": "thinking", "thinking": "let me think", "signature": sig},
                      {"type": "thinking", "thinking": "hmm", "signature": ""},
                      {"type": "thinking", "thinking": "hmm", "signature": "not base64!"},
                      {"type": "thinking", "thinking": "", "signature": sig}):
            raw = {"type": "assistant", "message": {"content": [block]}}
            self.assertEqual(tc.translate(raw), [], block)

    def test_sub_agent_lines_are_dropped(self):
        raw = {"type": "assistant", "parent_tool_use_id": "x",
               "message": {"content": [{"type": "text", "text": "hi"}]}}
        self.assertEqual(tc.translate(raw), [])

    def test_tool_result_blocks_flatten(self):
        raw = {"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t", "is_error": True,
             "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]}]}}
        self.assertEqual(tc.translate(raw)[0]["text"], "a\nb")
        self.assertTrue(tc.translate(raw)[0]["error"])

    def test_junk_is_ignored(self):
        for junk in (None, 3, [], {}, {"type": "stream_event"}):
            self.assertEqual(tc.translate(junk), [])
        self.assertIsNone(tc.ask_of({"type": "control_request", "request": {}}))


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = self.tmp.name
        for name, value in (("PLANNER_FILE", os.path.join(self.dir, "planner.md")),
                            ("PLANNER_CONF", os.path.join(self.dir, "planner.json"))):
            p = mock.patch.object(tc, name, value)       # never the real planner
            p.start()
            self.addCleanup(p.stop)
        self.log = os.path.join(self.dir, "argv.log")
        os.environ["FAKE_CLAUDE_LOG"] = self.log
        self.mgr = self.make()
        self.addCleanup(self.stop_all)
        self.addCleanup(self.tmp.cleanup)

    def make(self):
        return tc.ChatManager(root=os.path.join(self.dir, "chats"), claude=FAKE,
                              env_drop=("CLAUDECODE",))

    def stop_all(self):
        self.mgr.stop_mirrors()
        for c in self.mgr.chats.values():
            c.stop_process()

    def new(self, **kw):
        code, out = self.mgr.create(dict({"cwd": self.dir}, **kw))
        self.assertEqual(code, 200, out)
        return self.mgr.get(out["chat"]["id"])

    def argvs(self):
        with open(self.log) as f:
            return [json.loads(line) for line in f]

    def kinds(self, chat):
        return [e["t"] for e in chat.events]


class LibraryTest(Base):
    def test_library_lists_written_files_newest_first_without_repeats(self):
        chat = self.new()
        for name in ("a.txt", "b.txt", "a.txt"):
            chat.emit({"t": "tool", "id": name, "name": "Write",
                       "detail": json.dumps({"file_path": "/x/" + name})})
        chat.emit({"t": "tool", "id": "r", "name": "Read", "detail": json.dumps({"file_path": "/x/c.txt"})})
        chat.emit({"t": "done", "cost": 0.25})
        lib = chat.library()
        self.assertEqual([f["name"] for f in lib["files"]], ["a.txt", "b.txt"])
        self.assertEqual((lib["turns"], lib["cost"]), (1, 0.25))
        code, out = tc.api(self.mgr, "GET", [chat.id, "library"], {})
        self.assertEqual((code, len(out["files"])), (200, 2))


class DefaultChatTest(Base):
    def test_the_old_main_chat_leaves_with_its_history_kept(self):
        main = self.new(title="Tabit Chat")
        main.meta["default"] = True
        main._save_meta()
        mine = self.new(title="Later")
        self.mgr.retire_default()
        self.assertEqual([r["title"] for r in self.mgr.listing()], ["Later"])
        self.assertTrue(os.path.isdir(main.dir + ".retired"))
        self.stop_all()
        again = self.make()                       # not back after a restart
        self.assertEqual(list(again.chats), [mine.id])
        again.stop_mirrors()


class AccountTest(Base):
    def make(self):
        return tc.ChatManager(root=os.path.join(self.dir, "chats"), claude=FAKE,
                              env_drop=("CLAUDECODE",),
                              accounts=lambda: [("Work", FAKE)],
                              auth=lambda cli: {"loggedIn": True, "email": "a@b.c", "subscriptionType": "pro"})

    def test_the_logins_have_labels(self):
        rows = self.mgr.account_choices()
        self.assertEqual([r["name"] for r in rows], ["", "Work"])
        self.assertEqual(rows[1]["label"], "Work — a@b.c · pro")

    def test_a_chat_picks_its_own_login(self):
        a, b = self.new(), self.new()
        self.assertEqual(tc.api(self.mgr, "POST", [a.id, "edit"], {"account": "nobody"})[0], 400)
        self.assertEqual(tc.api(self.mgr, "POST", [a.id, "edit"], {"account": "Work"})[0], 200)
        self.assertEqual((a.summary()["account"], b.summary()["account"]), ("Work", ""))
        self.assertEqual(tc.api(self.mgr, "POST", ["account"], {"account": "Work"})[0], 404)   # no login for all


class SafetyTest(Base):

    def test_meta_written_from_many_threads_at_once(self):
        chat = self.new()
        errors = []

        def save():
            try:
                for _ in range(30):
                    chat._save_meta()
            except Exception as e:
                errors.append(e)
        ts = [threading.Thread(target=save) for _ in range(6)]
        for t in ts:
            t.start()
        for t in ts:
            t.join()
        self.assertEqual(errors, [])
        with open(os.path.join(chat.dir, "meta.json")) as f:
            self.assertEqual(json.load(f)["id"], chat.id)
        self.assertEqual([n for n in os.listdir(chat.dir) if n.endswith(".tmp")], [])

    def test_a_dead_claude_is_not_written_to(self):
        chat = self.new()

        class Gone:
            def write(self, _s):
                raise BrokenPipeError(32, "Broken pipe")
            flush = write
        chat.proc = type("P", (), {"stdin": Gone(), "poll": lambda self: None})()
        self.assertFalse(chat.interrupt())
        chat.pending["r1"] = {"ev": {"t": "ask"}, "input": {}, "suggest": None}
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "answer"],
                                {"rid": "r1", "allow": True})[0], 409)
        chat.proc = None

    def test_a_long_wait_for_send_to_tab_is_not_cut(self):
        # claude's Bash would kill tabit-tabs after 2 minutes while the
        # "Send to tab" card still waits for the user
        env = self.mgr.child_env(self.new())
        self.assertGreaterEqual(int(env["BASH_DEFAULT_TIMEOUT_MS"]), tc.ASK_WAIT * 1000)


class LookTest(Base):
    def test_pick_an_animal_and_colour_when_making_and_editing(self):
        code, out = self.mgr.create({"cwd": self.dir, "emoji": "🐙", "hue": 200})
        self.assertEqual((code, out["chat"]["emoji"], out["chat"]["hue"]), (200, "🐙", 200))
        chat = self.mgr.get(out["chat"]["id"])
        code, out = tc.api(self.mgr, "POST", [chat.id, "edit"], {"emoji": "🦊", "hue": None})
        self.assertEqual((code, out["chat"]["emoji"], out["chat"]["hue"]), (200, "🦊", None))
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "edit"], {"emoji": "abc"})[0], 400)
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "edit"], {"hue": 360})[0], 400)
        self.assertEqual(self.mgr.create({"cwd": self.dir, "hue": True})[0], 400)


class TestChat(Base):
    def test_send_gets_a_reply(self):
        chat = self.new()
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "hello"})[0], 200)
        self.assertTrue(wait(lambda: "done" in self.kinds(chat)))
        self.assertEqual(self.kinds(chat), ["user", "text", "done"])
        self.assertEqual(chat.events[1]["text"], "echo: hello")
        self.assertEqual(chat.state, "idle")
        self.assertEqual(chat.meta["title"], "hello")        # the first message names it

    def test_argv_asks_by_default_and_starts_a_new_session(self):
        chat = self.new()
        chat.send("hi")
        wait(lambda: "done" in self.kinds(chat))
        argv = self.argvs()[0]
        self.assertEqual(argv[argv.index("--permission-mode") + 1], "default")
        self.assertEqual(argv[argv.index("--permission-prompt-tool") + 1], "stdio")
        self.assertIn("--session-id", argv)
        self.assertNotIn("--allow-dangerously-skip-permissions", argv)

    def test_a_picked_effort_goes_on_the_command(self):
        chat = self.new()
        self.assertNotIn("--effort", chat._argv())
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "edit"], {"effort": "ultra"})[0], 400)
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "edit"], {"effort": "high"})[0], 200)
        argv = chat._argv()
        self.assertEqual(argv[argv.index("--effort") + 1], "high")
        self.assertEqual(chat.summary()["effort"], "high")

    def test_allow_and_deny(self):
        chat = self.new()
        chat.send("write a.txt")
        self.assertTrue(wait(lambda: chat.pending))
        self.assertEqual(chat.state, "waiting")
        ask = chat.view()["pending"][0]
        self.assertEqual((ask["tool"], ask["summary"]), ("Write", "/x/a.txt"))
        self.assertTrue(ask["can_remember"])
        r = tc.api(self.mgr, "POST", [chat.id, "answer"], {"rid": ask["rid"], "allow": True})
        self.assertEqual(r[0], 200)
        self.assertTrue(wait(lambda: "done" in self.kinds(chat)))
        self.assertEqual([e for e in chat.events if e["t"] == "text"][-1]["text"], "wrote")
        # answering again: the question is gone
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "answer"],
                                {"rid": ask["rid"], "allow": True})[0], 404)
        chat.send("write b.txt")
        self.assertTrue(wait(lambda: chat.pending))
        chat.answer("rq1", False, "not now")
        self.assertTrue(wait(lambda: self.kinds(chat).count("done") == 2))
        self.assertEqual([e for e in chat.events if e["t"] == "text"][-1]["text"],
                         "denied: not now")

    def test_headless_multi_select_joins_answers_for_claude_and_keeps_list_in_event(self):
        chat = self.new()
        sent = []
        chat.proc = type("P", (), {"poll": lambda self: None})()
        chat._write = sent.append
        chat.pending["rq-ms"] = {
            "ev": {"t": "ask", "rid": "rq-ms"},
            "input": {"questions": [{"question": "Pick", "multiSelect": True,
                                     "options": [{"label": "A"}, {"label": "B"}]}]},
            "suggest": None,
        }
        self.assertTrue(chat.answer("rq-ms", True, answers={"Pick": ["A", "B"]}))
        chat.proc = None
        self.assertEqual(sent[-1]["response"]["response"]["updatedInput"]["answers"], {"Pick": "A, B"})
        self.assertEqual(chat.events[-1]["answers"], {"Pick": ["A", "B"]})

    def test_stop_ends_the_turn_and_the_chat_goes_on(self):
        chat = self.new()
        chat.send("slow")
        self.assertTrue(wait(lambda: chat.live))
        self.assertEqual(chat.state, "working")
        self.assertTrue(chat.interrupt())
        self.assertTrue(wait(lambda: "done" in self.kinds(chat)))
        self.assertEqual(chat.live, "")
        chat.send("say alive")
        self.assertTrue(wait(lambda: self.kinds(chat).count("done") == 2))

    def test_a_crash_says_why_and_the_next_message_resumes(self):
        chat = self.new()
        chat.send("hi")
        wait(lambda: "done" in self.kinds(chat))
        chat.send("die")
        self.assertTrue(wait(lambda: "error" in self.kinds(chat)))
        err = [e for e in chat.events if e["t"] == "error"][0]["text"]
        self.assertIn("boom: it died", err)
        self.assertEqual(chat.state, "idle")
        chat.send("say back")
        self.assertTrue(wait(lambda: self.kinds(chat).count("done") == 2))
        argv = self.argvs()[-1]
        self.assertIn("--resume", argv)
        self.assertEqual(argv[argv.index("--resume") + 1], chat.meta["session"])

    def test_mode_change_restarts_only_when_idle(self):
        chat = self.new()
        chat.send("slow")
        wait(lambda: chat.live)
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "edit"], {"mode": "edits"})[0], 409)
        chat.interrupt()
        wait(lambda: chat.state == "idle")
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "edit"], {"mode": "edits"})[0], 200)
        self.assertTrue(wait(lambda: not chat.running))
        chat.send("hi")
        wait(lambda: self.kinds(chat).count("done") == 2)
        argv = self.argvs()[-1]
        self.assertEqual(argv[argv.index("--permission-mode") + 1], "acceptEdits")

    def test_reload_ends_the_process_and_keeps_the_session(self):
        chat = self.new()
        chat.send("hi")
        wait(lambda: "done" in self.kinds(chat))
        session = chat.meta["session"]
        self.assertTrue(chat.running)
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "reload"], {})[0], 200)
        self.assertTrue(wait(lambda: not chat.running))
        chat.send("again")
        wait(lambda: self.kinds(chat).count("done") == 2)
        argv = self.argvs()[-1]
        self.assertEqual(argv[argv.index("--resume") + 1], session)

    def test_reload_waits_for_an_idle_chat(self):
        chat = self.new()
        chat.send("slow")
        wait(lambda: chat.live)
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "reload"], {})[0], 409)
        chat.interrupt()

    def test_bypass_is_asked_for_by_name_only(self):
        chat = self.new(mode="bypass")
        chat.send("hi")
        wait(lambda: "done" in self.kinds(chat))
        argv = self.argvs()[0]
        self.assertEqual(argv[argv.index("--permission-mode") + 1], "bypassPermissions")
        self.assertIn("--allow-dangerously-skip-permissions", argv)

    def test_chats_come_back_after_a_restart(self):
        chat = self.new()
        chat.send("say remember me")
        wait(lambda: "done" in self.kinds(chat))
        chat.stop_process()
        again = self.make()
        back = again.get(chat.id)
        self.assertEqual([e["t"] for e in back.events], ["user", "text", "done"])
        self.assertEqual(back.seq, chat.seq)
        self.assertTrue(back.meta["started"])
        back.send("hi")                                     # resumes, same session
        wait(lambda: [e["t"] for e in back.events].count("done") == 2)
        self.assertIn("--resume", self.argvs()[-1])
        back.stop_process()

    def test_bad_input(self):
        self.assertEqual(self.mgr.create({"cwd": "/no/such/dir"})[0], 400)
        self.assertEqual(self.mgr.create({"cwd": self.dir, "mode": "x"})[0], 400)
        self.assertEqual(self.mgr.create({"cwd": self.dir, "model": "gpt"})[0], 400)
        chat = self.new()
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "  "})[0], 400)
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "x" * 70000})[0], 400)
        self.assertEqual(tc.api(self.mgr, "GET", ["nope"], {})[0], 404)
        self.assertEqual(tc.api(self.mgr, "GET", [chat.id, "send"], {})[0], 405)

    def test_delete_removes_it(self):
        chat = self.new()
        chat.send("hi")
        wait(lambda: "done" in self.kinds(chat))
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "delete"], {})[0], 200)
        self.assertIsNone(self.mgr.get(chat.id))
        self.assertFalse(os.path.exists(chat.dir))
        self.assertTrue(wait(lambda: not chat.running))


class TestStream(Base):
    def test_a_page_that_comes_back_gets_what_it_missed(self):
        chat = self.new()
        chat.send("say one")
        wait(lambda: "done" in self.kinds(chat))
        pushes, stop, kick = [], threading.Event(), threading.Event()

        def write(b):
            pushes.append(b.decode())
            if len(pushes) >= 2:
                stop.set()

        t = threading.Thread(target=tc.stream, args=(chat, 1, write, stop, kick), daemon=True)
        t.start()
        wait(lambda: pushes)
        chat.send("say two")                               # while the page watches
        t.join(8)
        data = json.loads(pushes[0].split("data: ", 1)[1])
        self.assertEqual([e["t"] for e in data["events"]], ["text", "done"])  # after seq 1
        self.assertIn("id: ", pushes[0])
        self.assertEqual(data["state"], "idle")
        later = json.loads(pushes[1].split("data: ", 1)[1])
        self.assertEqual((later["events"][0]["t"], later["events"][0]["text"]), ("user", "say two"))

    def test_no_event_is_lost_while_they_pour_in(self):
        chat = self.new()
        got, stop, kick = [], threading.Event(), threading.Event()

        def write(b):
            data = json.loads(b.decode().split("data: ", 1)[1])
            got.extend(e["seq"] for e in data["events"])
            if data["seq"] >= 400:
                stop.set()

        t = threading.Thread(target=tc.stream, args=(chat, 0, write, stop, kick), daemon=True)
        t.start()
        for i in range(400):
            chat.emit({"t": "text", "text": str(i)})
        t.join(10)
        self.assertEqual(got, list(range(1, 401)))          # every one, once, in order

    def test_tail_limits_the_first_push_and_says_there_is_more(self):
        chat = self.new()
        for i in range(3):
            chat.send("say n%d" % i)
            wait(lambda: self.kinds(chat).count("done") == i + 1)
        pushes, stop = [], threading.Event()
        stop.set()
        tc.stream(chat, 0, lambda b: pushes.append(b.decode()), stop, threading.Event(), tail=2)
        self.assertEqual(pushes, [])                       # stop is checked first

        stop2 = threading.Event()

        def write(b):
            pushes.append(b.decode())
            stop2.set()
        tc.stream(chat, 0, write, stop2, threading.Event(), tail=2)
        data = json.loads(pushes[0].split("data: ", 1)[1])
        self.assertEqual(len(data["events"]), 2)
        self.assertTrue(data["older"])


class TestGroup(Base):
    def group(self, n=2):
        chats = [self.new(title="Alice" if i == 0 else "Bob" if i == 1 else "Cy")
                 for i in range(n)]
        code, out = self.mgr.create_group({"title": "Team", "members": [c.id for c in chats]})
        self.assertEqual(code, 200, out)
        return self.mgr.groups[out["group"]["id"]], chats

    def says(self, group):
        return [(e["name"], e["text"]) for e in group.events if e["t"] == "say"]

    def test_the_user_talks_to_everyone(self):
        group, (a, b) = self.group()
        group.send("say hi all")
        self.assertTrue(wait(lambda: len(self.says(group)) == 2))
        self.assertEqual(sorted(n for n, _ in self.says(group)), ["alice", "bob"])
        user = [e for e in group.events if e["t"] == "user"][0]
        self.assertEqual(sorted(user["to"]), ["alice", "bob"])

    def test_at_name_talks_to_one(self):
        group, (a, b) = self.group()
        group.send("@bob say only you")
        self.assertTrue(wait(lambda: self.says(group)))
        time.sleep(0.3)
        self.assertEqual(self.says(group), [("bob", "only you")])
        self.assertEqual(a.events, [])

    def test_several_at_names_talk_to_those_only(self):
        group, (a, b, c) = self.group(3)
        group.send("@alice @cy say just us")
        self.assertTrue(wait(lambda: len(self.says(group)) == 2))
        time.sleep(0.3)
        self.assertEqual(sorted(n for n, _ in self.says(group)), ["alice", "cy"])
        self.assertEqual(b.events, [])

    def test_several_at_names_with_commas_talk_to_those_only(self):
        group, (a, b, c) = self.group(3)
        group.send("@alice, @cy, say just us")
        self.assertTrue(wait(lambda: len(self.says(group)) == 2))
        time.sleep(0.3)
        self.assertEqual(sorted(n for n, _ in self.says(group)), ["alice", "cy"])
        self.assertEqual(b.events, [])

    def test_a_reply_can_name_several_chats(self):
        group, (a, b, c) = self.group(3)
        self.assertEqual([x.id for x in group._mentions("@bob, @cy: are you there", skip=a)], [b.id, c.id])

    def test_what_a_member_is_asked_in_its_own_chat_stays_there(self):
        group, (a, b) = self.group()
        a.send("say @bob: a private answer")
        self.assertTrue(wait(lambda: any(e["t"] == "text" for e in a.events)))
        time.sleep(0.3)
        self.assertEqual(self.says(group), [])
        self.assertFalse(any(e["t"] == "relay" for e in group.events))
        self.assertEqual(b.events, [])
        group.send("@alice say @bob: for the group")           # the group's own question
        self.assertTrue(wait(lambda: any(e["t"] == "user" for e in b.events)))
        self.assertEqual(self.says(group)[0], ("alice", "@bob: for the group"))
        self.assertTrue(wait(lambda: any(e["t"] == "text" for e in b.events)))   # bob is done

    def test_a_members_progress_note_stays_in_its_own_chat(self):
        group, (a, b) = self.group()
        a.owners.append(group.id)                           # answering the group
        group._on_member(a, {"t": "text", "text": "@bob: checking the log", "note": True})
        self.assertEqual(self.says(group), [])
        self.assertFalse(any(e["t"] == "relay" for e in group.events))
        group._on_member(a, {"t": "text", "text": "the answer"})     # its answer still goes
        self.assertEqual(self.says(group), [("alice", "the answer")])

    def test_a_member_writing_now_shows_only_for_the_group(self):
        group, (a, b) = self.group()
        a.owners.append(None)                               # answering its own chat
        a.live = "half an answer"
        self.assertEqual(group.view()["live"], {})
        a.owners.clear()
        a.owners.append(group.id)                           # answering the group
        self.assertEqual(group.view()["live"], {a.id: "half an answer"})

    def test_a_private_line_during_a_group_turn_leaves_the_group_its_answer(self):
        group, (a, b) = self.group()
        group.send("@alice later for the group")
        self.assertTrue(wait(lambda: a.inflight))
        a.send("say just for me")                           # while alice still works
        self.assertTrue(wait(lambda: len([e for e in a.events if e["t"] == "text"]) == 2))
        time.sleep(0.2)
        self.assertEqual(self.says(group), [("alice", "for the group")])

    def test_a_group_line_during_a_private_turn_does_not_take_its_answer(self):
        group, (a, b) = self.group()
        a.send("later @bob: a secret")
        group.send("@alice say hi all")                     # while alice still works
        self.assertTrue(wait(lambda: len([e for e in a.events if e["t"] == "text"]) == 2))
        time.sleep(0.2)
        self.assertEqual(self.says(group), [("alice", "hi all")])
        self.assertEqual(b.events, [])

    def test_a_crash_leaves_no_owner_for_the_next_claude(self):
        group, (a, b) = self.group()
        real = tc.Chat._died

        def late(chat, proc):
            time.sleep(0.5)                                 # the reader is a little late
            return real(chat, proc)
        with mock.patch.object(tc.Chat, "_died", late):
            group.send("@alice die")
            self.assertTrue(wait(lambda: a.proc is not None and a.proc.poll() is not None))
            a.send("say private only")                      # a new claude starts at once
            self.assertTrue(wait(lambda: any(e["t"] == "text" for e in a.events)))
            time.sleep(0.8)
        self.assertEqual(self.says(group), [])
        self.assertEqual((list(a.owners), a.inflight), ([], 0))

    def test_a_private_message_that_did_not_go_stays_out_of_the_group(self):
        group, (a, b) = self.group()
        a.owners.append(group.id)                           # the group's question is being answered
        a.emit({"t": "error", "text": "Not sent: x", "unsent": True})
        self.assertFalse(any(e["t"] == "error" for e in group.events))

    def test_a_message_that_cannot_reach_claude_says_so(self):
        group, (a, b) = self.group()
        a.send("say up")
        self.assertTrue(wait(lambda: a.state == "idle" and a.events[-1]["t"] == "done"))
        with mock.patch.object(tc.Chat, "_write", side_effect=RuntimeError("Claude has stopped")):
            with self.assertRaises(RuntimeError):
                a.send("hello")
        self.assertEqual([(e["t"], e["text"]) for e in a.events[-2:]],
                         [("user", "hello"), ("error", "Not sent: Claude has stopped")])
        self.assertEqual((a.inflight, list(a.owners)), (0, []))

    def test_members_can_join_and_leave(self):
        group, (a, b, c) = self.group(3)
        d = self.new(title="Dee")
        code, out = tc.group_api(self.mgr, "POST", [group.id, "members"], {"add": [d.id], "remove": [a.id]})
        self.assertEqual(code, 200, out)
        self.assertEqual([m["alias"] for m in out["group"]["members"]], ["bob", "cy", "dee"])
        group.send("@dee hello")
        self.assertTrue(wait(lambda: self.says(group)))
        self.assertEqual(a.events, [])                      # alice is out
        notes = [e["text"] for e in group.events if e["t"] == "notice"]
        self.assertIn("alice was taken out of the group.", notes)
        self.assertIn("dee joined the group.", notes)
        got = [e["text"] for e in d.events if e["t"] == "user"][0]
        self.assertIn("bob, cy, dee", got)                  # briefed with the new room
        self.assertEqual(tc.group_api(self.mgr, "POST", [group.id, "members"], {"remove": [b.id, c.id]})[0], 400)

    def test_a_deleted_chat_leaves_its_groups(self):
        group, (a, b, c) = self.group(3)
        self.mgr.delete(b)
        self.assertEqual(group.meta["members"], [a.id, c.id])
        self.assertNotIn(b.id, group.meta["alias"])
        self.assertTrue(any("bob was deleted" in e["text"] for e in group.events if e["t"] == "notice"))
        self.assertEqual(len(group.summary()["members"]), 2)

    def test_a_member_says_which_ai_it_is(self):
        # the page colors a Codex member's words like Codex's terminal
        group, (a, b) = self.group(2)
        b.meta["tab"] = {"cli": "codex"}
        self.assertEqual([m["cli"] for m in group.summary()["members"]], ["claude", "codex"])

    def test_a_chat_can_pass_a_message_to_another(self):
        group, (a, b) = self.group()
        # bob is told to say a line that starts with @alice: it reaches alice
        group.send("@bob say @alice: are you there")
        self.assertTrue(wait(lambda: any(e["t"] == "relay" for e in group.events)))
        self.assertTrue(wait(lambda: any(n == "alice" for n, _ in self.says(group))))
        relay = [e for e in group.events if e["t"] == "relay"][0]
        self.assertEqual((relay["from"], relay["to"]), ("bob", "alice"))
        got = [e["text"] for e in a.events if e["t"] == "user"][0]
        self.assertIn("[bob]: @alice: are you there", got)
        self.assertIn('group chat called "Team"', got)      # told how the group works, once

    def test_two_chats_cannot_talk_forever(self):
        group, (a, b) = self.group()
        group.send("@alice bounce bob alice")
        self.assertTrue(wait(lambda: group.paused, 10))
        notice = [e for e in group.events if e["t"] == "notice"]
        self.assertEqual(len(notice), 1)
        self.assertLessEqual(len([e for e in group.events if e["t"] == "relay"]), tc.MAX_HOPS)
        time.sleep(0.5)
        n = len(group.events)
        time.sleep(0.5)
        self.assertEqual(len(group.events), n)             # it has really stopped
        group.send("say go on")                            # the user restarts it
        self.assertFalse(group.paused)
        self.assertTrue(wait(lambda: [t for _, t in self.says(group)].count("go on") == 2))

    def test_the_group_shows_every_members_open_question(self):
        group, (a, b) = self.group()
        group.send("@bob write z.txt")
        self.assertTrue(wait(lambda: group.view()["pending"]))
        ask = group.view()["pending"][0]
        self.assertEqual((ask["chat"], ask["name"]), (b.id, "bob"))
        self.assertEqual(group.state, "waiting")
        self.assertTrue(group.answer(b.id, ask["rid"], True))
        self.assertTrue(wait(lambda: ("bob", "wrote") in self.says(group)))

    def test_group_stop_and_routes(self):
        group, (a, b) = self.group()
        self.assertEqual(tc.group_api(self.mgr, "POST", [group.id, "send"], {"text": "slow"})[0], 200)
        self.assertTrue(wait(lambda: a.live and b.live))
        self.assertEqual(sorted(group.view()["live"]), sorted([a.id, b.id]))
        tc.group_api(self.mgr, "POST", [group.id, "stop"], {})
        self.assertTrue(wait(lambda: group.state == "idle"))
        self.assertEqual(self.mgr.create_group({"members": [a.id]})[0], 400)
        self.assertEqual(self.mgr.create_group({"members": [a.id, "zzz"]})[0], 400)
        self.assertEqual(tc.group_api(self.mgr, "POST", [group.id, "delete"], {})[0], 200)
        self.assertEqual(self.mgr.groups, {})
        self.assertIn(a.id, self.mgr.chats)                # the chats stay

    def test_same_title_gets_different_names(self):
        a, b = self.new(title="Dev"), self.new(title="Dev")
        code, out = self.mgr.create_group({"members": [a.id, b.id]})
        names = [m["alias"] for m in out["group"]["members"]]
        self.assertEqual(sorted(names), ["dev", "dev-2"])

    def test_groups_list_the_newest_message_first(self):
        a, b = self.new(title="Ann"), self.new(title="Ben")
        old = self.mgr.groups[self.mgr.create_group({"title": "Old", "members": [a.id, b.id]})[1]["group"]["id"]]
        new = self.mgr.groups[self.mgr.create_group({"title": "New", "members": [a.id, b.id]})[1]["group"]["id"]]
        old.meta["created"], new.meta["created"] = 100, 200
        self.assertEqual([g["title"] for g in tc.group_api(self.mgr, "GET", [], {})[1]["groups"]],
                         ["New", "Old"])
        old.events.append({"t": "say", "text": "hi", "name": "ann", "ts": 300})   # a reply wakes it up
        self.assertEqual([g["title"] for g in tc.group_api(self.mgr, "GET", [], {})[1]["groups"]],
                         ["Old", "New"])
        self.assertEqual([g["title"] for g in self.mgr.group_listing()], ["Old", "New"])

    def test_a_long_title_keeps_its_whole_name(self):
        a, b = self.new(title="new-marathon-planner"), self.new(title="x" * 60)
        code, out = self.mgr.create_group({"members": [a.id, b.id]})
        names = [m["alias"] for m in out["group"]["members"]]
        self.assertEqual(names, ["new-marathon-planner", "x" * 40])

    def test_an_old_cut_name_is_made_whole_when_the_group_loads(self):
        a, b = self.new(title="new-marathon-planner"), self.new(title="gogo")
        code, out = self.mgr.create_group({"members": [a.id, b.id]})
        gid = out["group"]["id"]
        group = self.mgr.groups[gid]
        group.meta["alias"][a.id] = "new-marathon-pla"      # as an old version saved it
        group.meta["briefed"] = [a.id]
        group._save_meta()
        self.stop_all()
        back = self.make().groups[gid]
        self.assertEqual(back.meta["alias"][a.id], "new-marathon-planner")
        self.assertEqual(back.meta["alias"][b.id], "gogo")
        self.assertEqual(back.meta["briefed"], [])

    def test_groups_come_back_after_a_restart(self):
        group, (a, b) = self.group()
        group.send("say hi")
        wait(lambda: len(self.says(group)) == 2)
        self.stop_all()
        again = self.make()
        back = again.groups[group.id]
        self.assertEqual(len(back.members()), 2)
        self.assertEqual(len([e for e in back.events if e["t"] == "say"]), 2)


class TabToolTest(Base):
    def hooked(self):
        self.sent = []

        def hook(tab, text=None):
            if tab != "t1":
                return {"error": "that is not an AI tab"}
            if text is None:
                return {"title": "Dev", "status": "idle"}
            self.sent.append(text)
            return 200, {"ok": True}
        self.mgr.tab_hook = hook

    def ask_and_answer(self, chat, allow):
        out = []
        t = threading.Thread(target=lambda: out.append(
            tc.api(self.mgr, "POST", [chat.id, "tabs", "t1", "send"], {"text": "go"})))
        t.start()
        wait(lambda: chat.pending)
        rid = next(iter(chat.pending))
        self.assertTrue(chat.answer(rid, allow))
        t.join(5)
        return out[0]

    def test_send_waits_for_a_yes(self):
        self.hooked()
        chat = self.new()
        self.assertEqual(self.ask_and_answer(chat, True), (200, {"ok": True}))
        self.assertEqual(self.sent, ["go"])
        self.assertEqual(chat.pending, {})

    def test_a_no_types_nothing(self):
        self.hooked()
        chat = self.new()
        code, out = self.ask_and_answer(chat, False)
        self.assertEqual(code, 403)
        self.assertEqual(self.sent, [])

    def test_bad_tab_text_and_no_hook(self):
        chat = self.new()
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "tabs", "t1", "send"],
                                {"text": "x"})[0], 404)
        self.hooked()
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "tabs", "zz", "send"],
                                {"text": "x"})[0], 409)
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "tabs", "t1", "send"],
                                {"text": " "})[0], 400)

    def test_child_env_and_allowed_tool(self):
        self.mgr.extra_env = lambda: {"TABIT_SOCK": "/x"}
        chat = self.new()
        env = self.mgr.child_env(chat)
        self.assertEqual(env["TABIT_CHAT_ID"], chat.id)
        self.assertEqual(env["TABIT_SOCK"], "/x")
        argv = chat._argv()
        self.assertIn("Bash(%s:*)" % tc.TABS_TOOL, argv)


class MirrorTest(Base):
    """A chat that mirrors an AI tab: its bubbles come from the tab's transcript."""

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        tc.MIRROR_EVERY = 3600       # the tests look by hand
        self.path = os.path.join(self.dir, "tx.jsonl")
        self.status = "idle"
        self.screen = []
        self.calls = []
        shutil.copy(os.path.join(os.path.dirname(__file__), "fixtures", "chat",
                                 "tab_transcript.jsonl"), self.path)

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if tab != "t1":
                return (404, {"error": "no"}) if text or key else {"error": "no"}
            if text is None and key is None:
                info = {"title": "MOT", "status": self.status,
                        "transcript": self.path, "cli": "claude"}
                if self.status == "blocked" or screen:
                    info["screen"] = self.screen
                return info
            self.calls.append((text, key, queue))
            return 200, {"ok": True}
        self.mgr.tab_hook = hook

    def mirror(self):
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "x"}})
        self.assertEqual(code, 200, out)
        return self.mgr.get(out["chat"]["id"])

    def texts(self, chat):
        return [(e["t"], e.get("text") or e.get("name")) for e in chat.events]

    def test_the_converter_keeps_what_was_said(self):
        with open(self.path) as f:
            raws = [json.loads(line) for line in f]
        got = [e for r in raws for e in tc.transcript_events(r)]
        self.assertEqual([(e["t"], e.get("text") or e.get("name")) for e in got],
                         [("user", "fix the bug"), ("text", "Looking now."),
                          ("tool", "Bash"), ("result", "a.txt"), ("user", "/clear"),
                          ("text", "Fixed.")])

    def test_it_is_named_after_the_tab_and_does_not_run_claude(self):
        chat = self.mirror()
        self.assertEqual(chat.meta["title"], "MOT")
        self.assertTrue(chat.mirrored)
        self.assertFalse(chat.running)

    def test_first_look_shows_the_conversation_then_only_what_is_new(self):
        chat = self.mirror()
        chat.mirror_poll()
        self.assertEqual(self.texts(chat)[0], ("user", "fix the bug"))
        n = len(chat.events)
        chat.mirror_poll()
        self.assertEqual(len(chat.events), n)
        with open(self.path, "a") as f:
            f.write(json.dumps({"type": "assistant", "message": {"content": [
                {"type": "text", "text": "More."}]}}) + "\n")
        chat.mirror_poll()
        self.assertEqual(self.texts(chat)[-1], ("text", "More."))

    def test_every_tab_status_but_idle_shows_in_the_chat(self):
        chat = self.mirror()
        for tab, want in (("working", "working"), ("blocked", "waiting"), ("ready", "ready"),
                          ("background", "background"), ("exited", "exited"),
                          ("idle", "idle"), ("unknown", "idle")):
            self.status = tab
            chat.mirror_poll()
            self.assertEqual(chat.state, want, tab)

    def test_lines_that_are_no_message_do_not_make_it_new(self):
        # Claude Code writes its own bookkeeping into the transcript; the
        # list's "13m" must stay the time of the last message
        chat = self.mirror()
        chat.mirror_poll()
        said = [e for e in chat.events if e["t"] in ("user", "text")][-1]["ts"]
        with open(self.path, "a") as f:
            f.write(json.dumps({"type": "atis-latch", "timestamp": "2099-01-01T00:00:00Z"}) + "\n")
        time.sleep(0.05)
        chat.mirror_poll()
        self.assertEqual(chat.summary()["updated"], said)

    def test_a_half_written_line_waits(self):
        chat = self.mirror()
        chat.mirror_poll()
        n = len(chat.events)
        line = json.dumps({"type": "assistant", "message": {"content": [
            {"type": "text", "text": "Late."}]}})
        with open(self.path, "a") as f:
            f.write(line[:20])
        chat.mirror_poll()
        self.assertEqual(len(chat.events), n)
        with open(self.path, "a") as f:
            f.write(line[20:] + "\n")
        chat.mirror_poll()
        self.assertEqual(self.texts(chat)[-1], ("text", "Late."))

    def test_a_new_transcript_is_followed(self):
        chat = self.mirror()
        chat.mirror_poll()
        self.path = os.path.join(self.dir, "tx2.jsonl")
        with open(self.path, "w") as f:
            f.write(json.dumps({"type": "user", "message": {"content": "again"}}) + "\n")
        chat.mirror_poll()
        kinds = self.texts(chat)[-2:]
        self.assertEqual(kinds, [("notice", "The tab started a new conversation."),
                                 ("user", "again")])

    def test_it_comes_back_after_a_restart_without_repeating(self):
        chat = self.mirror()
        chat.mirror_poll()
        n = len(chat.events)
        again = self.make()
        again.tab_hook = self.mgr.tab_hook
        self.addCleanup(again.stop_mirrors)
        back = again.get(chat.id)
        back.mirror_poll()
        self.assertEqual(len(back.events), n)
        self.assertEqual(back.seq, chat.seq)

    def test_a_reply_typed_in_a_chat_comes_back_as_a_reply_that_can_be_found(self):
        chat = self.mirror()
        chat.mirror_poll()
        said = next(e for e in chat.events if e["t"] == "text" and e["text"] == "Fixed.")
        lines = [{"type": "user", "message": {"content": '[In reply to Claude: "Fixed."]\nthanks'}},
                 {"type": "user", "message": {"content": '[In reply to Claude: "never said"]\nwho?'}}]
        with open(self.path, "a") as f:
            f.write("".join(json.dumps(x) + "\n" for x in lines))
        chat.mirror_poll()
        found, lost = [e for e in chat.events if e["t"] == "user"][-2:]
        self.assertEqual((found["text"], found["reply"]),
                         ("thanks", {"who": "Claude", "snip": "Fixed.", "seq": said["seq"]}))
        self.assertEqual((lost["text"], lost["reply"]["seq"]), ("who?", None))

    # -- a question the tab asks (AskUserQuestion)

    QUESTIONS = [
        {"question": "Pick a color", "header": "Color", "multiSelect": False,
         "options": [{"label": "Red"}, {"label": "Blue"}, {"label": "Green"}]},
        {"question": "Pick a size", "header": "Size", "multiSelect": False,
         "options": [{"label": "Small"}, {"label": "Large"}]}]

    def ask_in_tab(self, questions=None, answered=False, qid="tu9"):
        use = {"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": qid, "name": "AskUserQuestion",
             "input": {"questions": questions or self.QUESTIONS}}]}}
        lines = [use]
        if answered:
            lines.append({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": qid, "content": "done"}]}})
        with open(self.path, "a") as f:
            f.write("".join(json.dumps(x) + "\n" for x in lines))

    def asking(self, questions=None, qid="tu9"):
        self.addCleanup(setattr, tc, "ANSWER_STEP", tc.ANSWER_STEP)
        tc.ANSWER_STEP = 0
        chat = self.mirror()
        chat.mirror_poll()
        self.ask_in_tab(questions, qid=qid)
        self.status = "blocked"
        chat.mirror_poll()
        return chat

    def test_a_question_in_the_tab_becomes_a_card_with_its_options(self):
        chat = self.asking()
        (rid, held), = chat.pending.items()
        self.assertEqual(rid, "tab-tu9")
        self.assertEqual(chat.state, "waiting")
        ev = held["ev"]
        self.assertEqual((ev["t"], ev["tool"]), ("ask", "AskUserQuestion"))
        self.assertEqual([q["question"] for q in ev["questions"]], ["Pick a color", "Pick a size"])
        self.assertEqual([o["label"] for o in ev["questions"][0]["options"]], ["Red", "Blue", "Green"])
        n = len(chat.pending)
        chat.mirror_poll()                        # again: still one card
        self.assertEqual(len(chat.pending), n)
        self.assertEqual(len([e for e in chat.events if e["t"] == "ask"]), 1)

    def test_tapping_the_answers_presses_the_keys_that_answer_the_tab(self):
        chat = self.asking()
        code, out = tc.api(self.mgr, "POST", [chat.id, "answer"], {
            "rid": "tab-tu9", "allow": True,
            "answers": {"Pick a color": "Blue", "Pick a size": "Small"}})
        self.assertEqual(code, 200, out)
        self.assertEqual([k for _t, k, _q in self.calls], ["2", "1", "1"])    # Blue, Small, submit
        self.assertEqual(chat.pending, {})
        self.assertEqual(chat.events[-1]["t"], "answered")
        self.assertEqual(chat.events[-1]["answers"], {"Pick a color": "Blue", "Pick a size": "Small"})
        chat.mirror_poll()                        # the transcript is not caught up: no second card
        self.assertEqual(chat.pending, {})
        self.assertEqual(len([e for e in chat.events if e["t"] == "ask"]), 1)

    def test_one_question_needs_no_submit_and_skip_presses_escape(self):
        chat = self.asking(self.QUESTIONS[:1])
        tc.api(self.mgr, "POST", [chat.id, "answer"],
               {"rid": "tab-tu9", "allow": True, "answers": {"Pick a color": "Green"}})
        self.assertEqual([k for _t, k, _q in self.calls], ["3"])
        self.calls.clear()
        self.ask_in_tab(self.QUESTIONS[:1])       # a new question, a new tool id would be used
        chat2 = self.asking(self.QUESTIONS[:1])
        tc.api(self.mgr, "POST", [chat2.id, "answer"], {"rid": "tab-tu9", "allow": False})
        self.assertEqual([k for _t, k, _q in self.calls], ["esc"])

    def test_a_question_with_previews_takes_enter_after_its_number(self):
        # with previews Claude shows them side by side: a number only moves
        # to the option, Enter picks it (seen in Claude Code 2.1.330)
        color = dict(self.QUESTIONS[0], options=[
            {"label": "Red", "preview": "[red]"}, {"label": "Blue", "preview": "[blue]"},
            {"label": "Green", "preview": "[green]"}])
        chat = self.asking([color])
        tc.api(self.mgr, "POST", [chat.id, "answer"],
               {"rid": "tab-tu9", "allow": True, "answers": {"Pick a color": "Green"}})
        self.assertEqual([k for _t, k, _q in self.calls], ["3", "enter"])
        self.calls.clear()
        self.ask_in_tab([color, self.QUESTIONS[1]])
        chat2 = self.asking([color, self.QUESTIONS[1]])
        tc.api(self.mgr, "POST", [chat2.id, "answer"], {
            "rid": "tab-tu9", "allow": True,
            "answers": {"Pick a color": "Blue", "Pick a size": "Large"}})
        self.assertEqual([k for _t, k, _q in self.calls], ["2", "enter", "2", "1"])

    def test_a_wrong_answer_is_refused_and_the_card_stays(self):
        chat = self.asking()
        code, out = tc.api(self.mgr, "POST", [chat.id, "answer"], {
            "rid": "tab-tu9", "allow": True, "answers": {"Pick a color": "Purple"}})
        self.assertEqual(code, 409)
        self.assertEqual(self.calls, [])
        self.assertIn("tab-tu9", chat.pending)

    def test_the_card_goes_when_the_tab_is_answered_there(self):
        chat = self.asking()
        self.ask_in_tab(answered=True)             # not the same tool id, so add the result for tu9
        with open(self.path, "a") as f:
            f.write(json.dumps({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "tu9", "content": "x"}]}}) + "\n")
        self.status = "working"
        chat.mirror_poll()
        self.assertEqual(chat.pending, {})
        self.assertEqual(chat.events[-1]["t"], "answered")

    def test_a_question_answered_at_the_desk_is_not_answered_again(self):
        # the card is up, the tab was answered at the desk, the phone has not
        # looked again yet: a tap must not press keys into the next prompt
        chat = self.asking()
        with open(self.path, "a") as f:
            f.write(json.dumps({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "tu9", "content": "x"}]}}) + "\n")
        self.status = "working"
        code, out = tc.api(self.mgr, "POST", [chat.id, "answer"], {
            "rid": "tab-tu9", "allow": False})
        self.assertEqual(code, 409)
        self.assertIn("no longer", out["error"])
        self.assertEqual(self.calls, [])
        self.assertEqual(chat.pending, {})

    def test_no_card_for_an_answered_or_oversized_question(self):
        chat = self.mirror()
        chat.mirror_poll()
        self.ask_in_tab(answered=True)
        self.status = "blocked"
        chat.mirror_poll()
        self.assertEqual(chat.pending, {})
        too_many = [dict(self.QUESTIONS[0], options=[{"label": str(i)} for i in range(5)])]
        self.screen = [" Pick a color", " ❯ 1. 0", "   2. 1", " Esc to cancel"]
        chat2 = self.asking(too_many, qid="tu10")
        self.assertEqual(chat2.pending, {})

    def test_multi_select_question_card_toggles_and_submits(self):
        multi = [dict(self.QUESTIONS[0], multiSelect=True)]
        chat = self.asking(multi)
        self.assertIn("tab-tu9", chat.pending)
        code, out = tc.api(self.mgr, "POST", [chat.id, "answer"], {
            "rid": "tab-tu9", "allow": True,
            "answers": {"Pick a color": ["Red", "Green", "Red"]}})
        self.assertEqual(code, 200, out)
        # duplicate "Red" is deduplicated; Right enters the Submit tab and "1" submits
        self.assertEqual([k for _t, k, _q in self.calls], ["1", "3", "right", "1"])
        self.assertEqual(chat.events[-1]["answers"], {"Pick a color": ["Red", "Green", "Red"]})
        self.calls.clear()
        chat2 = self.asking(multi, qid="tu10")
        self.assertEqual(tc.api(self.mgr, "POST", [chat2.id, "answer"], {
            "rid": "tab-tu10", "allow": True, "answers": {"Pick a color": []}})[0], 409)
        self.assertEqual(tc.api(self.mgr, "POST", [chat2.id, "answer"], {
            "rid": "tab-tu10", "allow": True, "answers": {"Pick a color": ["Purple"]}})[0], 409)
        self.assertIn("tab-tu10", chat2.pending)
        self.assertEqual(self.calls, [])
        self.assertEqual(tc.api(self.mgr, "POST", [chat2.id, "answer"], {
            "rid": "tab-tu10", "allow": False})[0], 200)
        self.assertEqual([k for _t, k, _q in self.calls], ["esc"])

    def test_mixed_multi_and_single_select_questions_press_right_then_submit(self):
        mixed = [dict(self.QUESTIONS[0], multiSelect=True), self.QUESTIONS[1]]
        chat = self.asking(mixed)
        code, out = tc.api(self.mgr, "POST", [chat.id, "answer"], {
            "rid": "tab-tu9", "allow": True,
            "answers": {"Pick a color": ["Red", "Blue"], "Pick a size": "Small"}})
        self.assertEqual(code, 200, out)
        self.assertEqual([k for _t, k, _q in self.calls], ["1", "2", "right", "1", "1"])

    def test_answered_tab_question_does_not_fall_back_to_screen_card(self):
        self.screen = [" Pick a color", " ❯ 1. Red", "   2. Blue", " Esc to cancel"]
        chat = self.asking(self.QUESTIONS[:1])
        code, out = tc.api(self.mgr, "POST", [chat.id, "answer"], {"rid": "tab-tu9", "allow": False})
        self.assertEqual(code, 200, out)
        self.assertEqual(chat.pending, {})
        # transcript has not caught up yet: must not pop up a duplicate scr-... card
        chat.mirror_poll()
        self.assertEqual(chat.pending, {})

    def test_orphaned_ask_before_later_turn_does_not_block_screen_menu(self):
        chat = self.mirror()
        chat.mirror_poll()
        self.ask_in_tab(self.QUESTIONS[:1])      # orphaned question (never received tool_result)
        with open(self.path, "a") as f:
            f.write(json.dumps({"type": "user", "message": {"content": "continue"}}) + "\n")
        self.status = "blocked"
        self.screen = PERMISSION_SCREEN
        chat.mirror_poll()
        self.assertEqual(len(chat.pending), 1)
        ev = next(iter(chat.pending.values()))["ev"]
        self.assertTrue(ev["rid"].startswith("scr-"))

    def test_typing_waits_while_the_card_is_open(self):
        chat = self.asking()
        code, out = tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "hello"})
        self.assertEqual(code, 409)
        self.assertIn("card", out["error"])
        self.assertEqual(self.calls, [])

    def test_state_follows_the_tab(self):
        chat = self.mirror()
        for tab, want in (("working", "working"), ("blocked", "waiting"), ("idle", "idle")):
            self.status = tab
            chat.mirror_poll()
            self.assertEqual(chat.state, want)

    def test_typing_goes_to_the_tab_with_no_bubble_of_its_own(self):
        chat = self.mirror()
        n = len(chat.events)
        code, _ = tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "go on"})
        self.assertEqual(code, 200)
        self.assertEqual(self.calls, [("go on", None, True)])
        self.assertEqual(len(chat.events), n)
        self.status = "working"
        tc.api(self.mgr, "POST", [chat.id, "stop"], {})
        self.assertEqual(self.calls[-1], (None, "esc", False))

    def test_stop_presses_esc_only_while_the_tab_works(self):
        chat = self.mirror()
        self.assertFalse(chat.interrupt())                  # idle: Esc would open Rewind
        self.status = "working"
        self.assertTrue(chat.interrupt())
        self.assertFalse(chat.interrupt())                  # tapped again at once: one Esc
        self.assertEqual([k for _t, k, _q in self.calls], ["esc"])
        chat._esc_at -= tc.STOP_AGAIN
        old = self.mgr.tab_hook
        self.mgr.tab_hook = lambda tab, text=None, key=None, **kw: (503, {}) if key else old(tab, text, key, **kw)
        self.assertFalse(chat.interrupt())                  # tabit busy: the Esc did not go
        self.mgr.tab_hook = old
        self.status = "blocked"                             # a question: Esc says no
        self.assertTrue(chat.interrupt())
        self.assertEqual([k for _t, k, _q in self.calls], ["esc", "esc"])

    def test_only_a_claude_or_codex_tab(self):
        old = self.mgr.tab_hook
        self.mgr.tab_hook = lambda tab, *a, **k: dict(old(tab), cli="")
        self.assertEqual(self.mgr.create({"tab": {"id": "t1"}})[0], 400)
        self.mgr.tab_hook = old
        self.assertEqual(self.mgr.create({"tab": {"id": "zz"}})[0], 400)
        self.assertEqual(self.mgr.create({"tab": {"id": "a b;rm"}})[0], 400)

    def test_a_mirror_joins_a_group_and_hears_it_through_its_tab(self):
        chat = self.mirror()
        chat.mirror_poll()
        bob = self.new(title="Bob")
        code, out = self.mgr.create_group({"title": "Team", "members": [chat.id, bob.id]})
        self.assertEqual(code, 200, out)
        group = self.mgr.groups[out["group"]["id"]]
        group.send("@mot hello")
        text, key, queue = self.calls[-1]
        self.assertTrue(queue)
        self.assertIn("[user]: hello", text)                   # typed into the tab
        with open(self.path, "a") as f:                         # the tab answers, naming bob
            f.write(json.dumps({"type": "user", "message": {"content": text}}) + "\n")
            f.write(json.dumps({"type": "assistant", "message": {"content": [
                {"type": "text", "text": "@bob: can you check it"}]}}) + "\n")
        chat.mirror_poll()
        self.assertIn(("mot", "@bob: can you check it"),
                      [(e["name"], e["text"]) for e in group.events if e["t"] == "say"])
        self.assertTrue(wait(lambda: any(e["t"] == "relay" and e["to"] == "bob" for e in group.events)))
        self.assertTrue(wait(lambda: any("[mot]: @bob: can you check it" in e["text"]
                                         for e in bob.events if e["t"] == "user")))

    def test_what_the_tab_is_asked_at_the_desk_stays_out_of_the_group(self):
        chat = self.mirror()
        chat.mirror_poll()
        bob = self.new(title="Bob")
        code, out = self.mgr.create_group({"title": "Team", "members": [chat.id, bob.id]})
        group = self.mgr.groups[out["group"]["id"]]
        with open(self.path, "a") as f:                         # typed at the desk
            f.write(json.dumps({"type": "user", "message": {"content": "just for you"}}) + "\n")
            f.write(json.dumps({"type": "assistant", "message": {"content": [
                {"type": "text", "text": "@bob: a private answer"}]}}) + "\n")
        chat.mirror_poll()
        time.sleep(0.3)
        self.assertEqual([e for e in group.events if e["t"] in ("say", "relay")], [])
        self.assertFalse(any(e["t"] == "user" for e in bob.events))

    def test_notes_and_tool_results_in_a_group_turn_keep_it_the_groups(self):
        chat = self.mirror()
        chat.mirror_poll()
        bob = self.new(title="Bob")
        code, out = self.mgr.create_group({"title": "Team", "members": [chat.id, bob.id]})
        group = self.mgr.groups[out["group"]["id"]]
        group.send("@mot look")
        with open(self.path, "a") as f:
            for raw in ({"type": "user", "message": {"content": self.calls[-1][0]}},
                        {"type": "user", "message": {"content": "<system-reminder>x</system-reminder>"}},
                        {"type": "user", "message": {"content": [
                            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}},
                        {"type": "assistant", "message": {"content": [
                            {"type": "text", "text": "seen it"}]}}):
                f.write(json.dumps(raw) + "\n")
        chat.mirror_poll()
        self.assertIn(("mot", "seen it"),
                      [(e["name"], e["text"]) for e in group.events if e["t"] == "say"])

    def group_turn(self, *lines):
        """A mirror in a group, answering the group's question; the lines go
        into its transcript after that question."""
        chat = self.mirror()
        chat.mirror_poll()
        bob = self.new(title="Bob")
        code, out = self.mgr.create_group({"title": "Team", "members": [chat.id, bob.id]})
        group = self.mgr.groups[out["group"]["id"]]
        group.send("@mot look")
        with open(self.path, "a") as f:
            for raw in ({"type": "user", "message": {"content": self.calls[-1][0]}},) + lines:
                f.write(json.dumps(raw) + "\n")
        chat.mirror_poll()
        return chat, group

    @staticmethod
    def aside(text):
        return {"type": "attachment", "attachment": {"type": "queued_command", "commandMode": "prompt",
                                                     "origin": {"kind": "human"}, "prompt": text}}

    @staticmethod
    def answer(text):
        return {"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}

    def says_of(self, group):
        return [(e["name"], e["text"]) for e in group.events if e["t"] == "say"]

    def test_an_aside_typed_at_the_desk_mid_turn_leaves_the_group_its_answer(self):
        chat, group = self.group_turn(self.aside("also tidy up"), self.answer("seen it"))
        self.assertIn(("mot", "seen it"), self.says_of(group))

    def test_a_line_sent_on_to_tabs_leaves_the_group_its_answer(self):
        chat, group = self.group_turn()
        chat.emit({"t": "user", "text": "@beta look", "to": ["beta"]})   # what send_to_tabs shows
        with open(self.path, "a") as f:
            f.write(json.dumps(self.answer("seen it")) + "\n")
        chat.mirror_poll()
        self.assertIn(("mot", "seen it"), self.says_of(group))

    def test_a_group_line_read_mid_turn_makes_the_rest_the_groups(self):
        chat = self.mirror()
        chat.mirror_poll()
        bob = self.new(title="Bob")
        code, out = self.mgr.create_group({"title": "Team", "members": [chat.id, bob.id]})
        group = self.mgr.groups[out["group"]["id"]]
        with open(self.path, "a") as f:
            for raw in ({"type": "user", "message": {"content": "mine only"}}, self.answer("private part"),
                        self.aside("[user]: and the group?"), self.answer("for all")):
                f.write(json.dumps(raw) + "\n")
        chat.mirror_poll()
        self.assertEqual(self.says_of(group), [("mot", "for all")])

    def test_old_lines_of_a_mirror_are_not_passed_on(self):
        # the first look reads the tab's past: it is history, not news
        with open(self.path, "a") as f:
            f.write(json.dumps({"type": "assistant", "message": {"content": [
                {"type": "text", "text": "@bob: an old line"}]}}) + "\n")
        chat, bob = self.mirror(), self.new(title="Bob")
        code, out = self.mgr.create_group({"members": [chat.id, bob.id]})
        group = self.mgr.groups[out["group"]["id"]]
        chat.mirror_poll()
        self.assertEqual([e for e in group.events if e["t"] in ("say", "relay")], [])
        self.assertFalse(any(e["t"] == "user" for e in bob.events))



class CodexMirrorTest(Base):
    """A chat that shows a Codex tab: its bubbles come from the tab's rollout file."""

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        tc.MIRROR_EVERY = 3600       # the tests look by hand
        self.path = os.path.join(self.dir, "rollout.jsonl")
        shutil.copy(os.path.join(os.path.dirname(__file__), "fixtures", "chat",
                                 "codex_rollout.jsonl"), self.path)
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: {
            "title": "MOT", "status": "idle", "transcript": self.path, "cli": "codex"}
        self.mgr.tabs_hook = lambda: [{"id": "t1", "title": "MOT", "cli": "codex"}]

    mirror = MirrorTest.mirror
    texts = MirrorTest.texts

    def raws(self):
        with open(self.path) as f:
            return [json.loads(line) for line in f]

    def test_the_converter_keeps_what_was_said(self):
        got = [e for r in self.raws() for e in tc.transcript_events(r, "codex")]
        # the context Codex adds and its response_item copies are not shown
        self.assertEqual([(e["t"], e.get("text") or e.get("name")) for e in got],
                         [("user", "fix the bug"), ("text", "Looking now."),
                          ("tool", "Bash"), ("result", "a.txt\n"),
                          ("tool", "Bash"), ("result", "cat: b.txt: No such file\n"),
                          ("tool", "Edit"), ("text", "Fixed.")])
        tools = [e for e in got if e["t"] in ("tool", "result")]
        self.assertEqual(tools[0]["summary"], "ls")
        self.assertEqual([e["error"] for e in tools if e["t"] == "result"], [False, True])
        self.assertEqual(tools[4]["summary"], "/home/u/proj/a.txt")
        self.assertTrue(all("ts" in e for e in got))

    def test_an_interrupt_is_a_note(self):
        raw = {"type": "event_msg", "payload": {"type": "turn_aborted", "reason": "interrupted"}}
        self.assertEqual(tc.codex_events(raw), [{"t": "notice", "text": "Interrupted."}])

    def test_the_model_comes_from_the_turn(self):
        self.assertEqual(tc.transcript_model(self.path), "gpt-5.6-luna")

    def test_first_look_shows_the_conversation_then_only_what_is_new(self):
        chat = self.mirror()
        chat.mirror_poll()
        self.assertEqual(self.texts(chat)[0], ("user", "fix the bug"))
        self.assertEqual(chat.meta["tab"].get("model"), "gpt-5.6-luna")
        n = len(chat.events)
        chat.mirror_poll()
        self.assertEqual(len(chat.events), n)

    def test_a_codex_tab_gets_a_chat(self):
        self.mgr.sync_tabs()
        chat = next(c for c in self.mgr.chats.values() if c.mirrored)
        self.assertEqual(chat.meta["tab"]["cli"], "codex")

    def test_its_usage_comes_from_the_rollout(self):
        line = {"timestamp": "2026-11-05T09:31:11.000Z", "type": "event_msg",
                "payload": {"type": "token_count", "rate_limits": {
                    "primary": {"used_percent": 12.4, "window_minutes": 300, "resets_at": 1900000000},
                    "secondary": {"used_percent": 40, "window_minutes": 10080, "resets_at": 1900500000}}}}
        self.assertEqual(tc.codex_limits(line), [{"name": "5h", "pct": 12, "resets": 1900000000},
                                                 {"name": "7d", "pct": 40, "resets": 1900500000}])
        free = {"type": "event_msg", "payload": {"type": "token_count", "rate_limits": {
            "primary": {"used_percent": 6, "window_minutes": 43200}, "secondary": None}}}
        self.assertEqual([w["name"] for w in tc.codex_limits(free)], ["30d"])   # a free plan: one window
        with open(self.path, "a") as f:
            f.write(json.dumps(line) + "\n")
        chat = self.mirror()
        chat.mirror_poll()
        self.assertEqual(self.mgr.usage(), [{"cli": "codex", "account": "",
                                             "windows": tc.codex_limits(line), "ts": tc._raw_time(line)}])
        # kept over a restart: the mirror reads only new lines then
        again = self.make()
        self.addCleanup(again.stop_mirrors)
        self.assertEqual(again.usage()[0]["windows"], tc.codex_limits(line))

    def codex_home(self):
        home = os.path.join(self.dir, "codex-home")
        os.makedirs(home)
        with open(os.path.join(home, "models_cache.json"), "w") as f:
            lv = lambda *e: [{"effort": x} for x in e]
            json.dump({"models": [{"slug": "gpt-a", "display_name": "GPT-A", "visibility": "list",
                                   "supported_reasoning_levels": lv("low", "high", "ultra")},
                                  {"slug": "gpt-b", "display_name": "GPT-B", "visibility": "list",
                                   "supported_reasoning_levels": lv("low", "high")},
                                  {"slug": "gpt-hidden", "visibility": "hide"}]}, f)
        p = mock.patch.dict(os.environ, {"CODEX_HOME": home})
        p.start()
        self.addCleanup(p.stop)

    def test_the_models_are_those_codex_lists(self):
        self.codex_home()
        self.assertEqual(tc.codex_models(), [
            {"name": "", "label": "default", "efforts": ["", "low", "high"]},   # what all take
            {"name": "gpt-a", "label": "GPT-A", "efforts": ["", "low", "high", "ultra"]},
            {"name": "gpt-b", "label": "GPT-B", "efforts": ["", "low", "high"]}])

    def test_the_effort_is_one_the_model_takes(self):
        self.codex_home()
        chat = self.mirror()
        chat.mirror_poll()
        ops = []
        self.mgr.tab_ops = lambda op, target=None, body=None: ops.append((op, body)) or (200, {"ok": True})
        edit = lambda body: tc.api(self.mgr, "POST", [chat.id, "edit"], body)[0]
        self.assertEqual(edit({"model": "gpt-b", "effort": "ultra"}), 400)    # gpt-b has no ultra
        self.assertEqual(edit({"effort": "nope"}), 400)
        self.assertEqual(ops, [])
        self.assertEqual(edit({"model": "gpt-a", "effort": "ultra"}), 200)
        self.assertEqual(edit({"effort": "low"}), 200)                         # the effort alone
        self.assertEqual(ops, [("model", {"model": "gpt-a", "effort": "ultra"}),
                               ("model", {"effort": "low"})])
        self.assertEqual(chat.meta["tab"]["effort"], "low")

    def test_its_login_and_model_switch_as_codex(self):
        self.codex_home()
        chat = self.mirror()
        chat.mirror_poll()                              # it answers as gpt-5.6-luna
        ops = []
        self.mgr.tab_ops = lambda op, target=None, body=None: ops.append((op, body)) or (200, {"ok": True})
        self.mgr.accounts = lambda: [("Work", FAKE)]
        self.mgr.codex_accounts = lambda: [("Home", FAKE)]
        edit = lambda body: tc.api(self.mgr, "POST", [chat.id, "edit"], body)[0]
        self.assertEqual(edit({"model": "opus"}), 400)          # a Claude model
        self.assertEqual(edit({"account": "Work"}), 400)        # a Claude login
        self.assertEqual(edit({"model": "gpt-5.6-luna"}), 200)  # the one it has: nothing to do
        self.assertEqual(ops, [])
        self.assertEqual(edit({"model": "gpt-a", "account": "Home"}), 200)
        self.assertEqual(ops, [("model", {"model": "gpt-a", "account": "Home"})])
        self.assertEqual((chat.meta["tab"]["model"], chat.summary()["account"]), ("gpt-a", "Home"))

    def test_the_page_gets_the_codex_logins_and_models(self):
        self.codex_home()
        self.mgr.codex_accounts = lambda: [("Home", FAKE)]
        with mock.patch.object(tc.shutil, "which", lambda c: "/usr/bin/" + c):
            out = tc.api(self.mgr, "GET", [], None)[1]
        self.assertEqual([a["name"] for a in out["codex_accounts"]], ["", "Home"])
        self.assertEqual([m["name"] for m in out["codex_models"]], ["", "gpt-a", "gpt-b"])
        self.assertEqual(out["efforts"], list(tc.EFFORTS))

    def test_another_ai_tab_gets_none(self):
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: {
            "title": "G", "status": "idle", "transcript": "", "cli": ""}
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "x"}})
        self.assertEqual(code, 400, out)


class SessionListTest(unittest.TestCase):
    """The past conversations of a folder, for the new chat form."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = self.tmp.name

    def write(self, path, lines, mtime):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write("".join(json.dumps(x) + "\n" for x in lines))
        os.utime(path, (mtime, mtime))

    def codex(self, sid, cwd, said, mtime):
        typed = [{"type": "event_msg", "payload": {"type": "item_completed", "item": {
            "type": "UserMessage", "id": "u1", "content": [{"type": "text", "text": said}]}}}] if said else []
        self.write(os.path.join(self.root, "2026", "11", "05", "rollout-2026-11-05T17-30-59-%s.jsonl" % sid),
                   [{"type": "session_meta", "payload": {"id": sid, "cwd": cwd}},
                    {"type": "response_item", "payload": {"type": "message", "role": "user",
                                                          "content": [{"type": "input_text", "text": "# AGENTS.md"}]}}]
                   + typed, mtime)

    def test_codex_lists_the_folders_conversations_newest_first(self):
        self.codex("a" * 36, "/w", "first job", 100)
        self.codex("b" * 36, "/w", "second   job", 200)
        self.codex("c" * 36, "/other", "elsewhere", 300)
        self.codex("d" * 36, "/w", "", 400)               # nobody typed in it: nothing to go on with
        got = tc.codex_sessions("/w", root=self.root)
        self.assertEqual([(s["id"][0], s["title"], s["ts"]) for s in got],
                         [("b", "second job", 200), ("a", "first job", 100)])

    def test_codex_reads_every_rollout_not_only_the_newest(self):
        for i in range(400):                     # another project's, newer
            self.codex("%036d" % i, "/other", "elsewhere", 1000 + i)
        self.codex("e" * 36, "/w", "old one here", 10)
        self.assertEqual([s["title"] for s in tc.codex_sessions("/w", root=self.root)], ["old one here"])

    def test_a_long_session_meta_is_still_read(self):
        # the folder and id come first; the instructions after them run long
        path = os.path.join(self.root, "2026", "11", "05", "rollout-x-%s.jsonl" % ("f" * 36))
        self.write(path, [{"type": "session_meta", "payload": {"id": "f" * 36, "cwd": "/w",
                                                               "base_instructions": {"text": "x" * 50000}}},
                          {"type": "event_msg", "payload": {"type": "item_completed", "item": {
                              "type": "UserMessage", "id": "u", "content": [{"type": "text", "text": "hi"}]}}}], 5)
        self.assertEqual([s["id"] for s in tc.codex_sessions("/w", root=self.root)], ["f" * 36])

    def test_grok_lists_one_conversation_once(self):
        real = os.path.join(self.root, "real")
        os.makedirs(real)
        link = os.path.join(self.root, "link")
        os.symlink(real, link)
        for folder in (link, real):
            self.write(os.path.join(self.root, "g", urllib.parse.quote(folder, safe=""), "1" * 36, "updates.jsonl"),
                       [{"method": "session/update", "params": {"update": {
                           "sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "hi"}}}}], 5)
        self.assertEqual(len(tc.grok_sessions(link, root=os.path.join(self.root, "g"))), 1)

    def test_grok_lists_the_folders_conversations(self):
        def grok(sid, said, mtime, hidden=False):
            self.write(os.path.join(self.root, urllib.parse.quote("/w", safe=""), sid, "updates.jsonl"),
                       [{"method": "session/update", "params": {"update": {
                           "sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": said},
                           "_meta": {"hideFromScrollback": hidden}}}}], mtime)
        grok("1" * 36, "hello grok", 100)
        grok("2" * 36, "a note Grok wrote itself", 200, hidden=True)
        self.assertEqual([(s["id"], s["title"]) for s in tc.grok_sessions("/w", root=self.root)],
                         [("1" * 36, "hello grok")])
        self.assertEqual(tc.grok_sessions("/nowhere", root=self.root), [])


class GrokMirrorTest(Base):
    """A chat that shows a Grok tab: its bubbles come from the session's updates.jsonl."""

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        tc.MIRROR_EVERY = 3600       # the tests look by hand
        self.path = os.path.join(self.dir, "updates.jsonl")
        shutil.copy(os.path.join(os.path.dirname(__file__), "fixtures", "chat",
                                 "grok_updates.jsonl"), self.path)
        self.status, self.calls, self.box = "idle", [], "❯"

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                return dict({"title": "Fox", "status": self.status, "transcript": self.path, "cli": "grok"},
                            **({"screen": ["Worked for 3s", "minimal · /help", self.box,
                                           "Grok 4.7 (high) · always-approve"]} if screen else {}))
            self.calls.append((text, key, queue))
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        self.mgr.tabs_hook = lambda: [{"id": "t1", "title": "Fox", "cli": "grok"}]

    mirror = MirrorTest.mirror
    texts = MirrorTest.texts

    def test_the_converter_keeps_what_was_said(self):
        with open(self.path) as f:
            got = [e for line in f for e in tc.transcript_events(json.loads(line), "grok")]
        # its thinking, its own notes and an image are not shown
        self.assertEqual([(e["t"], e.get("text") or e.get("name")) for e in got],
                         [("user", "fix the bug"), ("text", "Looking now."),
                          ("tool", "Bash"), ("result", "a.txt"),
                          ("tool", "Read"), ("result", "No such file: /home/u/proj/b.txt"),
                          ("tool", "Edit"), ("result", got[7]["text"]),
                          ("tool", "LS"), ("result", "- /home/u/proj/\n  - a.txt"),
                          ("text", "Fixed."), ("user", "and this one"),
                          ("notice", "Interrupted.")])
        tools = [e for e in got if e["t"] in ("tool", "result")]
        self.assertEqual([e["summary"] for e in tools if e["t"] == "tool"],
                         ["ls", "/home/u/proj/b.txt", "/home/u/proj/a.txt", "/home/u/proj"])
        self.assertEqual([e["error"] for e in tools if e["t"] == "result"], [False, True, False, False])
        self.assertIn("-x = 1\n+x = 2", got[7]["text"])            # an edit shows its diff
        self.assertEqual(got[0]["ts"], 1793000001)                  # Grok's time: epoch seconds

    def test_a_result_kept_only_in_raw_output_is_shown(self):
        def result(raw, status="completed"):
            line = {"method": "session/update", "params": {"update": {
                "sessionUpdate": "tool_call_update", "toolCallId": "c", "status": status, "rawOutput": raw}}}
            return tc.grok_events(line)[0]["text"]
        self.assertEqual(result({"type": "ListDir", "NotFound": "Error: /x does not exist."}, "failed"),
                         "Error: /x does not exist.")
        self.assertEqual(result({"type": "KillTask", "Result": {"outcome": "killed",
                                                               "message": "Task was terminated"}}),
                         "Task was terminated")
        self.assertEqual(result({"type": "Bash", "output_for_prompt": "boom"}, "failed"), "boom")
        self.assertEqual(result({"type": "Bash", "output_for_prompt": "", "exit_code": 2}, "failed"),
                         "exit code 2")
        self.assertEqual(result({"action": {"type": "search", "query": "tabit grok",
                                            "sources": [{"type": "url", "url": "https://a.example/"}]}}),
                         "tabit grok\nhttps://a.example/")

    def test_an_error_ends_the_turn_with_why(self):
        raw = {"method": "_x.ai/session/update", "params": {"update": {
            "sessionUpdate": "turn_completed", "stop_reason": "error",
            "agent_result": "API error (status 402): balance exhausted"}}}
        self.assertEqual(tc.grok_events(raw), [
            {"t": "error", "text": "Grok stopped: API error (status 402): balance exhausted"}])

    def test_the_model_comes_from_the_last_prompt(self):
        self.assertEqual(tc.transcript_model(self.path), "grok-4.8")

    def test_a_grok_tab_gets_a_chat_that_shows_it(self):
        self.mgr.sync_tabs()
        chat = next(c for c in self.mgr.chats.values() if c.mirrored)
        self.assertEqual(chat.meta["tab"]["cli"], "grok")
        chat.mirror_poll()
        self.assertEqual(self.texts(chat)[:2], [("user", "fix the bug"), ("text", "Looking now.")])
        self.assertEqual(chat.meta["tab"].get("model"), "grok-4.8")
        self.assertEqual(self.mgr.listing()[0]["tab"]["cli"], "grok")

    def test_a_message_is_typed_into_the_tab(self):
        chat = self.mirror()
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "go on"})[0], 200)
        self.assertEqual(self.calls, [("go on", None, True)])

    def test_stop_presses_ctrl_c_once_while_grok_works(self):
        # Esc never stops a Grok turn
        self.addCleanup(setattr, tc, "GROK_STOP_LOOK", tc.GROK_STOP_LOOK)
        tc.GROK_STOP_LOOK = 0.05
        chat = self.mirror()
        self.assertFalse(chat.interrupt())                   # idle: nothing to stop
        self.status = "blocked"
        self.assertFalse(chat.interrupt())                   # it asks: Ctrl+C would only open a panel
        self.status, self.box = "working", "❯ half a line typed at the desk"
        self.assertFalse(chat.interrupt())                   # Ctrl+C would only clear the draft
        self.box = "❯"
        self.assertTrue(chat.interrupt())
        self.assertFalse(chat.interrupt())                   # again soon: it heads for quitting Grok
        self.assertEqual([k for _t, k, _q in self.calls], ["ctrl-c"])
        # still working a moment later (a panel about its sub-agents): the chat says so
        self.assertTrue(wait(lambda: any(e["t"] == "notice" and "not stopped" in e["text"]
                                         for e in chat.events)))
        chat._esc_at -= tc.GROK_STOP_AGAIN
        n = len(chat.events)
        self.assertTrue(chat.interrupt())
        self.status = "idle"                                 # this time it stopped
        time.sleep(0.2)
        self.assertEqual(len(chat.events), n)

    def test_no_login_model_commands_or_usage_of_its_own(self):
        chat = self.mirror()
        chat.mirror_poll()
        ops = []
        self.mgr.tab_ops = lambda op, target=None, body=None: ops.append(op) or (200, {"ok": True})
        edit = lambda body: tc.api(self.mgr, "POST", [chat.id, "edit"], body)[0]
        self.assertEqual(edit({"model": "opus"}), 400)
        self.assertEqual(edit({"effort": "high"}), 400)
        self.assertEqual(edit({"account": "Work"}), 400)
        self.assertEqual(edit({"title": "Fox 2"}), 200)              # its name still changes
        self.assertEqual(ops, ["rename"])
        self.assertEqual(chat.commands(), {"cli": "grok", "builtins": [], "skills": []})

    def test_its_usage_is_asked_of_grok(self):
        chat = self.mirror()
        chat.mirror_poll()
        self.assertEqual(self.mgr.usage(), [{"cli": "grok", "account": "", "windows": [], "ts": 0}])
        week = [{"name": "7d", "pct": 16, "resets": 1794744301.0}]
        asked = []
        self.mgr.grok_usage = lambda: asked.append(1) or week
        self.mgr.usage()
        self.assertTrue(wait(lambda: self.mgr.usage()[0]["windows"] == week))
        saved = os.path.join(self.mgr.root, "usage.json")
        self.assertTrue(wait(lambda: os.path.exists(saved) and not os.path.exists(saved + ".tmp")))
        self.mgr.usage()
        self.assertEqual(len(asked), 1)                  # not again for GROK_ASK seconds

    def test_billing_is_read_as_a_window(self):
        billing = {"config": {"creditUsagePercent": 16.4, "currentPeriod": {
            "type": "USAGE_PERIOD_TYPE_WEEKLY", "start": "2026-11-08T12:05:01.043+00:00",
            "end": "2026-11-15T12:05:01.043+00:00"}}, "subscription_tier": "SuperGrok"}
        self.assertEqual(tc.grok_limits(billing), [{"name": "7d", "pct": 16, "resets": 1794744301.0}])
        self.assertEqual(tc.grok_limits({"config": {}}), [])
        self.assertEqual(tc.grok_limits(None), [])

    def test_a_grok_with_no_screen_is_asked(self):
        fake = os.path.join(self.dir, "grok")
        with open(fake, "w") as f:
            f.write("#!/usr/bin/env python3\n"
                    "import json, sys\n"
                    "assert sys.argv[1:] == ['agent', '--no-leader', 'stdio'], sys.argv\n"
                    "for line in sys.stdin:\n"
                    "    m = json.loads(line)\n"
                    "    if m['method'] == 'initialize':\n"
                    "        print(json.dumps({'jsonrpc': '2.0', 'method': '_x.ai/models/update', 'params': {}}))\n"
                    "        print(json.dumps({'jsonrpc': '2.0', 'id': m['id'], 'result': {}}), flush=True)\n"
                    "    else:\n"
                    "        print(json.dumps({'jsonrpc': '2.0', 'id': m['id'], 'result': {'config': {\n"
                    "            'creditUsagePercent': 40, 'currentPeriod': {'type': 'USAGE_PERIOD_TYPE_MONTHLY',\n"
                    "            'end': '2026-12-01T00:00:00+00:00'}}}}), flush=True)\n")
        os.chmod(fake, 0o755)
        self.assertEqual(tc.grok_usage(fake), [{"name": "30d", "pct": 40, "resets": 1796083200.0}])
        self.assertIsNone(tc.grok_usage(os.path.join(self.dir, "none")))

    def test_a_grok_that_never_answers_goes_with_its_helpers(self):
        mark = "tabit-grok-helper-%d" % os.getpid()
        fake = os.path.join(self.dir, "grok")
        with open(fake, "w") as f:
            f.write("#!/bin/bash\nexec -a %s sleep 300 &\nsleep 300\n" % mark)
        os.chmod(fake, 0o755)
        start = time.time()
        self.assertIsNone(tc.grok_usage(fake, wait=0.5))
        self.assertLess(time.time() - start, 5)
        self.assertTrue(wait(lambda: subprocess.run(["pgrep", "-f", mark], capture_output=True).returncode != 0))

    def test_a_reply_line_calls_another_tab(self):
        other = os.path.join(self.dir, "beta.jsonl")
        shutil.copy(os.path.join(HERE, "fixtures", "chat", "tab_transcript.jsonl"), other)
        old = self.mgr.tab_hook

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if tab == "t2" and text is None and key is None:
                return {"title": "Beta", "status": "idle", "transcript": other, "cli": "claude"}
            return old(tab, text, key, queue, screen)
        self.mgr.tab_hook = hook
        self.mgr.tabs_hook = lambda: [{"id": "t1", "title": "Fox", "cli": "grok"},
                                      {"id": "t2", "title": "Beta", "cli": "claude"}]
        self.mgr.sync_tabs()
        fox = next(c for c in self.mgr.chats.values() if c.meta["tab"]["id"] == "t1")
        fox.mirror_poll()
        with open(self.path, "a") as f:
            f.write(json.dumps({"timestamp": 1793000100, "method": "session/update", "params": {
                "update": {"sessionUpdate": "agent_message_chunk",
                           "content": {"type": "text", "text": "@beta: can you look?"}}}}) + "\n")
        fox.mirror_poll()
        self.assertIn(("[from @fox]: @beta: can you look?", None, True), self.calls)


AGY_PERMISSION_SCREEN = [
    "> Run exactly this shell command: `date +%m`",
    "● Ran (date +%m) (ctrl+o to expand)",
    "Command",
    "────────────────────────────────────────────────────────────────────────────",
    "Requesting permission for:",
    "   date +%m",
    "Run this command?",
    "> 1. Yes, run command",
    "  2. Yes, and always allow in this conversation for commands that start with",
    "'date'",
    "  3. Yes, and always allow for commands that start with 'date' (Persist to",
    "settings.json)",
    "  4. No, cancel",
    "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
    "esc to cancel                                        Gemini 3.8 Flash · high",
]


AGY_QUESTION_SCREEN = [   # agy 1.5's ask_question tool: a form, one question at a time
    "? Which release channel? (decides where tabit",
    "looks for updates)",
    "? How should a switch behave?",
    "",
    "Question",
    "────────────────────────────────────────────────────────────────────────────",
    "",
    "Question 1/2: Which release channel? (decides where tabit",
    "looks for updates)",
    "",
    "> 1. (Recommended) GitHub Pre-release (Stable sees only releases; Develop",
    "sees pre-releases too)",
    "  2. Git branch HEAD",
    "  3. Both",
    "  4. Write-in...",
    "",
    "  ↑/↓ Navigate · → Next · enter Select · esc Skip · ctrl+r Review",
    "esc to cancel    auto · Orchestrator · Gemini 4 Neon · high · 1 task(s) · /tasks",
]


AGY_TRUST_SCREEN = [
    "Accessing workspace:",
    "",
    "/home/user/project",
    "",
    "Do you trust the contents of this project?",
    "",
    "Antigravity CLI requires permission to read, edit, and execute files here.",
    "",
    "> Yes, I trust this folder",
    "  No, exit",
    "",
    "  \u2191/\u2193 Navigate \u00b7 enter Confirm",
    "                                        auto \u00b7 Gemini 4 Neon \u00b7 high",
]


class AgyMirrorTest(Base):
    """A chat that shows an Antigravity (agy) tab: its bubbles come from the
    conversation's transcript.jsonl."""

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        self.addCleanup(setattr, tc, "ANSWER_STEP", tc.ANSWER_STEP)
        tc.MIRROR_EVERY = 3600       # the tests look by hand
        tc.ANSWER_STEP = 0
        self.path = os.path.join(self.dir, "transcript.jsonl")
        shutil.copy(os.path.join(os.path.dirname(__file__), "fixtures", "chat",
                                 "agy_transcript.jsonl"), self.path)
        self.status, self.screen, self.calls = "idle", [], []

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                info = {"title": "Owl", "status": self.status, "transcript": self.path, "cli": "agy"}
                if self.status == "blocked" or screen:
                    info["screen"] = self.screen
                return info
            self.calls.append((text, key, queue))
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        self.mgr.tabs_hook = lambda: [{"id": "t1", "title": "Owl", "cli": "agy"}]

    mirror = MirrorTest.mirror
    texts = MirrorTest.texts

    def test_the_converter_keeps_what_was_said(self):
        with open(self.path) as f:
            got = [e for line in f for e in tc.transcript_events(json.loads(line), "agy")]
        # its thinking, the notes it adds to a prompt and its system notes are not shown
        self.assertEqual([(e["t"], e.get("text") or e.get("name")) for e in got],
                         [("user", "fix the bug"), ("text", "Looking now."),
                          ("tool", "Bash"), ("tool", "Read"),
                          ("result", "Command exited with code 0.\n\nCommand output:\na.txt"),
                          ("result", "file does not exist"),
                          ("tool", "Edit"), ("result", "Edited file."),
                          ("text", "Fixed."), ("user", "and this one"),
                          ("notice", "Interrupted.")])
        tools = [e for e in got if e["t"] == "tool"]
        results = [e for e in got if e["t"] == "result"]
        # a tool's result is the step right after it, in order
        self.assertEqual([e["id"] for e in tools], [e["id"] for e in results])
        self.assertEqual([e["summary"] for e in tools], ["ls", "/home/u/proj/b.txt", "/home/u/proj/a.txt"])
        self.assertEqual([e["error"] for e in results], [False, True, False])
        self.assertEqual(tools[0]["detail"], "ls")
        self.assertEqual(json.loads(tools[2]["detail"])["file_path"], "/home/u/proj/a.txt")
        self.assertEqual(got[0]["ts"], 1795417736)          # created_at, in UTC

    def test_other_errors_are_a_note(self):
        raw = {"type": "ERROR_MESSAGE", "error": "API error (attempt 1): UNAVAILABLE (code 503)\nmore"}
        self.assertEqual(tc.agy_events(raw), [
            {"t": "notice", "text": "Antigravity: API error (attempt 1): UNAVAILABLE (code 503)"}])

    def test_user_input_media_attachments_are_shown(self):
        raw = {
            "type": "USER_INPUT",
            "content": "<USER_REQUEST>\ntest\n</USER_REQUEST>\n<ADDITIONAL_METADATA>...</ADDITIONAL_METADATA>",
            "media": [
                {"mime_type": "image/jpeg", "uri": "/home/u/.gemini/a.jpg"},
                {"mime_type": "image/jpeg", "uri": "/home/u/.gemini/b.jpg"},
            ],
        }
        self.assertEqual(
            tc.agy_events(raw),
            [{"t": "user", "text": "test\n/home/u/.gemini/a.jpg\n/home/u/.gemini/b.jpg"}],
        )
        # empty request text with attached media still renders the URIs
        raw_only = {
            "type": "USER_INPUT",
            "content": "<USER_REQUEST>\n\n</USER_REQUEST>",
            "media": [{"mime_type": "image/png", "uri": "/home/u/.gemini/c.png"}],
        }
        self.assertEqual(tc.agy_events(raw_only), [{"t": "user", "text": "/home/u/.gemini/c.png"}])
        # a URI already mentioned in the text is not duplicated
        raw_dup = {
            "type": "USER_INPUT",
            "content": "<USER_REQUEST>\n/home/u/.gemini/a.jpg look\n</USER_REQUEST>",
            "media": [{"mime_type": "image/jpeg", "uri": "/home/u/.gemini/a.jpg"}],
        }
        self.assertEqual(tc.agy_events(raw_dup), [{"t": "user", "text": "/home/u/.gemini/a.jpg look"}])

    def test_the_model_comes_from_the_last_answer(self):
        self.assertEqual(tc.transcript_model(self.path), "gemini-4-neon")

    def test_an_agy_tab_gets_a_chat_that_shows_it(self):
        self.mgr.sync_tabs()
        chat = next(c for c in self.mgr.chats.values() if c.mirrored)
        self.assertEqual(chat.meta["tab"]["cli"], "agy")
        chat.mirror_poll()
        self.assertEqual(self.texts(chat)[:2], [("user", "fix the bug"), ("text", "Looking now.")])
        self.assertEqual(chat.meta["tab"].get("model"), "gemini-4-neon")
        with open(self.path, "a") as f:                 # it goes on: only the new step comes
            f.write(json.dumps({"step_index": 11, "type": "PLANNER_RESPONSE", "content": "Done.",
                                "created_at": "2026-11-23T07:10:00Z"}) + "\n")
        chat.mirror_poll()
        self.assertEqual(self.texts(chat)[-1], ("text", "Done."))
        self.assertEqual(sum(1 for t in self.texts(chat) if t == ("text", "Fixed.")), 1)

    def test_a_message_is_typed_into_the_tab(self):
        chat = self.mirror()
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "go on"})[0], 200)
        self.assertEqual(self.calls, [("go on", None, True)])

    def test_stop_presses_esc_while_it_works(self):
        chat = self.mirror()
        self.assertFalse(chat.interrupt())              # idle: nothing to stop
        self.status = "working"
        self.assertTrue(chat.interrupt())
        self.assertEqual(self.calls, [(None, "esc", False)])

    def test_its_permission_menu_is_read(self):
        menu = tc.screen_prompt(AGY_PERMISSION_SCREEN, "agy")
        self.assertEqual(menu["question"], "Run this command?")
        self.assertEqual(menu["numbers"], [1, 2, 3, 4])
        self.assertEqual(menu["options"], [
            "Yes, run command",
            "Yes, and always allow in this conversation for commands that start with 'date'",
            "Yes, and always allow for commands that start with 'date' (Persist to settings.json)",
            "No, cancel"])
        self.assertEqual(menu["selected"], 0)
        self.assertIn("date +%m", menu["detail"])
        self.assertTrue(menu["detail"].startswith("Requesting permission for:"), menu["detail"])
        # another row picked: the arrows moved it
        moved = [r.replace("> 1.", "  1.") if r.startswith("> 1.") else
                 "> " + r.lstrip() if r.lstrip().startswith("3.") else r for r in AGY_PERMISSION_SCREEN]
        self.assertEqual(tc.screen_prompt(moved, "agy")["selected"], 2)
        # Claude's reading does not take it, nor agy's the others
        self.assertIsNone(tc.screen_prompt(AGY_PERMISSION_SCREEN))

    def test_its_box_and_its_lists_are_no_menu(self):
        box = ["────", "> 1. fix the build", "────", "? for shortcuts      Gemini 3.8 Flash · high"]
        self.assertIsNone(tc.screen_prompt(box, "agy"))
        said = ["  Steps:", "> 1. one", "  2. two", "", "> "]
        self.assertIsNone(tc.screen_prompt(said, "agy"))

    def test_its_permission_menu_is_a_card_answered_with_a_number(self):
        chat = self.mirror()
        self.status, self.screen = "blocked", AGY_PERMISSION_SCREEN
        chat.mirror_poll()
        ev = next(iter(chat.view()["pending"]))
        self.assertEqual(ev["questions"][0]["question"], "Run this command?")
        self.assertTrue(chat.answer(ev["rid"], True, answers={"Run this command?": "Yes, run command"}))
        self.assertEqual(self.calls, [(None, "1", False)])
        self.calls.clear()
        self.status = "working"
        chat.mirror_poll()
        self.status = "blocked"
        chat.mirror_poll()
        ev = next(iter(chat.view()["pending"]))
        chat.answer(ev["rid"], False)
        self.assertEqual(self.calls, [(None, "4", False)])     # its No

    def test_its_ask_question_form_is_a_card_answered_with_the_arrows(self):
        menu = tc.screen_prompt(AGY_QUESTION_SCREEN, "agy")
        self.assertEqual(menu["question"],
                         "Which release channel? (decides where tabit looks for updates)")
        self.assertEqual(menu["options"], [
            "(Recommended) GitHub Pre-release (Stable sees only releases; Develop sees pre-releases too)",
            "Git branch HEAD", "Both"])                 # Write-in needs typing: not on the card
        self.assertEqual((menu["numbers"], menu["selected"]), ([None, None, None], 0))
        chat = self.mirror()
        self.status, self.screen = "blocked", AGY_QUESTION_SCREEN
        chat.mirror_poll()
        ev = next(iter(chat.view()["pending"]))
        q = ev["questions"][0]["question"]
        self.assertTrue(chat.answer(ev["rid"], True, answers={q: "Both"}))
        self.assertEqual(self.calls, [(None, "down", False), (None, "down", False),
                                      (None, "enter", False)])
        # Skip presses its Esc ("esc Skip"), so the form moves on and one can type again
        self.calls.clear()
        self.status = "working"
        chat.mirror_poll()
        self.status = "blocked"
        chat.mirror_poll()
        ev = next(iter(chat.view()["pending"]))
        chat.answer(ev["rid"], False)
        self.assertEqual(self.calls, [(None, "esc", False)])

    def test_its_trust_question_is_a_card_answered_with_the_arrows(self):
        menu = tc.screen_prompt(AGY_TRUST_SCREEN, "agy")
        self.assertEqual(menu["question"], "Do you trust the contents of this project?")
        self.assertEqual(menu["options"], ["Yes, I trust this folder", "No, exit"])
        self.assertEqual((menu["numbers"], menu["selected"]), ([None, None], 0))
        self.assertIsNone(tc.screen_prompt(AGY_TRUST_SCREEN[:-2], "agy"))   # no hint line
        box = ["\u2500\u2500\u2500\u2500", "> hello", "\u2500\u2500\u2500\u2500", "", "  \u2191/\u2193 Navigate"]
        self.assertIsNone(tc.screen_prompt(box, "agy"))                     # one row only
        chat = self.mirror()
        self.status, self.screen = "blocked", AGY_TRUST_SCREEN
        chat.mirror_poll()
        ev = next(iter(chat.view()["pending"]))
        q = ev["questions"][0]["question"]
        self.assertTrue(chat.answer(ev["rid"], True, answers={q: "No, exit"}))
        self.assertEqual(self.calls, [(None, "down", False), (None, "enter", False)])


AGY_MODELS_OUT = """gemini-4-neon-high\tGemini 4 Neon (High)
gemini-4-neon-low\tGemini 4 Neon (Low)
gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)
gemini-pro-orchestrator-neon\tOrchestrator (Neon)
gemini-3.8-flash-high\tGemini 3.8 Flash (High)
gpt-oss-120b-medium\tGPT-OSS 120B (Medium)
Fetching available models...
"""


class AgyModelTest(Base):
    """An agy tab's model and effort: what agy offers, and a switch from the chat."""

    def test_its_models_are_families_with_their_efforts(self):
        rows = tc.agy_model_rows(AGY_MODELS_OUT)
        self.assertEqual(rows[0], {"name": "", "label": "default", "efforts": [""]})
        self.assertEqual(rows[1:], [
            {"name": "gemini-4-neon", "label": "Gemini 4 Neon", "efforts": ["", "low", "high", "xhigh"]},
            {"name": "gemini-pro-orchestrator-neon", "label": "Orchestrator (Neon)", "efforts": [""]},
            {"name": "gemini-3.8-flash", "label": "Gemini 3.8 Flash", "efforts": ["", "high"]},
            {"name": "gpt-oss-120b", "label": "GPT-OSS 120B", "efforts": ["", "medium"]}])
        self.assertEqual(tc.agy_split("gemini-4-neon-xhigh"), ("gemini-4-neon", "xhigh"))
        self.assertEqual(tc.agy_split("gemini-pro-orchestrator-neon"), ("gemini-pro-orchestrator-neon", ""))

    def test_its_quota_is_the_share_used(self):
        got = tc.agy_limits("Gemini Models\tWeekly Limit Remaining\t98%\t2026-11-30T07:08:57Z\n"
                            "Gemini Models\tFive Hour Limit Remaining\t60%\t2026-11-23T12:08:57Z\n"
                            "Claude and GPT models\tWeekly Limit Remaining\t100%\t2026-11-30T07:47:02Z\n"
                            "Gemini 4 Argon\tGemini 4 Argon Weekly Limit\t100%\tsoon\n"
                            "Remaining credits\t0\n")
        self.assertEqual([(w["pool"], w["name"], w["pct"]) for w in got],
                         [("Gemini", "7d", 2), ("Gemini", "5h", 40), ("Claude/GPT", "7d", 0),
                          ("Gemini 4 Argon", "7d", 0)])
        self.assertEqual(got[0]["resets"], 1796022537)
        self.assertIsNone(got[3]["resets"])

    def test_its_row_shows_the_pool_its_chats_use(self):
        ws = [{"name": "7d", "pool": "Gemini", "pct": 2}, {"name": "5h", "pool": "Gemini", "pct": 3},
              {"name": "5h", "pool": "Claude/GPT", "pct": 9}, {"name": "7d", "pool": "Gemini 4 Argon", "pct": 0}]
        shown, more = tc.agy_shown(ws, ["gemini-4-neon-high", ""])
        self.assertEqual([(w["name"], w["pct"]) for w in shown], [("5h", 3), ("7d", 2)])   # 5h first
        self.assertEqual([w["name"] for w in more], ["Claude/GPT 5h", "Gemini 4 Argon 7d"])
        self.assertEqual([w["pool"] for w in tc.agy_shown(ws, ["claude-opus-5-5-high"])[0]], ["Claude/GPT"])
        self.assertEqual(tc.agy_shown(ws, ["claude-opus-5-5", "gemini-4-neon"])[0], [ws[1], ws[0]])   # both: Gemini's
        self.assertEqual(tc.agy_shown(ws, [])[0], [ws[1], ws[0]])
        self.assertEqual(tc.agy_shown(ws[2:3], [])[0], ws[2:3])     # no Gemini row: all of them

    def test_the_usage_row_is_one_pool_with_the_rest_in_more(self):
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: {
            "title": "Owl", "status": "idle", "transcript": "", "cli": "agy"}
        self.mgr.create({"tab": {"id": "t1", "title": "Owl"}})
        self.mgr.note_usage("agy", "", [{"name": "5h", "pool": "Gemini", "pct": 3, "resets": 0},
                                        {"name": "5h", "pool": "Claude/GPT", "pct": 0, "resets": 0}], 1)
        u = next(u for u in self.mgr.usage() if u["cli"] == "agy")
        self.assertEqual((u["label"], [w["pct"] for w in u["windows"]]), ("Gemini", [3]))
        self.assertEqual(u["more"][0]["name"], "Claude/GPT 5h")

    def test_a_reading_from_before_pools_is_asked_again(self):
        self.mgr.agy_usage = lambda: [{"name": "5h", "pool": "Gemini", "pct": 4, "resets": 0}]
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: {
            "title": "Owl", "status": "idle", "transcript": "", "cli": "agy"}
        self.mgr.create({"tab": {"id": "t1", "title": "Owl"}})
        self.mgr.note_usage("agy", "", [{"name": "Gemini 5h", "pct": 2, "resets": 0}], time.time())
        self.mgr.usage()
        self.assertTrue(wait(lambda: (self.mgr._usage.get("agy/") or {}).get("windows", [{}])[0].get("pct") == 4))
        with self.mgr.lock:
            pass

    def test_an_agy_chat_shows_its_quota(self):
        asked = []
        self.mgr.agy_usage = lambda: asked.append(1) or [{"name": "Gemini 5h", "pct": 3, "resets": 0}]
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: {
            "title": "Owl", "status": "idle", "transcript": "", "cli": "agy"}
        self.mgr.create({"tab": {"id": "t1", "title": "Owl"}})
        self.mgr.usage()
        self.assertTrue(wait(lambda: self.mgr._usage.get("agy/")))
        with self.mgr.lock:          # its file is written under the lock: done when it is free
            pass
        self.mgr.usage()                     # fresh: not asked again
        got = [u for u in self.mgr.usage() if u["cli"] == "agy"]
        self.assertEqual(got[0]["windows"], [{"name": "Gemini 5h", "pct": 3, "resets": 0}])
        self.assertEqual(len(asked), 1)

    def test_the_page_gets_its_models_when_it_is_installed(self):
        self.mgr.agy_models = lambda block=False: tc.agy_model_rows(AGY_MODELS_OUT)
        with mock.patch.object(tc.shutil, "which", lambda c: "/bin/" + c):
            got = tc.api(self.mgr, "GET", [], None)[1]
        self.assertIn("agy", got["clis"])
        self.assertEqual(got["agy_models"][1]["name"], "gemini-4-neon")
        with mock.patch.object(tc.shutil, "which", lambda c: None):
            self.assertNotIn("agy_models", tc.api(self.mgr, "GET", [], None)[1])

    def switch_chat(self, model="gemini-3.8-flash-high", effort=""):
        self.ops = []
        self.mgr.tab_ops = lambda op, target=None, body=None: self.ops.append((op, target, body)) or (200, {"ok": True})
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: {
            "title": "Owl", "status": "idle", "transcript": "", "cli": "agy"}
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "Owl"}})
        chat = self.mgr.get(out["chat"]["id"])
        chat.meta["tab"] = dict(chat.meta["tab"], model=model, effort=effort)
        return chat

    def test_the_model_and_effort_go_to_tabit_together(self):
        chat = self.switch_chat()
        with mock.patch.object(self.mgr, "agy_models", lambda block=False: tc.agy_model_rows(AGY_MODELS_OUT)):
            # the same as now: nothing to do
            self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "edit"],
                                    {"model": "gemini-3.8-flash", "effort": "high"})[0], 200)
            self.assertEqual(self.ops, [])
            code, out = tc.api(self.mgr, "POST", [chat.id, "edit"], {"model": "gemini-4-neon", "effort": "low"})
            self.assertEqual(code, 200, out)
            self.assertEqual(self.ops, [("model", "t1", {"model": "gemini-4-neon", "effort": "low"})])
            self.assertEqual((chat.meta["tab"]["model"], chat.meta["tab"]["effort"]), ("gemini-4-neon", "low"))
            self.ops.clear()
            # only the effort: its model goes with it
            tc.api(self.mgr, "POST", [chat.id, "edit"], {"effort": "xhigh"})
            self.assertEqual(self.ops, [("model", "t1", {"model": "gemini-4-neon", "effort": "xhigh"})])

    def test_what_agy_would_refuse_is_refused_here(self):
        chat = self.switch_chat()
        with mock.patch.object(self.mgr, "agy_models", lambda block=False: tc.agy_model_rows(AGY_MODELS_OUT)):
            for body in ({"model": "gemini-9"}, {"model": "gemini-3.8-flash", "effort": "xhigh"},
                         {"account": "Work"}):
                self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "edit"], body)[0], 400, body)
        self.assertEqual(self.ops, [])


class AgySessionListTest(unittest.TestCase):
    """The new chat form lists a folder's past Antigravity conversations."""

    def test_a_folders_conversations_newest_first(self):
        import sqlite3
        with tempfile.TemporaryDirectory() as root:
            con = sqlite3.connect(os.path.join(root, "conversation_summaries.db"))
            con.execute("CREATE TABLE conversation_summaries (conversation_id text, title text,"
                        " preview text, workspace_uris text, last_modified_time datetime,"
                        " parent_conversation_id text)")
            a, b, c, d = ("%s0000000-0000-0000-0000-000000000000" % x for x in "abcd")
            con.executemany("INSERT INTO conversation_summaries VALUES (?,?,?,?,?,?)", [
                (a, "Old one", "", '["file:///home/u/my%20proj"]', "2026-11-01 10:00:00.5+00:00", ""),
                (b, "", "fix the  build", '["file:///home/u/my proj"]', "2026-11-02 10:00:00+00:00", ""),
                (c, "Its helper", "", '["file:///home/u/my proj"]', "2026-11-03 10:00:00+00:00", a),
                (d, "Elsewhere", "", '["file:///home/u/other"]', "2026-11-04 10:00:00+00:00", ""),
            ])
            con.commit()
            con.close()
            got = tc.agy_sessions("/home/u/my proj", root=root)
        self.assertEqual([(s["id"], s["title"]) for s in got], [(b, "fix the build"), (a, "Old one")])
        self.assertEqual(got[0]["ts"], 1793613600)

    def test_no_list_is_no_conversations(self):
        with tempfile.TemporaryDirectory() as root:
            self.assertEqual(tc.agy_sessions("/p", root=root), [])
            with open(os.path.join(root, "conversation_summaries.db"), "w") as f:
                f.write("not a database")
            self.assertEqual(tc.agy_sessions("/p", root=root), [])


class TabSyncTest(Base):
    """A chat and a Claude tab are one: same name, same group, made and closed together."""

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        tc.MIRROR_EVERY = 3600       # the tests sync by hand
        self.tabs = [{"id": "t1", "title": "MOT", "group": "Work", "color": "blue"},
                     {"id": "t2", "title": "Blog", "group": "", "color": ""}]
        self.ops = []
        self.reply = (200, {"ok": True})
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: {
            "title": "MOT", "status": "idle", "transcript": "", "cli": "claude"}
        self.mgr.tabs_hook = lambda: [dict(t) for t in self.tabs] if self.tabs is not None else None

        def ops(op, target=None, body=None):
            self.ops.append((op, target, body))
            if op == "new":
                return (200, {"id": "t9"}) if self.reply[0] == 200 else self.reply
            if op == "groups":
                return 200, {"groups": [{"color": "blue", "name": "Work"}]}
            return self.reply
        self.mgr.tab_ops = ops

    def titles(self):
        return sorted(c.meta["title"] for c in self.mgr.chats.values() if c.mirrored)

    def chat_of(self, tab):
        return next(c for c in self.mgr.chats.values() if c.mirrored and c.meta["tab"]["id"] == tab)

    def test_every_tab_gets_a_chat_once_with_its_name_and_group(self):
        self.mgr.sync_tabs()
        self.mgr.sync_tabs()
        self.assertEqual(self.titles(), ["Blog", "MOT"])
        tab = self.chat_of("t1").meta["tab"]
        self.assertEqual((tab["group"], tab["color"]), ("Work", "blue"))

    def test_a_chat_made_by_hand_takes_the_tab_name_too(self):
        self.mgr.create({"title": "Mine", "tab": {"id": "t1", "title": "MOT"}})
        self.mgr.sync_tabs()
        self.assertEqual(self.titles(), ["Blog", "MOT"])

    def test_the_name_and_group_follow_the_tab(self):
        self.mgr.sync_tabs()
        self.tabs[0].update(title="MOT 2", group="Cars", color="red")
        self.mgr.sync_tabs()
        chat = self.chat_of("t1")
        self.assertEqual(chat.meta["title"], "MOT 2")
        self.assertEqual(chat.meta["tab"]["group"], "Cars")

    def test_renaming_the_chat_renames_the_tab(self):
        self.mgr.sync_tabs()
        chat = self.chat_of("t1")
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "edit"], {"title": "Car"})[0], 200)
        self.assertIn(("rename", "t1", {"name": "Car"}), self.ops)
        self.assertEqual(chat.meta["title"], "Car")

    def test_a_rename_the_tab_refuses_changes_nothing(self):
        self.mgr.sync_tabs()
        chat = self.chat_of("t1")
        self.reply = (400, {"error": "name of 1 to 80 characters"})
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "edit"], {"title": "Car"})[0], 400)
        self.assertEqual(chat.meta["title"], "MOT")

    def test_saving_with_the_same_name_does_not_rename_the_tab(self):
        self.mgr.sync_tabs()
        chat = self.chat_of("t1")
        tc.api(self.mgr, "POST", [chat.id, "edit"], {"title": "MOT"})
        self.assertFalse([o for o in self.ops if o[0] == "rename"])

    def test_deleting_the_chat_closes_the_tab(self):
        self.mgr.sync_tabs()
        chat = self.chat_of("t2")
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "delete"], {})[0], 200)
        self.assertIn(("close", "t2", {}), self.ops)
        self.assertEqual(self.titles(), ["MOT"])

    def test_the_chat_stays_when_the_tab_will_not_close(self):
        self.mgr.sync_tabs()
        chat = self.chat_of("t2")
        self.reply = (409, {"error": "that is the last tab"})
        code, out = tc.api(self.mgr, "POST", [chat.id, "delete"], {})
        self.assertEqual(code, 409)
        self.assertEqual(self.titles(), ["Blog", "MOT"])

    def test_the_chat_goes_when_the_tab_was_gone_already(self):
        self.mgr.sync_tabs()
        chat = self.chat_of("t2")
        self.reply = (404, {"error": "that tab is gone"})
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "delete"], {})[0], 200)
        self.assertEqual(self.titles(), ["MOT"])

    def test_a_closed_tab_takes_its_chat_after_a_while(self):
        self.mgr.sync_tabs()
        del self.tabs[1]
        for _ in range(tc.GONE_AFTER - 1):
            self.mgr.sync_tabs()
        self.assertEqual(self.titles(), ["Blog", "MOT"])
        self.mgr.sync_tabs()
        self.assertEqual(self.titles(), ["MOT"])
        self.assertFalse([o for o in self.ops if o[0] == "close"])     # it is gone: nothing to close

    def test_no_answer_changes_nothing(self):
        self.mgr.sync_tabs()
        self.tabs = None
        for _ in range(tc.GONE_AFTER + 1):
            self.mgr.sync_tabs()
        self.assertEqual(self.titles(), ["Blog", "MOT"])

    def test_the_last_tab_closed_takes_its_chat_too(self):
        self.mgr.sync_tabs()
        self.tabs = []                   # no Claude tab at all: an answer, not tabit busy
        for _ in range(tc.GONE_AFTER):
            self.mgr.sync_tabs()
        self.assertEqual(self.titles(), [])

    def test_a_tab_with_no_group_stays_out_of_groups(self):
        self.mgr.sync_tabs()
        self.mgr.sync_tabs()
        self.assertEqual([o for o in self.ops if o[0] not in ("groups",)], [])
        tab = self.chat_of("t2").meta["tab"]
        self.assertEqual((tab["group"], tab["color"]), ("", ""))

    def news(self):
        return [o[2] for o in self.ops if o[0] == "new"]

    def old_chat(self, **kw):
        chat = self.new(**kw)
        chat.send("hi")
        wait(lambda: "done" in self.kinds(chat))
        return chat

    def test_an_old_chat_moves_into_a_tab_that_goes_on_with_its_conversation(self):
        chat = self.old_chat(mode="bypass", emoji="🏃", hue=40, title="Run")
        session, old_id = chat.meta["session"], chat.id
        self.mgr.sync_tabs()
        body = self.news()[0]
        self.assertEqual((body["resume"], body["name"], body["cwd"], body["bypass"], body["group"]),
                         (session, "Run", chat.meta["cwd"], True, ""))
        self.assertNotIn(old_id, self.mgr.chats)
        moved = self.chat_of("t9")
        self.assertEqual((moved.meta["emoji"], moved.meta["hue"], moved.meta["title"]), ("🏃", 40, "Run"))
        self.assertFalse(chat.running)
        # the old chat's folder is kept, not deleted: its history stays on disk
        kept = os.path.join(self.mgr.root, old_id + ".moved")
        self.assertTrue(os.path.isfile(os.path.join(kept, "events.jsonl")))
        self.assertFalse(os.path.exists(os.path.join(self.mgr.root, old_id)))
        self.assertNotIn(old_id, self.make().chats)          # and it does not load as a chat again

    def test_a_chat_that_never_spoke_moves_as_a_new_tab(self):
        self.new(title="Fresh")
        self.mgr.sync_tabs()
        self.assertNotIn("resume", self.news()[0])

    def test_the_main_chat_stays(self):
        chat = self.old_chat()
        chat.meta["default"] = True
        self.mgr.sync_tabs()
        self.assertEqual(self.news(), [])
        self.assertIn(chat.id, self.mgr.chats)

    def test_a_busy_chat_is_moved_when_it_is_done(self):
        chat = self.new()
        chat.send("slow")
        wait(lambda: chat.live)
        self.mgr.sync_tabs()
        self.assertEqual(self.news(), [])
        chat.interrupt()
        wait(lambda: chat.state == "idle")
        self.mgr.sync_tabs()
        self.assertEqual(len(self.news()), 1)

    def test_a_chat_on_its_way_into_a_tab_takes_no_message(self):
        chat = self.old_chat()
        seen = []

        def ops(op, target=None, body=None):         # the user sends while the tab opens
            if op == "new":
                seen.append(tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "now"})[0])
            return self.tab_ops_was(op, target, body)
        self.tab_ops_was, self.mgr.tab_ops = self.mgr.tab_ops, ops
        self.mgr.sync_tabs()
        self.assertEqual(seen, [500])
        self.assertFalse(chat.running)

    def test_a_chat_that_will_not_move_is_left_after_a_few_tries(self):
        chat = self.old_chat()
        self.reply = (403, {"error": "managing tabs from the phone is off"})
        for _ in range(tc.MOVE_TRIES + 2):
            self.mgr.sync_tabs()
        self.assertEqual(len(self.news()), tc.MOVE_TRIES)
        self.assertIn(chat.id, self.mgr.chats)

    def test_a_room_keeps_its_chats_when_they_move_into_tabs(self):
        a, b = self.old_chat(title="A"), self.old_chat(title="B")
        code, out = self.mgr.create_group({"members": [a.id, b.id]})
        self.assertEqual(code, 200)
        group = self.mgr.groups[out["group"]["id"]]
        names = sorted(group.meta["alias"].values())
        self.mgr.sync_tabs()
        self.assertIn(group.id, self.mgr.groups)
        members = group.members()
        self.assertEqual(len(members), 2)
        self.assertTrue(all(c.mirrored for c in members))
        self.assertEqual(sorted(group.meta["alias"].values()), names)
        self.assertNotIn(a.id, group.meta["members"])

    def test_a_new_chat_opens_a_tab_in_the_group_and_mirrors_it(self):
        code, out = tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir, "title": "Run", "group": "blue", "emoji": "🏃"})
        self.assertEqual(code, 200, out)
        op, target, body = next(o for o in self.ops if o[0] == "new")
        self.assertEqual((body["kind"], body["cli"], body["group"], body["name"]), ("ai", "claude", "blue", "Run"))
        chat = self.mgr.get(out["chat"]["id"])
        self.assertEqual((chat.meta["tab"]["id"], chat.meta["emoji"]), ("t9", "🏃"))
        self.tabs.append({"id": "t9", "title": "MOT", "group": "Work", "color": "blue"})
        self.mgr.sync_tabs()
        self.assertEqual(len([c for c in self.mgr.chats.values() if c.mirrored and c.meta["tab"]["id"] == "t9"]), 1)

    def test_a_new_chat_opens_its_tab_with_the_login_picked(self):
        self.mgr.accounts = lambda: [("Work", FAKE)]
        tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir, "account": "Work"})
        self.assertEqual(next(o for o in self.ops if o[0] == "new")[2]["account"], "Work")
        self.ops.clear()
        tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir})      # none picked: the default
        self.assertEqual(next(o for o in self.ops if o[0] == "new")[2]["account"], "")
        self.ops.clear()
        code, _ = tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir, "account": "nobody"})
        self.assertEqual((code, self.ops), (400, []))

    def test_a_new_chat_can_open_a_codex_tab(self):
        self.mgr.accounts = lambda: [("Work", FAKE)]
        self.mgr.codex_accounts = lambda: [("Home", FAKE)]
        code, out = tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir, "cli": "codex",
                                                  "account": "Work"})
        self.assertEqual(code, 400, out)               # a Claude login is no Codex login
        code, out = tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir, "cli": "codex",
                                                  "account": "Home"})
        self.assertEqual(code, 200, out)
        body = next(o for o in self.ops if o[0] == "new")[2]
        self.assertEqual((body["cli"], body["account"]), ("codex", "Home"))
        self.ops.clear()
        tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir, "cli": "codex"})
        self.assertEqual(next(o for o in self.ops if o[0] == "new")[2]["account"], "")
        self.ops.clear()
        code, _ = tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir, "cli": "gemini"})
        self.assertEqual((code, self.ops), (400, []))

    def test_a_new_chat_can_open_a_grok_tab(self):
        self.mgr.accounts = lambda: [("Work", FAKE)]
        code, out = tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir, "cli": "grok"})
        self.assertEqual(code, 200, out)
        body = next(o for o in self.ops if o[0] == "new")[2]
        self.assertEqual((body["cli"], body["account"]), ("grok", ""))
        self.ops.clear()
        code, _ = tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir, "cli": "grok",
                                                "account": "Work"})
        self.assertEqual((code, self.ops), (400, []))      # Grok's login is set in its tab

    def test_a_new_chat_starts_on_the_model_and_effort_picked(self):
        def new(**kw):
            self.ops.clear()
            code, out = tc.api(self.mgr, "POST", [], dict({"kind": "tab", "cwd": self.dir}, **kw))
            body = next((o[2] for o in self.ops if o[0] == "new"), None)
            return code, body
        code, body = new(cli="claude", model="opus", effort="high")
        self.assertEqual((code, body["model"], body["effort"]), (200, "opus", "high"))
        code, body = new(cli="claude")
        self.assertNotIn("model", body)                       # the AI's default
        with mock.patch.object(self.mgr, "agy_models", lambda block=False: tc.agy_model_rows(AGY_MODELS_OUT)):
            code, body = new(cli="agy", model="gemini-4-neon", effort="xhigh")
            self.assertEqual((code, body["model"], body["effort"]), (200, "gemini-4-neon", "xhigh"))
            self.assertEqual(new(cli="agy", model="gemini-3.8-flash", effort="xhigh"), (400, None))
        with mock.patch.object(tc, "codex_models", return_value=[
                {"name": "", "label": "default", "efforts": [""]},
                {"name": "gpt-5.6", "label": "GPT-5.6", "efforts": ["", "low", "high"]}]):
            self.assertEqual(new(cli="codex", model="gpt-5.6", effort="low")[0], 200)
            self.assertEqual(new(cli="codex", model="gpt-9")[0], 400)
        self.assertEqual(new(cli="claude", model="gpt-5.6"), (400, None))
        self.assertEqual(new(cli="grok", model="grok-4"), (400, None))      # set in its tab

    def test_a_new_chat_can_go_on_with_a_conversation_picked(self):
        sid = "01a14318-e1a5-7552-8ddb-5427756b9cfd"
        tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir, "cli": "grok", "resume": sid})
        self.assertEqual(next(o for o in self.ops if o[0] == "new")[2]["resume"], sid)
        self.ops.clear()
        tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir})
        self.assertNotIn("resume", next(o for o in self.ops if o[0] == "new")[2])
        self.ops.clear()
        code, _ = tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir, "resume": "--continue"})
        self.assertEqual((code, self.ops), (400, []))

    def test_the_page_asks_for_a_folders_conversations(self):
        got = {}
        def ops(op, target=None, body=None):
            got[op] = body
            return 200, {"sessions": [{"id": "x", "title": "fix it", "ts": 1}]}
        self.mgr.tab_ops = ops
        code, out = tc.api(self.mgr, "POST", ["sessions"], {"cli": "codex", "cwd": "~/x"})
        self.assertEqual((code, out["sessions"][0]["title"]), (200, "fix it"))
        self.assertEqual(got["sessions"], {"cli": "codex", "cwd": os.path.expanduser("~/x")})
        code, _ = tc.api(self.mgr, "POST", ["sessions"], {"cli": "gemini", "cwd": "~"})
        self.assertEqual(code, 400)


    def test_the_page_is_told_which_ais_there_are(self):
        code, out = tc.api(self.mgr, "GET", [], None)
        self.assertEqual(out["clis"][0], "claude")

    def test_a_new_chat_with_no_group_leaves_it_to_tabit(self):
        tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir})
        body = next(o for o in self.ops if o[0] == "new")[2]
        self.assertEqual(body["group"], "")

    def test_a_new_chat_can_name_a_new_group(self):
        code, _ = tc.api(self.mgr, "POST", [], {
            "kind": "tab", "cwd": self.dir, "group": "rgb123", "group_name": " Research ",
        })
        self.assertEqual(code, 200)
        body = next(o for o in self.ops if o[0] == "new")[2]
        self.assertEqual(body["group"], "rgb123")
        self.assertEqual(body["group_name"], "Research")

        code, _ = tc.api(self.mgr, "POST", [], {
            "kind": "tab", "cwd": self.dir, "group": "rgb123", "group_name": "x" * 41,
        })
        self.assertEqual(code, 400)

        code, _ = tc.api(self.mgr, "POST", [], {
            "kind": "tab", "cwd": self.dir, "group": ["rgb123"],
        })
        self.assertEqual(code, 400)

        code, _ = tc.api(self.mgr, "POST", [], {
            "kind": "tab", "cwd": self.dir, "group": "rgb123", "group_name": 123,
        })
        self.assertEqual(code, 400)

    def test_a_tab_tabit_will_not_open_makes_no_chat(self):
        self.reply = (403, {"error": "managing tabs from the phone is off"})
        code, out = tc.api(self.mgr, "POST", [], {"kind": "tab", "cwd": self.dir})
        self.assertEqual(code, 403)
        self.assertEqual(self.titles(), [])

    def test_the_list_says_which_groups_a_tab_can_go_in(self):
        code, out = tc.api(self.mgr, "GET", [], {})
        self.assertEqual(out["tabgroups"]["groups"][0]["name"], "Work")


class UsageTest(Base):
    """Each AI login the chats use, with how much of its limits is gone."""

    def test_a_claude_tab_s_usage_comes_from_its_status_line(self):
        self.mgr.roster_dir = os.path.join(self.dir, "hooks")
        os.makedirs(self.mgr.roster_dir)
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: {
            "title": "A", "status": "idle", "transcript": "", "cli": "claude"}
        self.mgr.tabs_hook = lambda: [{"id": "t1", "title": "A", "cli": "claude",
                                       "account": "Personal", "key": "ai-claude-a"}]
        self.mgr.tab_ops = lambda *a, **k: (200, {"ok": True})
        self.mgr.sync_tabs()
        path = os.path.join(self.mgr.roster_dir, "ai-claude-a.usage")
        with open(path, "w") as f:
            json.dump({"rate_limits": {"five_hour": {"used_percentage": 12, "resets_at": 1900000000}},
                       "ts": 1800000000}, f)
        self.mgr.create({"cwd": self.dir, "title": "own"})       # a chat with its own claude: Default
        tc.api(self.mgr, "GET", [], None)          # the first look only learns what the tab says
        with open(path, "w") as f:                 # the tab's next turn: its limits changed
            json.dump({"rate_limits": {"five_hour": {"used_percentage": 13, "resets_at": 1900000000},
                                       "seven_day": {"used_percentage": 36.6, "resets_at": 1900500000}},
                       "ts": 1800000010}, f)
        got = {(u["cli"], u["account"]): u["windows"] for u in tc.api(self.mgr, "GET", [], None)[1]["usage"]}
        self.assertEqual(list(got), [("claude", ""), ("claude", "Personal")])   # Default first
        self.assertEqual(got[("claude", "Personal")], [{"name": "5h", "pct": 13, "resets": 1900000000},
                                                       {"name": "7d", "pct": 37, "resets": 1900500000}])
        self.assertEqual(got[("claude", "")], [])                # not known yet

    def test_an_idle_tab_redrawing_old_limits_does_not_win(self):
        """27 tabs on one login: an idle one rewrites the limits of its last
        turn under a new time. Only a tab whose limits changed is believed,
        and a reset (lower numbers in the same window) is believed too."""
        self.mgr.roster_dir = os.path.join(self.dir, "hooks")
        os.makedirs(self.mgr.roster_dir)
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: {
            "title": tab, "status": "idle", "transcript": "", "cli": "claude"}
        self.mgr.tabs_hook = lambda: [{"id": "t1", "title": "busy", "cli": "claude", "account": "", "key": "ai-busy"},
                                      {"id": "t2", "title": "idle", "cli": "claude", "account": "", "key": "ai-idle"}]
        self.mgr.tab_ops = lambda *a, **k: (200, {"ok": True})
        self.mgr.sync_tabs()

        def write(key, pct, ts):
            with open(os.path.join(self.mgr.roster_dir, key + ".usage"), "w") as f:
                json.dump({"rate_limits": {"seven_day": {"used_percentage": pct, "resets_at": 1900500000}},
                           "ts": ts}, f)

        def shown():
            return [u["windows"] for u in tc.api(self.mgr, "GET", [], None)[1]["usage"]
                    if u["account"] == ""][0]

        write("ai-busy", 90, 100)
        write("ai-idle", 43, 100)
        shown()                                            # first look: learn both
        write("ai-busy", 91, 200)                          # the busy tab's next turn
        self.assertEqual(shown()[0]["pct"], 91)
        write("ai-idle", 43, 300)                          # the idle tab redraws: same old numbers, newer time
        self.assertEqual(shown()[0]["pct"], 91)
        write("ai-idle", 5, 400)                           # a reset: the idle tab's next turn says 5
        self.assertEqual(shown()[0]["pct"], 5)

    def test_a_claude_login_with_no_fresh_reading_is_asked(self):
        asked = []
        self.mgr.claude_usage = lambda acct: asked.append(acct) or [{"name": "5h", "pct": 1, "resets": 0}]
        self.mgr.create({"cwd": self.dir, "title": "own"})
        self.mgr.usage()
        self.assertTrue(wait(lambda: self.mgr._usage.get("claude/")))
        with self.mgr.lock:          # its file is written under the lock: done when it is free
            pass
        self.assertEqual(self.mgr.usage()[0]["windows"], [{"name": "5h", "pct": 1, "resets": 0}])
        self.assertEqual(asked, [""])                  # once: the reading is fresh now

    def test_an_older_reading_does_not_win(self):
        self.mgr.note_usage("codex", "", [{"name": "5h", "pct": 50, "resets": 0}], 200)
        self.mgr.note_usage("codex", "", [{"name": "5h", "pct": 10, "resets": 0}], 100)
        self.assertEqual(self.mgr._usage["codex/"]["windows"][0]["pct"], 50)


class TabSwitchTest(Base):
    """The login and the model of a chat, from its page."""

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        tc.MIRROR_EVERY = 3600
        self.typed, self.ops, self.busy = [], [], False
        self.path = os.path.join(self.dir, "tx.jsonl")
        self.mgr.accounts = lambda: [("Personal", FAKE)]

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                return {"title": "MOT", "status": "idle", "transcript": self.path, "cli": "claude"}
            if self.busy:
                return 409, {"error": "that tab is busy: wait for it"}
            self.typed.append(text)
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        def ops(op, target=None, body=None):
            self.ops.append((op, target, body))
            if op == "model":
                return (409, {"error": "that tab is busy: wait for it"}) if self.busy else (200, {"ok": True})
            return 200, {"ok": True}
        self.mgr.tab_ops = ops
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "MOT"}})
        self.chat = self.mgr.get(out["chat"]["id"])

    def edit(self, body):
        return tc.api(self.mgr, "POST", [self.chat.id, "edit"], body)

    def test_the_model_is_switched_by_tabit(self):
        self.assertEqual(self.edit({"model": "sonnet"})[0], 200)
        self.assertEqual(self.ops, [("model", "t1", {"model": "sonnet"})])
        self.assertEqual(model := tc.model_alias(self.chat.meta["tab"]["model"]), "sonnet")

    def test_default_model_and_no_change(self):
        self.chat.meta["tab"]["model"] = "claude-opus-4-5"
        self.edit({"model": "opus"})
        self.assertEqual(self.ops, [])
        self.edit({"model": ""})
        self.assertEqual(self.ops, [("model", "t1", {"model": ""})])

    def test_a_busy_tab_keeps_its_model(self):
        self.busy = True
        code, out = self.edit({"model": "haiku"})
        self.assertEqual(code, 409)
        self.assertNotIn("model", self.chat.meta["tab"])

    def test_a_model_nobody_knows(self):
        self.assertEqual(self.edit({"model": "gpt"})[0], 400)
        self.assertEqual(self.ops, [])

    def test_the_effort_is_switched_by_tabit(self):
        self.assertEqual(self.edit({"effort": "ultra"})[0], 400)    # not a Claude effort
        self.assertEqual(self.edit({"effort": "max"})[0], 200)
        self.assertEqual(self.ops, [("model", "t1", {"effort": "max"})])
        self.assertEqual(self.chat.summary()["tab"]["effort"], "max")
        self.edit({"effort": "max"})
        self.assertEqual(len(self.ops), 1)          # no change: nothing asked

    def test_login_and_model_change_in_one_restart(self):
        self.assertEqual(self.edit({"account": "Personal", "model": "haiku"})[0], 200)
        self.assertEqual(self.ops, [("model", "t1", {"model": "haiku", "account": "Personal"})])
        self.assertEqual(self.chat.summary()["account"], "Personal")

    def test_the_login_is_switched_by_tabit(self):
        self.assertEqual(self.edit({"account": "Personal"})[0], 200)
        self.assertEqual(self.ops, [("account", "t1", {"account": "Personal"})])
        self.assertEqual(self.chat.summary()["account"], "Personal")
        self.assertEqual(self.edit({"account": "Nobody"})[0], 400)
        self.edit({"account": "Personal"})
        self.assertEqual(len(self.ops), 1)          # no change: nothing asked

    def test_the_model_that_answered_last_shows(self):
        with open(self.path, "w") as f:
            f.write(json.dumps({"type": "assistant", "message": {"role": "assistant", "model": "claude-haiku-4-5",
                                "content": [{"type": "text", "text": "hi"}]}}) + "\n")
            f.write(json.dumps({"type": "assistant", "message": {"role": "assistant", "model": "<synthetic>",
                                "content": [{"type": "text", "text": "x"}]}}) + "\n")
        self.chat.mirror_poll()
        self.assertEqual(self.chat.meta["tab"]["model"], "claude-haiku-4-5")

    def test_the_model_is_found_in_the_end_of_an_old_transcript(self):
        with open(self.path, "w") as f:
            for m in ("claude-opus-5-5", "claude-sonnet-5-5"):
                f.write(json.dumps({"type": "assistant", "message": {"model": m, "content": []}}) + "\n")
        self.chat.meta["mirror"] = {"path": self.path, "offset": os.path.getsize(self.path)}   # all read already
        self.chat.mirror_poll()
        self.assertEqual(self.chat.meta["tab"]["model"], "claude-sonnet-5-5")

    def test_a_chat_with_its_own_claude_has_its_own_login(self):
        own = self.new()
        self.assertEqual(tc.api(self.mgr, "POST", [own.id, "edit"], {"account": "Personal"})[0], 200)
        self.assertEqual(own.login(), "Personal")
        self.assertEqual(own._argv()[0], FAKE)
        self.assertEqual(self.mgr.account, "")      # the shared login did not move


TRUST_SCREEN = ["", " Accessing workspace:", "", " /home/chris/strava", "",
                " Quick safety check: Is this a project you trust?", "",
                " ❯ No, exit", "   Yes, I trust this folder", "", " Enter to confirm · Esc to cancel"]
PERMISSION_SCREEN = [" Do you want to create a.txt?", " ❯ 1. Yes", "   2. Yes, allow all edits", "   3. No (esc)", ""]


class ScreenMenuTest(Base):
    """A tab that waits on a menu (trust, permission): the chat shows it as a card."""

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        self.addCleanup(setattr, tc, "ANSWER_STEP", tc.ANSWER_STEP)
        tc.MIRROR_EVERY = 3600
        tc.ANSWER_STEP = 0
        self.screen, self.status, self.keys = TRUST_SCREEN, "blocked", []

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                info = {"title": "MOT", "status": self.status, "transcript": "", "cli": "claude"}
                if self.status == "blocked":
                    info["screen"] = self.screen
                return info
            self.keys.append(key)
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "MOT"}})
        self.chat = self.mgr.get(out["chat"]["id"])

    def card(self):
        self.chat.mirror_poll()
        return next(iter(self.chat.view()["pending"]), None)

    def codex_screen(self):
        with open(os.path.join(os.path.dirname(__file__), "fixtures", "chat",
                               "codex_approval_screen.txt")) as f:
            return f.read().splitlines()

    def countdown_screen(self, left, cmd="rm -rf $BD/$1"):
        return ["╭" + "─" * 40, " Bash command", "", "   " + cmd, "",
                " Dangerous rm operation on possibly-empty variable path: $BD/$1",
                " ⚠ Claude Code will automatically block this request in " + left
                + ", to avoid holding", " up an unattended session",
                " Do you want to proceed?", " ❯ 1. Yes", "   2. No", "",
                " Esc to cancel · Tab to amend"]

    def test_a_countdown_keeps_the_same_question(self):
        # the id once changed each second: a new card each time, and
        # Answer found "no longer open in the tab"
        ids = {tc.screen_prompt(self.countdown_screen(t))["id"] for t in ("0:07", "0:06", "1:00")}
        self.assertEqual(len(ids), 1)
        other = tc.screen_prompt(self.countdown_screen("0:07", "rm -rf build"))["id"]
        self.assertNotIn(other, ids)                        # another command is another question
        self.screen = self.countdown_screen("0:07")
        first = self.card()
        self.screen = self.countdown_screen("0:06")
        self.assertEqual(self.card(), first)                # one card, not one per second
        self.assertEqual(len(self.chat.view()["pending"]), 1)
        self.screen = self.countdown_screen("0:05")
        self.assertTrue(self.chat.answer(first["rid"], True, answers={"Do you want to proceed?": "Yes"}))
        self.assertEqual(self.keys, ["1"])

    def closed_why(self, left_at_last_look):
        said = []
        emit = self.chat.emit
        self.chat.emit = lambda ev: (said.append(ev), emit(ev))
        self.screen = self.countdown_screen("0:20")
        self.card()
        self.screen = self.countdown_screen(left_at_last_look)
        self.card()
        self.status = "working"                             # the menu is gone
        self.chat.mirror_poll()
        return [e["why"] for e in said if e.get("t") == "answered"]

    def test_a_card_whose_time_ran_out_says_so(self):
        # Claude Code blocked it: nobody answered it in the tab
        self.assertEqual(self.closed_why("0:03"), ["time ran out"])

    def test_a_card_gone_with_time_left_was_answered_in_the_tab(self):
        self.assertEqual(self.closed_why("0:15"), ["answered in the tab"])

    def test_block_left(self):
        self.assertEqual(tc._block_left("will automatically block this request in 1:07, to"), 67)
        self.assertEqual(tc._block_left("will automatically block this\nrequest in 0:05"), 5)
        self.assertIsNone(tc._block_left("Do you want to proceed?"))
        self.assertIsNone(tc._block_left(None))

    def test_the_last_choice_picked_under_a_long_one(self):
        rows = [("  " + r[2:]) if r.startswith("› 1.") else
                ("› " + r.lstrip()) if r.lstrip().startswith("3. No") else r
                for r in self.codex_screen()]
        menu = tc.screen_prompt(rows)
        self.assertEqual(menu["numbers"], [1, 2, 3])        # the long 2nd one does not cut the menu
        self.assertEqual(menu["selected"], 2)               # the 3rd choice, not the 4th row

    def test_a_codex_approval_is_read(self):
        menu = tc.screen_prompt(self.codex_screen())
        self.assertEqual(menu["question"], "Would you like to run the following command?")
        self.assertEqual(menu["numbers"], [1, 2, 3])
        self.assertEqual(menu["options"], [
            "Yes, proceed (y)",
            "Yes, and don't ask again for commands that start with `echo hi > note.txt` (p)",
            "No, and tell Codex what to do differently (esc)"])
        self.assertEqual(menu["selected"], 0)
        # the prompt from its question down; the talk above it is not part of it
        self.assertTrue(menu["detail"].startswith("Would you like"), menu["detail"])
        self.assertIn("$ echo hi > note.txt", menu["detail"])
        self.assertNotIn("AGENTS.md", menu["detail"])

    def test_the_codex_box_is_no_menu(self):
        self.assertIsNone(tc.screen_prompt(["› 1. fix it", "", "  gpt-5.6 medium · ~/p"]))
        self.assertIsNone(tc.screen_prompt(["• Done", "", "› Ask Codex to do anything", ""]))

    def test_a_codex_approval_is_answered_with_its_number(self):
        self.screen = self.codex_screen()
        ev = self.card()
        q = ev["questions"][0]["question"]
        self.assertTrue(self.chat.answer(ev["rid"], True, answers={q: "Yes, proceed (y)"}))
        self.assertEqual(self.keys, ["1"])
        self.keys.clear()
        self.status = "working"                          # it ran; then the same question again
        self.chat.mirror_poll()
        self.status = "blocked"
        ev = self.card()
        self.chat.answer(ev["rid"], False)
        self.assertEqual(self.keys, ["3"])               # its No

    def test_the_trust_question_is_a_card(self):
        ev = self.card()
        self.assertEqual([o["label"] for o in ev["questions"][0]["options"]],
                         ["No, exit", "Yes, I trust this folder"])
        self.assertIn("Quick safety check", ev["questions"][0]["question"])
        self.assertEqual(len(self.chat.view()["pending"]), 1)
        self.chat.mirror_poll()
        self.assertEqual(len(self.chat.view()["pending"]), 1)        # not made twice

    def test_a_menu_without_numbers_is_walked_with_arrows(self):
        ev = self.card()
        q = ev["questions"][0]["question"]
        self.assertTrue(self.chat.answer(ev["rid"], True, answers={q: "Yes, I trust this folder"}))
        self.assertEqual(self.keys, ["down", "enter"])

    def test_the_chosen_row_needs_no_arrow(self):
        ev = self.card()
        q = ev["questions"][0]["question"]
        self.chat.answer(ev["rid"], True, answers={q: "No, exit"})
        self.assertEqual(self.keys, ["enter"])

    def test_a_numbered_menu_takes_its_number(self):
        self.screen = PERMISSION_SCREEN
        ev = self.card()
        q = ev["questions"][0]["question"]
        self.chat.answer(ev["rid"], True, answers={q: "Yes, allow all edits"})
        self.assertEqual(self.keys, ["2"])

    def test_skip_leaves_the_trust_question_to_the_tab(self):
        # its No and its Esc both end Claude: a skip presses nothing
        ev = self.card()
        self.chat.answer(ev["rid"], False)
        self.assertEqual(self.keys, [])
        self.assertIsNone(self.card())                  # not asked again while it waits

    def test_skip_on_a_permission_question_picks_no(self):
        self.screen = PERMISSION_SCREEN
        ev = self.card()
        self.chat.answer(ev["rid"], False)
        self.assertEqual(self.keys, ["3"])

    def test_skip_on_a_numbered_menu_without_no_presses_esc(self):
        self.screen = [
            " Would you like to proceed?",
            " ❯ 1. Yes, clear context",
            "   2. Yes, manually approve edits",
            "   3. Type here to tell Claude what to change",
            " Esc to cancel",
        ]
        ev = self.card()
        self.chat.answer(ev["rid"], False)
        self.assertEqual(self.keys, ["esc"])

    def test_multi_select_checkbox_screen_is_no_menu(self):
        self.assertIsNone(tc.screen_prompt([
            " Pick changes",
            " ❯ 1. [ ] First",
            "   2. [ ] Second",
            "   3. [ ] Type something",
            "     Next",
            " Enter to select · Esc to cancel",
        ]))

    def test_the_whole_prompt_shows_however_long(self):
        cmd = ["   line %d of a long command" % i for i in range(12)]
        self.screen = ["────────", " Bash command", ""] + cmd + ["", " Do you want to proceed?",
                       " ❯ 1. Yes", "   2. No (esc)", ""]
        ev = self.card()
        self.assertEqual(ev["questions"][0]["question"], "Do you want to proceed?")
        for line in cmd:
            self.assertIn(line.strip(), ev["detail"])
        self.assertNotIn("cut", ev["detail"])

    def test_a_prompt_taller_than_the_screen_says_so(self):
        self.screen = ["  more of it %d" % i for i in range(40)] + [" Do you want to proceed?",
                                                                     " ❯ 1. Yes", "   2. No"]
        self.assertIn("open the tab", self.card()["detail"])

    def test_every_key_waits_for_the_menu_to_be_there(self):
        ev = self.card()
        q = ev["questions"][0]["question"]
        hook = self.mgr.tab_hook

        def gone_after_one(tab, text=None, key=None, queue=False, screen=False):
            out = hook(tab, text, key, queue, screen)
            if key is not None:
                self.status = "idle"                    # answered at the desk meanwhile
            return out
        self.mgr.tab_hook = gone_after_one
        with self.assertRaises(tc._Gone):
            self.chat.answer(ev["rid"], True, answers={q: "Yes, I trust this folder"})
        self.assertEqual(self.keys, ["down"])

    def test_a_menu_that_is_gone_presses_nothing(self):
        ev = self.card()
        q = ev["questions"][0]["question"]
        self.status = "idle"
        with self.assertRaises(tc._Gone):
            self.chat.answer(ev["rid"], True, answers={q: "No, exit"})
        self.assertEqual(self.keys, [])

    def test_the_card_goes_when_the_tab_goes_on(self):
        self.card()
        self.status = "idle"
        self.chat.mirror_poll()
        self.assertEqual(self.chat.view()["pending"], [])

    def test_the_same_menu_asked_again_is_a_card_again(self):
        ev = self.card()
        q = ev["questions"][0]["question"]
        self.chat.answer(ev["rid"], True, answers={q: "No, exit"})
        self.assertIsNone(self.card())                  # still on screen: not asked twice
        self.status = "idle"
        self.chat.mirror_poll()
        self.status = "blocked"
        self.assertEqual(self.card()["rid"], ev["rid"])

    def test_a_blocked_tab_with_no_menu_makes_no_card(self):
        self.screen = ["────", "❯ hello", "────"]
        self.assertIsNone(self.card())

    def test_a_hint_under_a_numbered_menu_is_not_a_choice(self):
        menu = tc.screen_prompt([" Do you want to run it?", " ❯ 1. Yes", "   2. No", "   Esc to cancel"])
        self.assertEqual(menu["options"], ["Yes", "No"])

    def test_the_parser(self):
        self.assertIsNone(tc.screen_prompt(None))
        self.assertEqual(tc.screen_prompt(PERMISSION_SCREEN)["numbers"], [1, 2, 3])
        self.assertIsNone(tc.screen_prompt([" ❯ a", "   b"]))          # two rows, no number, no "Enter to confirm"

    def test_claude_ascii_home_trust_menu_card_and_answer(self):
        home_trust = [
            "",
            "Accessing workspace:",
            "",
            "/home/eason",
            "",
            "Quick safety check: Is this a project you created or one you trust?",
            "",
            "Security guide",
            "",
            "> No, exit",
            "  Yes, I trust this folder",
            "",
            "Enter to confirm · Esc to cancel",
        ]
        menu = tc.screen_prompt(home_trust, "claude")
        self.assertIsNotNone(menu)
        self.assertEqual(menu["options"], ["No, exit", "Yes, I trust this folder"])
        self.assertEqual(menu["numbers"], [None, None])
        self.assertEqual(menu["selected"], 0)
        self.assertTrue(menu["question"].startswith("Quick safety check:"), menu["question"])

        moved = list(home_trust)
        moved[9] = "  No, exit"
        moved[10] = "> Yes, I trust this folder"
        menu2 = tc.screen_prompt(moved, "claude")
        self.assertEqual(menu2["id"], menu["id"])
        self.assertEqual(menu2["selected"], 1)

        self.screen = home_trust
        self.status = "blocked"
        ev = self.card()
        self.assertIsNotNone(ev)
        q = ev["questions"][0]["question"]
        self.assertTrue(self.chat.answer(ev["rid"], True, answers={q: "Yes, I trust this folder"}))
        self.assertEqual(self.keys, ["down", "enter"])

    def test_claude_lowercase_enter_to_confirm_home_trust_menu(self):
        screen = [
            "─" * 80,
            " Accessing workspace:",
            "",
            " /home/eason",
            "",
            " Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source project, or work from your team). If not,",
            " take a moment to review what's in this folder first.",
            "",
            " Claude Code'll be able to read, edit, and execute files here. This is your home folder, so Yes lasts for this session only.",
            "",
            " Security guide",
            "",
            " ❯ No, exit",
            "   Yes, I trust this folder",
            "",
            " enter to confirm · esc to cancel",
        ]
        menu = tc.screen_prompt(screen, "claude")
        self.assertIsNotNone(menu)
        self.assertEqual(menu["options"], ["No, exit", "Yes, I trust this folder"])
        self.assertEqual(menu["numbers"], [None, None])
        self.assertEqual(menu["selected"], 0)
        self.assertTrue(menu["question"].startswith("Quick safety check:"), menu["question"])

        self.screen = screen
        self.status = "blocked"
        ev = self.card()
        self.assertIsNotNone(ev)
        q = ev["questions"][0]["question"]
        self.assertTrue(self.chat.answer(ev["rid"], True, answers={q: "Yes, I trust this folder"}))
        self.assertEqual(self.keys, ["down", "enter"])

    def test_screen_menu_matches_are_case_insensitive(self):
        self.assertEqual(tc._block_left("Will automatically BLOCK THIS REQUEST IN 0:12"), 12)
        lower_ask = [
            "────────",
            " quick safety check: trust?",
            " Detail line",
            " ❯ 1. Yes",
            "   2. no, cancel",
            " enter to confirm · esc to cancel",
        ]
        menu = tc.screen_prompt(lower_ask, "claude")
        self.assertIsNotNone(menu)
        self.assertEqual(menu["question"], "quick safety check: trust?")
        self.assertEqual(self.chat._screen_keys(menu, {"input": {"questions": [{"question": menu["question"]}]}}, False, None), ["2"])

        agy_rows = [
            " question 1/2: Pick one",
            " > 1. Alpha",
            "   2. Beta",
            "   3. write-in...",
            " ↑/↓ Navigate · ENTER SELECT · esc Skip",
        ]
        agy = tc.screen_prompt(agy_rows, "agy")
        self.assertIsNotNone(agy)
        self.assertEqual(agy["question"], "Pick one")
        self.assertEqual(agy["options"], ["Alpha", "Beta"])
        self.assertTrue(agy.get("esc_skips"))

        ansi = "──────────\n❯\xa0\x1b[2mtry \"hello\"\x1b[22m\n──────────\n"
        self.assertEqual(tc.screen_suggestion(ansi), "")

    def test_claude_footerless_auto_mode_modal_card(self):
        modal = "\n".join([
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
        p = tc.screen_prompt(modal.splitlines(), "claude")
        self.assertIsNotNone(p)
        self.assertEqual(p["question"], "Make auto mode your default permission mode?")
        self.assertEqual(
            p["options"],
            ["Yes, set auto mode as my default permission mode", "No, keep bypass permissions"],
        )
        self.assertEqual(p["numbers"], [None, None])
        self.assertEqual(p["selected"], 1)

        moved = modal.replace(
            "    Yes, set auto mode as my default permission mode\n  ❯ No, keep bypass permissions",
            "  ❯ Yes, set auto mode as my default permission mode\n    No, keep bypass permissions",
        )
        p_yes = tc.screen_prompt(moved.splitlines(), "claude")
        self.assertIsNotNone(p_yes)
        self.assertEqual(p["id"], p_yes["id"])

        self.screen = modal.splitlines()
        self.status = "blocked"
        ev = self.card()
        self.assertIsNotNone(ev)
        q = ev["questions"][0]["question"]
        self.assertTrue(self.chat.answer(ev["rid"], True, answers={q: "No, keep bypass permissions"}))
        self.assertEqual(self.keys, ["enter"])

        self.keys.clear()
        self.status = "idle"
        self.chat.mirror_poll()
        self.status = "blocked"
        ev2 = self.card()
        self.assertIsNotNone(ev2)
        self.assertTrue(
            self.chat.answer(ev2["rid"], True, answers={q: "Yes, set auto mode as my default permission mode"})
        )
        self.assertEqual(self.keys, ["up", "enter"])

        self.assertIsNone(tc.screen_prompt("────\n❯ a\n  b\n────".splitlines(), "claude"))
        self.assertIsNone(tc.screen_prompt([" ❯ a", "   b"], "claude"))


class TabTalkTest(Base):
    """A Claude tab's reply line that starts with @name is typed into that tab."""

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        tc.MIRROR_EVERY = 3600
        self.tx = {}
        for t in ("ta", "tb"):
            self.tx[t] = os.path.join(self.dir, t + ".jsonl")
            shutil.copy(os.path.join(HERE, "fixtures", "chat", "tab_transcript.jsonl"), self.tx[t])
        self.titles = {"ta": "Alpha", "tb": "Beta"}
        self.tabs = [{"id": "ta", "title": "Alpha", "group": "", "color": "", "key": "ai-a"},
                     {"id": "tb", "title": "Beta", "group": "Work", "color": "blue", "key": "ai-b"}]
        self.typed, self.refuse = [], set()

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                return {"title": self.titles[tab], "status": "idle", "transcript": self.tx[tab], "cli": "claude"}
            if tab in self.refuse:
                return 409, {"error": "that tab is asking something"}
            self.typed.append((tab, text))
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        self.mgr.tabs_hook = lambda: [dict(t) for t in self.tabs]
        self.mgr.tab_ops = lambda op, target=None, body=None: (200, {"ok": True})
        self.mgr.roster_dir = os.path.join(self.dir, "hooks")
        os.makedirs(self.mgr.roster_dir)
        self.mgr.sync_tabs()
        self.a, self.b = (next(c for c in self.mgr.chats.values() if c.mirrored and c.meta["tab"]["id"] == t)
                          for t in ("ta", "tb"))
        self.a.mirror_poll()
        self.b.mirror_poll()

    def say(self, tab, text):
        with open(self.tx[tab], "a") as f:
            f.write(json.dumps({"type": "assistant", "message": {"content": [
                {"type": "text", "text": text}]}}) + "\n")
        (self.a if tab == "ta" else self.b).mirror_poll()

    def test_a_line_starting_with_at_name_goes_to_that_tab(self):
        self.say("ta", "Let me ask.\n@beta: can you check the build?")
        self.assertEqual(self.typed, [("tb", "[from @alpha]: Let me ask.\n@beta: can you check the build?")])
        self.assertTrue(any(e["t"] == "relay" and e["to"] == "beta" for e in self.a.events))
        self.say("tb", "@alpha: it passes")                   # and back
        self.assertEqual(self.typed[-1], ("ta", "[from @beta]: @alpha: it passes"))

    def test_no_mention_no_name_and_no_self_send_nothing(self):
        self.say("ta", "all done, nobody to ask")
        self.say("ta", "@nobody: hello")
        self.say("ta", "@alpha: talking to myself")
        self.assertEqual(self.typed, [])

    def test_the_past_is_not_sent(self):
        with open(self.tx["ta"], "a") as f:
            f.write(json.dumps({"type": "assistant", "message": {"content": [
                {"type": "text", "text": "@beta: an old line"}]}}) + "\n")
        self.a.meta["mirror"] = {}                            # a first look again: the past
        self.a.mirror_poll()
        self.assertEqual(self.typed, [])

    def test_a_tab_that_cannot_take_it_says_so_in_the_sender(self):
        self.refuse.add("tb")
        self.say("ta", "@beta: hello")
        self.assertTrue(any(e["t"] == "error" and "beta" in e["text"] for e in self.a.events))

    def test_tabs_in_one_group_leave_it_to_the_group(self):
        code, out = self.mgr.create_group({"members": [self.a.id, self.b.id]})
        self.assertEqual(code, 200, out)
        group = self.mgr.groups[out["group"]["id"]]
        group.send("@alpha ask beta")
        with open(self.tx["ta"], "a") as f:                  # the group's question reaches the tab
            f.write(json.dumps({"type": "user", "message": {"content": self.typed[-1][1]}}) + "\n")
        self.say("ta", "@beta: hello")
        to_b = [t[1] for t in self.typed if t[0] == "tb"]
        self.assertEqual(len(to_b), 1)                      # once, through the group
        self.assertTrue(to_b[0].endswith("[alpha]: @beta: hello"))
        self.assertTrue(any(e["t"] == "relay" for e in group.events))

    def test_a_bracket_typed_at_the_desk_is_no_group_line(self):
        code, out = self.mgr.create_group({"members": [self.a.id, self.b.id]})
        group = self.mgr.groups[out["group"]["id"]]
        with open(self.tx["ta"], "a") as f:
            f.write(json.dumps({"type": "user", "message": {"content": "[WIP]: tidy the parser"}}) + "\n")
        self.say("ta", "@beta: can you look at this?")
        self.assertEqual([e for e in group.events if e["t"] == "say"], [])
        self.assertEqual(self.typed, [("tb", "[from @alpha]: @beta: can you look at this?")])

    def test_a_groups_name_is_its_member_not_a_tab_of_the_same_name(self):
        self.tabs.append({"id": "tc", "title": "Gamma 2", "group": "", "color": "", "key": "ai-c"})
        self.titles["tc"] = "Gamma 2"
        self.tx["tc"] = self.tx["tb"]
        self.mgr.sync_tabs()                                # a tab named gamma-2
        other = self.new(title="Gamma")
        code, out = self.mgr.create_group({"members": [self.a.id, self.b.id, other.id]})
        group = self.mgr.groups[out["group"]["id"]]
        group.meta["alias"][self.b.id] = "gamma-2"         # and the group calls beta so
        self.say("ta", "@gamma-2: hello")
        self.assertEqual([t[0] for t in self.typed], ["tb"])
        self.say("ta", "@gamma: hello")                      # a member with no tab
        self.assertTrue(any(e["t"] == "error" and "not a tab" in e["text"] for e in self.a.events))

    def test_tabs_in_one_group_talk_directly_when_asked_alone(self):
        code, out = self.mgr.create_group({"members": [self.a.id, self.b.id]})
        group = self.mgr.groups[out["group"]["id"]]
        self.say("ta", "@beta: hello")                       # asked at the desk: not the group's
        self.assertEqual([t for t in self.typed if t[0] == "tb"], [("tb", "[from @alpha]: @beta: hello")])
        self.assertTrue(any(e["t"] == "relay" and e["to"] == "beta" for e in self.a.events))
        self.assertEqual([e for e in group.events if e["t"] in ("say", "relay")], [])

    def test_tabs_of_one_name_are_told_apart_by_their_group(self):
        for c, group in ((self.a, "EHR330"), (self.b, "Work")):
            c.meta["title"] = "claude"
            c.meta["tab"]["group"] = group
        names = sorted(self.mgr.tab_names())
        self.assertEqual(names, ["ehr330-claude", "work-claude"])

    def test_a_file_a_code_block_or_a_mention_is_no_call(self):
        self.say("ta", "@beta.py is the file\n@beta/x.md too")
        self.say("ta", "Like this:\n```\n@beta: hello\n```\ndone")
        self.assertEqual(self.typed, [])
        self.say("ta", "@beta, please look")              # only a mention: no colon
        self.say("ta", "@beta 同意我的 review。")
        self.assertEqual(self.typed, [])
        self.say("ta", "@beta: and this")
        self.say("ta", "@beta：好")                          # a Chinese colon too
        self.assertEqual(len(self.typed), 2)
        self.assertEqual(tc.mentions("@beta，請看"), [])
        self.assertEqual(tc.mentions("@alpha, @beta：請看"), ["alpha", "beta"])

    def test_the_same_file_by_another_path_is_no_new_conversation(self):
        link = os.path.join(self.dir, "acct")
        os.symlink(self.dir, link)                  # an account's config dir: projects is a link
        before = len(self.a.events)
        self.a._mirror_read(os.path.join(link, os.path.basename(self.tx["ta"])))
        self.assertEqual(len(self.a.events), before)
        self.say("ta", "@beta: still here")
        self.assertEqual(len(self.typed), 1)

    def send(self, chat, text):
        return tc.api(self.mgr, "POST", [chat.id, "send"], {"text": text})

    def test_me_and_another_is_one_bubble(self):
        self.send(self.a, "@alpha @beta compare")
        self.assertEqual(sorted(self.typed), [("ta", "compare"), ("tb", "compare")])
        self.assertFalse([e for e in self.a.events if e["t"] == "user" and e.get("to")])

    def test_a_long_group_message_reaches_a_tab_cut(self):
        code, out = self.mgr.create_group({"members": [self.a.id, self.b.id]})
        group = self.mgr.groups[out["group"]["id"]]
        group.send("@beta " + "y" * 9000)
        [(tab, text)] = self.typed
        self.assertEqual(tab, "tb")
        self.assertLessEqual(len(text), 8000)

    def test_a_file_name_first_goes_to_the_chat(self):
        self.send(self.a, "@beta.py fix this")
        self.assertEqual(self.typed, [("ta", "@beta.py fix this")])

    def test_the_user_at_names_send_to_those_tabs_only(self):
        self.assertEqual(self.send(self.a, "@beta can you check the build?")[0], 200)
        self.assertEqual(self.typed, [("tb", "can you check the build?")])
        self.assertTrue(any(e["t"] == "user" and e.get("to") == ["beta"] for e in self.a.events))
        self.typed.clear()
        self.assertEqual(self.send(self.a, "@alpha, @beta hello")[0], 200)
        self.assertEqual(sorted(self.typed), [("ta", "hello"), ("tb", "hello")])

    def test_no_known_name_first_the_chat_takes_it(self):
        self.send(self.a, "@nobody hello")
        self.send(self.a, "ask @beta later")
        self.assertEqual(self.typed, [("ta", "@nobody hello"), ("ta", "ask @beta later")])

    def test_a_tab_that_cannot_take_it_is_said(self):
        self.refuse.add("tb")
        code, out = self.send(self.a, "@beta hello")
        self.assertNotEqual(code, 200)
        self.assertIn("beta", out["error"])

    def test_the_list_gives_each_tab_its_name_for_the_text_box(self):
        at = {r["id"]: r.get("at") for r in self.mgr.listing()}
        self.assertEqual((at[self.a.id], at[self.b.id]), ("alpha", "beta"))
        self.assertTrue(all(at[c.id] is None for c in self.mgr.chats.values() if not c.mirrored))

    def roster(self, key):
        path = os.path.join(self.mgr.roster_dir, key + ".roster")
        if not os.path.exists(path):
            return None
        with open(path) as f:
            return json.load(f)["hookSpecificOutput"]

    def test_the_roster_tells_each_tab_who_is_there(self):
        a = self.roster("ai-a")
        self.assertEqual(a["hookEventName"], "UserPromptSubmit")
        self.assertIn("@alpha", a["additionalContext"])
        self.assertIn("@beta", a["additionalContext"])
        self.assertIn("@beta", self.roster("ai-b")["additionalContext"])
        path = os.path.join(self.mgr.roster_dir, "ai-a.roster")
        before = os.stat(path).st_mtime_ns
        time.sleep(0.02)
        self.mgr.sync_tabs()
        self.assertEqual(os.stat(path).st_mtime_ns, before)         # unchanged: not written again
        self.tabs.pop()                                              # Beta closes
        for _ in range(tc.GONE_AFTER + 1):
            self.mgr.sync_tabs()
        self.assertIsNone(self.roster("ai-b"))
        self.assertIsNone(self.roster("ai-a"))                       # alone: nobody to talk to

    def test_a_roster_left_from_before_a_restart_goes(self):
        old = os.path.join(self.mgr.roster_dir, "ai-old.roster")
        with open(old, "w") as f:
            f.write("{}")
        self.mgr._rosters.clear()                                    # a new tabit knows nothing
        self.mgr.sync_tabs()
        self.assertFalse(os.path.exists(old))
        self.assertIsNotNone(self.roster("ai-a"))

    def test_a_long_reply_reaches_the_other_tab_cut(self):
        self.say("ta", "@beta: here it is\n" + "x" * 9000)
        [(tab, text)] = self.typed
        self.assertEqual(tab, "tb")
        self.assertLessEqual(len(text), tc.TAB_TEXT)
        self.assertTrue(text.endswith("(cut)"))

    def test_narration_notes_do_not_relay_and_multi_mentions_are_scoped(self):
        # thinking/narration notes (note=True) never trigger @tab relays
        self.mgr._tab_talk(self.a, {"t": "text", "text": "@beta: inner note", "note": True})
        self.assertEqual(self.typed, [])
        # multi-target reply sends only each target's own @section
        self.tabs.append({"id": "tc", "title": "Gamma", "group": "", "color": "", "key": "ai-c"})
        self.titles["tc"] = "Gamma"
        self.tx["tc"] = self.tx["tb"]
        self.mgr.sync_tabs()
        self.say("ta", "Summary for Chris\n@beta: check logs\nplease run df\n@gamma: restart nginx")
        self.assertEqual(
            self.typed,
            [
                ("tb", "[from @alpha]: Summary for Chris\n@beta: check logs\nplease run df"),
                ("tc", "[from @alpha]: Summary for Chris\n@gamma: restart nginx"),
            ],
        )

    def test_direct_tab_talk_stops_at_tab_max_hops_and_human_resets(self):
        for i in range(tc.TAB_MAX_HOPS):
            if i % 2 == 0:
                self.say("ta", "@beta: ping %d" % i)
            else:
                self.say("tb", "@alpha: pong %d" % i)
        self.assertEqual(len(self.typed), tc.TAB_MAX_HOPS)
        self.say("ta", "@beta: one too many")
        self.assertEqual(len(self.typed), tc.TAB_MAX_HOPS)
        self.assertTrue(any(e["t"] == "notice" and "Paused" in e["text"] for e in self.a.events))
        # decaying the timestamp also resets the hop counter even without a human message
        cid, (hops, _ts) = next(iter(self.mgr._tab_hops.items()))
        self.mgr._tab_hops[cid] = (hops, time.time() - tc.TAB_HOPS_DECAY - 1)
        src = self.a if cid == self.a.id else self.b
        if src is self.a:
            self.say("ta", "@beta: after decay")
            self.assertEqual(self.typed[-1], ("tb", "[from @alpha]: @beta: after decay"))
        else:
            self.say("tb", "@alpha: after decay")
            self.assertEqual(self.typed[-1], ("ta", "[from @beta]: @alpha: after decay"))
        # a message from the user resets the hop counter
        self.send(self.a, "human message")
        self.say("ta", "@beta: fresh ping")
        self.assertEqual(self.typed[-1], ("tb", "[from @alpha]: @beta: fresh ping"))

    def test_roster_skips_non_claude_tabs_and_cleans_sent_marker(self):
        self.tabs.append({"id": "tc", "title": "AgyTab", "group": "", "color": "", "key": "ai-agy", "cli": "agy"})
        self.titles["tc"] = "AgyTab"
        self.tx["tc"] = self.tx["tb"]
        self.mgr.sync_tabs()
        self.assertIsNone(self.roster("ai-agy"))
        self.assertIsNotNone(self.roster("ai-a"))
        sent_marker = os.path.join(self.mgr.roster_dir, "ai-b.roster.sent")
        with open(sent_marker, "w") as f:
            f.write("{}")
        self.tabs = [t for t in self.tabs if t["id"] == "ta"]
        for _ in range(tc.GONE_AFTER + 1):
            self.mgr.sync_tabs()
        self.assertIsNone(self.roster("ai-b"))
        self.assertFalse(os.path.exists(sent_marker))


class ReplyTest(Base):
    def ask(self, chat, text, **body):
        code, out = tc.api(self.mgr, "POST", [chat.id, "send"], dict({"text": text}, **body))
        self.assertEqual(code, 200, out)

    def test_a_reply_is_kept_with_a_short_quote_and_claude_is_told(self):
        chat = self.new()
        self.ask(chat, "first thing")
        wait(lambda: "done" in self.kinds(chat))
        first = next(e for e in chat.events if e["t"] == "user")
        self.ask(chat, "about that", reply=first["seq"])
        wait(lambda: self.kinds(chat).count("done") == 2)
        mine = [e for e in chat.events if e["t"] == "user"][1]
        self.assertEqual(mine["text"], "about that")
        self.assertEqual(mine["reply"], {"seq": first["seq"], "who": "You", "snip": "first thing"})
        said = [e["text"] for e in chat.events if e["t"] == "text"][-1]
        self.assertEqual(said, 'echo: [In reply to You: "first thing"]\nabout that')

    def test_a_claude_message_can_be_replied_to_and_a_bad_target_is_ignored(self):
        chat = self.new()
        self.ask(chat, "hello")
        wait(lambda: "done" in self.kinds(chat))
        answer = next(e for e in chat.events if e["t"] == "text")
        self.assertEqual(chat.quote(answer["seq"])["who"], "Claude")
        for bad in (None, "x", True, 0, 9999, 1.5):
            self.assertIsNone(chat.quote(bad), bad)
        self.assertIsNone(chat.quote(next(e["seq"] for e in chat.events if e["t"] == "done")))
        self.ask(chat, "again", reply=9999)
        wait(lambda: self.kinds(chat).count("done") == 2)
        self.assertNotIn("reply", [e for e in chat.events if e["t"] == "user"][1])

    def test_a_reply_in_a_group_reaches_the_members(self):
        a, b = self.new(title="aa"), self.new(title="bb")
        code, out = self.mgr.create_group({"members": [a.id, b.id]})
        group = self.mgr.groups[out["group"]["id"]]
        group.send("start")
        wait(lambda: len([e for e in group.events if e["t"] == "say"]) == 2)
        say = next(e for e in group.events if e["t"] == "say")
        code, _ = tc.group_api(self.mgr, "POST", [group.id, "send"],
                               {"text": "@aa more please", "reply": say["seq"]})
        self.assertEqual(code, 200)
        mine = [e for e in group.events if e["t"] == "user"][-1]
        self.assertEqual(mine["reply"]["who"], say["name"])
        wait(lambda: any("In reply to" in (e.get("text") or "") for e in a.events if e["t"] == "text"))


class TranscriptTimeTest(unittest.TestCase):
    def test_event_keeps_the_time_of_its_line(self):
        raw = {"type": "user", "timestamp": "2026-11-01T06:05:30.500Z", "message": {"content": "hi"}}
        [ev] = tc.transcript_events(raw)
        self.assertEqual(ev["ts"], 1793513130.5)

    def test_line_without_time_gets_none(self):
        [ev] = tc.transcript_events({"type": "user", "message": {"content": "hi"}})
        self.assertNotIn("ts", ev)


class QueuedMessageTest(unittest.TestCase):
    """A message sent while Claude works reaches it inside the turn, as an
    attachment line, not a user line: the chat still shows it."""

    def line(self, prompt, mode="prompt", kind="human"):
        return {"type": "attachment", "timestamp": "2026-11-04T12:28:03.470Z",
                "attachment": {"type": "queued_command", "prompt": prompt,
                               "commandMode": mode, "origin": {"kind": kind}}}

    def test_a_message_sent_mid_turn_shows(self):
        [ev] = tc.transcript_events(self.line("Also say SECOND"))
        self.assertEqual((ev["t"], ev["text"]), ("user", "Also say SECOND"))

    def test_notes_that_are_not_typed_do_not(self):
        self.assertEqual(tc.transcript_events(self.line("<task-notification>x")), [])
        self.assertEqual(tc.transcript_events(self.line("x", mode="task-notification")), [])
        self.assertEqual(tc.transcript_events(self.line("x", kind="task")), [])
        self.assertEqual(tc.transcript_events({"type": "attachment", "attachment": {"type": "date"}}), [])


class HeldLineTest(Base):
    """A line sent while the tab's Claude works waits in Claude Code's queue:
    the chat shows it as queued, and it can be taken back until Claude reads it."""

    HINT = "❯ Press up to edit queued messages"

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        tc.MIRROR_EVERY = 3600
        self.path = os.path.join(self.dir, "tx.jsonl")
        open(self.path, "w").close()
        self.screen = ["─" * 20, self.HINT, "─" * 20]
        self.keys, self.typed = [], []
        self.pops = True             # Up brings the held lines back
        self.status = "working"
        self.bg = None

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                if self.status == "error":
                    return {"error": "x"}
                info = {"title": "MOT", "status": self.status, "transcript": self.path, "cli": "claude"}
                if self.bg is not None:
                    info["bg"] = self.bg
                if screen:
                    info["screen"] = self.screen
                return info
            if key:
                self.keys.append(key)
                if key == "up" and self.pops:
                    for t in self.held():
                        self.op("popAll", t)
            else:
                self.typed.append(text)
                self.op("enqueue", text)
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "x"}})
        self.chat = self.mgr.get(out["chat"]["id"])
        self.chat.mirror_poll()

    def op(self, operation, text=None):
        line = {"type": "queue-operation", "operation": operation, "sessionId": "s"}
        if text is not None:
            line["content"] = text
        with open(self.path, "a") as f:
            f.write(json.dumps(line) + "\n")

    def held(self):
        return self.chat._live_queue(self.path)[0]

    def shown(self):
        self.chat.mirror_poll()
        return [q["text"] for q in self.chat.view()["queued"]]

    def test_the_queue_follows_claude_code(self):
        q = []
        for op, text in (("enqueue", "a"), ("enqueue", "b"), ("enqueue", "c"),
                         ("dequeue", None), ("remove", "c")):
            tc.queue_step(q, {"type": "queue-operation", "operation": op, "content": text})
        self.assertEqual(q, ["b"])
        tc.queue_step(q, {"type": "queue-operation", "operation": "popAll", "content": "b"})
        self.assertEqual(q, [])
        self.assertFalse(tc.queue_step(q, {"type": "user"}))

    def test_held_lines_show_until_claude_reads_them(self):
        self.op("enqueue", "first")
        self.op("enqueue", "<task-notification>x")       # Claude's own note
        self.op("enqueue", "[from @lpr] hi")              # another tab's
        self.assertEqual(self.shown(), ["first"])
        self.op("remove", "first")                        # read mid-turn
        self.assertEqual(self.shown(), [])

    def test_a_held_line_is_taken_back_and_the_others_typed_again(self):
        self.op("enqueue", "keep one")
        self.op("enqueue", "take me back")
        self.op("enqueue", "keep two")
        self.chat.mirror_poll()
        key = [q["key"] for q in self.chat.view()["queued"] if q["text"] == "take me back"][0]
        code, out = self.chat.unqueue(key)
        self.assertEqual((code, out.get("text")), (200, "take me back"))
        self.assertEqual(self.keys[0], "up")
        self.assertEqual(self.keys[-1], "ctrl-u")         # the box is emptied before typing
        self.assertEqual(self.typed, ["keep one", "keep two"])
        self.assertEqual(self.shown(), ["keep one", "keep two"])

    def test_a_line_already_read_is_not_taken_back(self):
        self.op("enqueue", "late")
        self.chat.mirror_poll()
        key = self.chat.view()["queued"][0]["key"]
        self.op("remove", "late")
        self.assertEqual(self.chat.unqueue(key)[0], 409)
        self.assertEqual(self.keys, [])

    def test_text_in_the_box_stops_it(self):
        # Up would move in the person's own draft: leave it to the tab
        self.op("enqueue", "x")
        self.chat.mirror_poll()
        self.screen = ["─" * 20, "❯ my draft", "─" * 20]
        self.assertEqual(self.chat.unqueue(self.chat.view()["queued"][0]["key"])[0], 409)
        self.assertEqual(self.keys, [])

    def test_read_just_before_up_types_nothing_again(self):
        self.op("enqueue", "x")
        self.chat.mirror_poll()
        self.pops = False            # Claude took it in: Up only shows an old line
        self.addCleanup(setattr, tc, "UNQUEUE_WAIT", tc.UNQUEUE_WAIT)
        tc.UNQUEUE_WAIT = 0.3
        self.assertEqual(self.chat.unqueue(self.chat.view()["queued"][0]["key"])[0], 409)
        self.assertEqual(self.keys[-1], "ctrl-u")         # the old line is cleared away
        self.assertEqual(self.typed, [])

    def test_read_as_up_is_pressed_is_not_typed_again(self):
        # Claude takes the lines in at that moment: they leave its queue as
        # "remove", not "popAll", and must not be sent twice
        self.op("enqueue", "x")
        self.op("enqueue", "y")
        self.chat.mirror_poll()
        self.pops = False
        real = self.mgr.tab_hook

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if key == "up":
                self.op("remove", "x")
                self.op("remove", "y")
            return real(tab, text, key, queue, screen)
        self.mgr.tab_hook = hook
        key = self.chat.view()["queued"][0]["key"]
        self.assertEqual(self.chat.unqueue(key)[0], 409)
        self.assertEqual(self.typed, [])


    def saved(self):
        return self.chat.meta["mirror"]["queue"]

    def test_a_missed_step_is_cleared_when_the_tab_is_calm(self):
        # as seen: Claude took a newer note first, so the head stayed for good,
        # and a line Claude had answered still showed as queued
        for op, text in (("enqueue", "<task-notification>1"), ("enqueue", "<task-notification>2"),
                         ("enqueue", "<task-notification>3"), ("dequeue", None),
                         ("remove", "<task-notification>2"), ("remove", "<task-notification>1"),
                         ("enqueue", "x"), ("dequeue", None)):
            self.op(op, text)
        self.assertEqual(self.shown(), ["x"])
        self.status = "ready"
        self.assertEqual(self.shown(), ["x"])             # one calm look is not enough
        self.assertEqual(self.shown(), [])
        self.assertEqual(self.saved(), [])

    def test_a_tab_that_is_not_calm_keeps_its_queue(self):
        self.op("enqueue", "x")
        for status in ("working", "blocked", "unknown", "error"):
            self.status = status
            self.assertEqual(self.shown(), ["x"], status)
            self.assertEqual(self.shown(), ["x"], status)
        for status in ("idle", "background", "exited"):
            self.status, self.chat._calm = status, 0
            self.op("enqueue", "x")
            self.chat.mirror_poll()
            self.chat.mirror_poll()
            self.assertEqual(self.saved(), [], status)

    def test_a_calm_look_between_two_busy_ones_clears_nothing(self):
        self.op("enqueue", "late")
        self.status = "ready"
        self.assertEqual(self.shown(), ["late"])
        self.status = "working"
        self.assertEqual(self.shown(), ["late"])
        self.status = "ready"
        self.assertEqual(self.shown(), ["late"])

    def test_a_line_queued_in_the_clearing_read_stays(self):
        self.op("enqueue", "old")
        self.status = "ready"
        self.chat.mirror_poll()
        self.op("enqueue", "new")              # read in the same look that clears
        self.chat.mirror_poll()
        self.assertEqual(self.saved(), ["new"])

    def test_after_a_clear_take_back_says_it_was_read(self):
        self.op("enqueue", "x")
        self.chat.mirror_poll()
        key = self.chat.view()["queued"][0]["key"]
        self.status = "ready"
        self.chat.mirror_poll()
        self.chat.mirror_poll()
        self.assertEqual(self.chat.unqueue(key)[0], 409)
        self.assertEqual(self.keys, [])

    def test_held_lines_survive_a_clear(self):
        self.chat.held = [("k", "wait for the screen")]
        self.pops = False
        self.chat._screen_open = lambda: True
        self.status = "ready"
        self.chat.mirror_poll()
        self.chat.mirror_poll()
        self.assertEqual([q["text"] for q in self.chat.view()["queued"]], ["wait for the screen"])

    def test_background_says_which_work_still_runs(self):
        self.status, self.bg = "background", ["shell: wait (b1)"]
        self.chat.mirror_poll()
        self.assertEqual((self.chat.view()["state"], self.chat.view()["bg"]),
                         ("background", ["shell: wait (b1)"]))
        self.bg = ["shell: wait (b1)", "subagent: review (a1)"]
        ver = self.chat.live_ver
        self.chat.mirror_poll()
        self.assertGreater(self.chat.live_ver, ver)          # a new list reaches the pages
        self.assertEqual(len(self.chat.view()["bg"]), 2)
        self.status, self.bg = "ready", None
        self.chat.mirror_poll()
        self.assertEqual(self.chat.view()["bg"], [])

    def test_bg_list_and_stop_routes(self):
        plain = self.mgr.get(self.mgr.create({})[1]["chat"]["id"])
        self.assertEqual(tc.api(self.mgr, "GET", [plain.id, "bg"], {}), (200, {"tasks": []}))
        self.assertEqual(tc.api(self.mgr, "POST", [plain.id, "bg-stop"], {"task_id": "b1"})[0], 400)
        self.assertEqual(tc.api(self.mgr, "POST", [self.chat.id, "bg-stop"], {})[0], 400)
        ops = []
        sample = [{"id": "bmar1hlfa", "type": "shell", "description": "fwserve",
                   "command": "python3 fwserve.py", "label": "shell: fwserve (bmar1hlfa)",
                   "server": True, "ports": [18951], "stoppable": True}]
        def tab_ops(op, target=None, body=None):
            ops.append((op, target, body))
            if op == "bg_list":
                return 200, {"tasks": sample}
            if op == "bg_stop":
                return 200, {"ok": True, "method": "ui", "task": "fwserve"}
            return 404, {"error": "unknown"}
        self.mgr.tab_ops = tab_ops
        self.assertEqual(tc.api(self.mgr, "GET", [self.chat.id, "bg"], {}), (200, {"tasks": sample}))
        self.assertEqual(tc.api(self.mgr, "POST", [self.chat.id, "bg-stop"], {"task_id": "bmar1hlfa"}),
                         (200, {"ok": True, "method": "ui", "task": "fwserve"}))
        self.assertEqual(ops, [("bg_list", "t1", None), ("bg_stop", "t1", {"task_id": "bmar1hlfa"})])
        # UI stop relies on Claude's <task-notification> so stop_bg_task adds no duplicate notice
        notices = [e for e in self.chat.events if e.get("t") == "notice"]
        self.assertEqual(notices, [])
        # Fallback stop (method != "ui") emits a timeline notice directly
        self.mgr.tab_ops = lambda op, target=None, body=None: (200, {"ok": True, "stopped": [123], "task": "sleep 120"})
        self.assertEqual(tc.api(self.mgr, "POST", [self.chat.id, "bg-stop"], {"task_id": "b1"}),
                         (200, {"ok": True, "stopped": [123], "task": "sleep 120"}))
        notices = [e for e in self.chat.events if e.get("t") == "notice"]
        self.assertEqual([e["text"] for e in notices], ["User stopped background task: sleep 120"])

    def test_killed_task_notification_emits_single_notice_not_queued(self):
        killed = (
            "<task-notification>\n<task-id>b1</task-id>\n"
            "<status>killed</status>\n"
            '<summary>Task "Wait two minutes in the background" was stopped by the user</summary>\n'
            "</task-notification>"
        )
        completed = (
            "<task-notification>\n<task-id>b2</task-id>\n"
            "<status>completed</status>\n"
            "<summary>Done</summary>\n"
            "</task-notification>"
        )
        failed = (
            "<task-notification>\n<task-id>b3</task-id>\n"
            "<status>failed</status>\n"
            "<summary>Failed with exit code 1</summary>\n"
            "</task-notification>"
        )
        with open(self.path, "a") as f:
            for txt in (completed, failed, killed):
                f.write(json.dumps({
                    "type": "queue-operation",
                    "operation": "enqueue",
                    "timestamp": "2026-12-11T07:51:11.716Z",
                    "sessionId": "s",
                    "content": txt,
                }) + "\n")
        self.chat.mirror_poll()
        self.assertEqual(self.chat.view()["queued"], [])
        notices = [e for e in self.chat.events if e.get("t") == "notice"]
        self.assertEqual(len(notices), 1)
        self.assertEqual(notices[0]["text"], "User stopped background task: Wait two minutes in the background")
        self.assertIsInstance(notices[0].get("ts"), float)

    def test_a_dequeue_on_an_empty_queue_does_nothing(self):
        q = []
        self.assertTrue(tc.queue_step(q, {"type": "queue-operation", "operation": "dequeue"}))
        self.assertEqual(q, [])


class SlashCommandTest(Base):
    """Typing / in a tab's chat lists the AI's commands and skills; a command
    the tab ran shows as the user's line, with what it printed."""

    def test_a_command_and_its_output_show(self):
        name = {"type": "system", "subtype": "local_command",
                "content": "<command-name>/context</command-name>\n  <command-message>context"
                           "</command-message>\n  <command-args></command-args>"}
        out = {"type": "system", "subtype": "local_command",
               "content": "<local-command-stdout> \x1b[1mContext Usage\x1b[22m\n12k tokens</local-command-stdout>"}
        self.assertEqual(tc.transcript_events(name), [{"t": "user", "text": "/context"}])
        self.assertEqual(tc.transcript_events(out), [{"t": "cmdout", "text": "Context Usage\n12k tokens"}])
        caveat = {"type": "user", "isMeta": True, "message": {"content": "<local-command-caveat>x</local-command-caveat>"}}
        self.assertEqual(tc.transcript_events(caveat), [])
        other = {"type": "system", "subtype": "turn_duration", "content": None}
        self.assertEqual(tc.transcript_events(other), [])

    def test_a_skill_run_by_name_shows_with_its_words(self):
        line = {"type": "user", "message": {"content": "<command-message>grilling</command-message>\n"
                "<command-name>/grilling</command-name>\n<command-args>my plan</command-args>"}}
        self.assertEqual(tc.transcript_events(line), [{"t": "user", "text": "/grilling my plan"}])
        # a skill's own text quotes the tags further in: that is no command
        body = {"type": "user", "message": {"content": "See <command-name>/x</command-name> above"}}
        self.assertEqual([e["text"] for e in tc.transcript_events(body)],
                         ["See <command-name>/x</command-name> above"])

    def write(self, lines):
        path = os.path.join(self.dir, "t.jsonl")
        with open(path, "w") as f:
            for line in lines:
                f.write(json.dumps(line) + "\n")
        return path

    def test_claude_skills_come_from_its_listing(self):
        def listing(names, initial):
            return {"type": "attachment", "attachment": {
                "type": "skill_listing", "isInitial": initial, "names": names,
                "content": "\n".join("- %s: does %s" % (n, n) for n in names)}}
        path = self.write([listing(["old"], True), listing(["tdd", "grilling"], True),
                           listing(["pdf"], False)])
        got = tc.transcript_skills(path, "claude")
        self.assertEqual([(k["name"], k["description"]) for k in got],
                         [("tdd", "does tdd"), ("grilling", "does grilling"), ("pdf", "does pdf")])

    def test_codex_skills_come_from_its_instructions(self):
        text = ("# Using skills\nThe skills are under ### Available skills.\n## Skills\n### Available skills\n"
                "- imagegen: Make images. (file: r1/imagegen/SKILL.md)\n"
                "- chrome-remote-debugging: Drive Chrome: tabs, pages. (file: /h/s/SKILL.md)\n"
                "### Skill roots\n- r1: /home/x\n")
        path = self.write([{"type": "response_item", "payload": {"type": "message", "role": "developer",
                            "content": [{"type": "input_text", "text": text}]}}])
        got = tc.transcript_skills(path, "codex")
        self.assertEqual([(k["name"], k["description"]) for k in got],
                         [("imagegen", "Make images."), ("chrome-remote-debugging", "Drive Chrome: tabs, pages.")])

    def test_the_chat_lists_commands_for_its_ai(self):
        path = self.write([{"type": "attachment", "attachment": {
            "type": "skill_listing", "isInitial": True, "names": ["tdd"], "content": "- tdd: tests first"}}])
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: \
            {"title": "x", "status": "idle", "transcript": path, "cli": "claude"}
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "x"}})
        chat = self.mgr.get(out["chat"]["id"])
        chat.mirror_poll()
        code, got = tc.api(self.mgr, "GET", [chat.id, "commands"], {})
        self.assertEqual(code, 200)
        self.assertEqual(got["cli"], "claude")
        self.assertIn("compact", [c["name"] for c in got["builtins"]])
        self.assertNotIn("model", [c["name"] for c in got["builtins"]])     # the chat's own switch
        self.assertEqual(got["skills"], [{"name": "tdd", "description": "tests first"}])

    def test_a_new_conversation_borrows_the_last_ones_skills(self):
        # Claude writes its skill list with the first prompt
        old = self.write([{"type": "attachment", "attachment": {
            "type": "skill_listing", "isInitial": True, "names": ["tdd"], "content": "- tdd: tests first"}}])
        new = os.path.join(self.dir, "new.jsonl")
        with open(new, "w") as f:
            f.write(json.dumps({"type": "system", "subtype": "local_command", "content": "x"}) + "\n")
        os.utime(old, (1, 1))
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: \
            {"title": "x", "status": "idle", "transcript": new, "cli": "claude"}
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "x"}})
        chat = self.mgr.get(out["chat"]["id"])
        chat.mirror_poll()
        self.assertEqual([k["name"] for k in chat.commands()["skills"]], ["tdd"])

    def test_a_tab_with_no_file_yet_borrows_too(self):
        self.write([{"type": "attachment", "attachment": {
            "type": "skill_listing", "isInitial": True, "names": ["tdd"], "content": "- tdd: tests first"}}])
        new = os.path.join(self.dir, "not-yet.jsonl")
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: \
            {"title": "x", "status": "idle", "transcript": new, "cli": "claude"}
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "x"}})
        chat = self.mgr.get(out["chat"]["id"])
        chat.mirror_poll()
        self.assertEqual([k["name"] for k in chat.commands()["skills"]], ["tdd"])


class HeldWhileScreenTest(Base):
    """A line sent while the tab's Claude shows one of its screens (/usage)
    waits in tabit: typed then, it would close the screen and go in at once."""

    BOX = ["\u2500" * 40, "\u276f\xa0", "\u2500" * 40, "  status line"]
    USAGE = ["  Settings  Status   Config   Usage   Stats", "  Current week", "  Esc to cancel"]
    STATS = ["  Mon \u2592\u2593", "  Active days: 170/193", "    \u2193 stats"]

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        tc.MIRROR_EVERY = 3600
        self.path = os.path.join(self.dir, "tx.jsonl")
        open(self.path, "w").close()
        self.screen, self.typed = self.USAGE, []

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                info = {"title": "x", "status": "ready", "transcript": self.path, "cli": "claude"}
                if screen:
                    info["screen"] = self.screen
                return info
            self.typed.append(text)
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "x"}})
        self.chat = self.mgr.get(out["chat"]["id"])

    def test_a_screen_shows_while_the_message_box_is_hidden(self):
        self.assertTrue(tc.screen_dialog_open(self.USAGE))
        self.assertTrue(tc.screen_dialog_open(self.STATS))       # its last line differs
        self.assertFalse(tc.screen_dialog_open(["  some reply"] + self.BOX))
        named = ["\u2500" * 40 + " \u30ec\u30d3\u30e5\u30fc \u2500", "\u276f\xa0", "\u2500" * 40]
        self.assertFalse(tc.screen_dialog_open(named))      # a named conversation's box
        draft = ["\u2500" * 40, "\u276f line 1"] + ["  line %d" % i for i in range(2, 16)] + self.BOX[2:] + ["  a", "  b"]
        self.assertFalse(tc.screen_dialog_open(draft))      # a long draft in the box
        self.assertFalse(tc.screen_dialog_open([]))

    def test_lines_wait_for_the_screen_then_go_in_order(self):
        self.assertEqual(self.chat.mirror_send("one")[1].get("held"), True)
        self.screen = self.BOX       # closed, but "one" still waits: "two" goes behind it
        self.chat.mirror_send("two")
        self.assertEqual(self.typed, [])
        self.assertEqual([q["text"] for q in self.chat.view()["queued"]], ["one", "two"])
        self.chat.mirror_poll()
        self.assertEqual(self.typed, ["one", "two"])
        self.assertEqual(self.chat.view()["queued"], [])

    def test_the_planner_chat_wakes_and_the_line_waits_for_it(self):
        status, ops = ["exited"], []

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                return {"title": "x", "status": status[0], "transcript": self.path, "cli": "claude", "screen": self.BOX}
            self.typed.append(text)
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        self.mgr.tab_ops = lambda op, target=None, body=None: (ops.append((op, target)), (200, {"ok": True}))[1]
        conf = os.path.join(self.dir, "planner.json")
        with open(conf, "w") as f:
            json.dump({"manager": self.chat.id}, f)
        with mock.patch.object(tc, "PLANNER_CONF", conf):
            self.assertEqual(self.chat.mirror_send("one")[1].get("held"), True)
            self.assertEqual((ops, self.typed), ([("wake", "t1")], []))
            status[0] = "unknown"                  # still starting: it waits
            self.chat._send_held()
            self.assertEqual(self.typed, [])
            status[0] = "idle"
            self.chat._send_held()
            self.assertEqual(self.typed, ["one"])
            # woken, but it ended again: the line stays, the chat says so, and the next line wakes it again
            status[0] = "exited"
            self.chat.mirror_send("two")
            self.assertEqual(len(ops), 2)
            self.chat._send_held()
            self.assertEqual(self.typed, ["one"])
            self.assertEqual(self.chat._waking, 0)
            self.assertIn("did not start again", self.chat.events[-1]["text"])
            # the next looks keep it while the tab is still ended: never typed into a dead tab
            self.chat._send_held()
            self.chat._send_held()
            self.assertEqual((self.typed, [t for _k, t in self.chat.held]), (["one"], ["two"]))
            self.chat.mirror_send("three")
            self.assertEqual(len(ops), 3)
            status[0] = "idle"
            self.chat._send_held()
            self.assertEqual(self.typed, ["one", "two", "three"])
            # another chat whose AI ended is not woken
            with open(conf, "w") as f:
                json.dump({"manager": "other"}, f)
            status[0] = "exited"
            self.chat.mirror_send("four")
            self.assertEqual(len(ops), 3)

    def test_a_tab_asleep_to_free_memory_wakes_for_a_line(self):
        status, ops = ["exited"], []

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                info = {"title": "x", "status": status[0], "transcript": self.path, "cli": "claude", "screen": self.BOX}
                return dict(info, asleep=True) if status[0] == "exited" else info
            self.typed.append(text)
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        self.mgr.tab_ops = lambda op, target=None, body=None: (ops.append((op, target)), (200, {"ok": True}))[1]
        self.assertEqual(self.chat.mirror_send("hi")[1].get("held"), True)
        self.assertEqual((ops, self.typed), ([("wake", "t1")], []))
        status[0] = "idle"
        self.chat._send_held()
        self.assertEqual(self.typed, ["hi"])

    def test_wake_endpoint_resumes_an_exited_tab(self):
        status, ops = ["exited"], []

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                return {"title": "x", "status": status[0], "transcript": self.path, "cli": "claude", "screen": self.BOX}
            self.typed.append(text)
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        self.mgr.tab_ops = lambda op, target=None, body=None: (ops.append((op, target)), (200, {"ok": True}))[1]

        self.assertEqual(tc.api(self.mgr, "POST", [self.chat.id, "wake"], {}), (200, {"ok": True}))
        self.assertEqual(ops, [("wake", "t1")])
        status[0] = "unknown"
        self.assertEqual(self.chat.mirror_send("resume work")[1].get("held"), True)
        self.assertEqual(self.typed, [])
        status[0] = "idle"
        self.chat._send_held()
        self.assertEqual(self.typed, ["resume work"])

        plain = self.mgr.create({"title": "plain"})[1]["chat"]["id"]
        self.assertEqual(tc.api(self.mgr, "POST", [plain, "wake"], {})[0], 400)
        self.mgr.tab_hook = lambda *_a, **_k: {"error": "that tab was closed"}
        self.assertEqual(tc.api(self.mgr, "POST", [self.chat.id, "wake"], {})[0], 404)

    def test_a_tab_woken_in_tabit_a_moment_ago_holds_the_line(self):
        status, waking = ["unknown"], [True]

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                info = {"title": "x", "status": status[0], "transcript": self.path, "cli": "claude", "screen": self.BOX}
                return dict(info, waking=True) if waking[0] else info
            self.typed.append(text)
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        self.mgr.tab_ops = lambda *a, **k: self.fail("it is awake already")
        self.assertEqual(self.chat.mirror_send("hi")[1].get("held"), True)
        self.assertEqual(self.typed, [])
        status[0], waking[0] = "idle", False
        self.chat._send_held()
        self.assertEqual(self.typed, ["hi"])

    def test_a_woken_tab_that_starts_working_takes_the_line(self):
        # busy at once (a turn it resumed): the line goes in queued, no 2-minute wait
        status = ["unknown"]

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                return {"title": "x", "status": status[0], "transcript": self.path, "cli": "claude", "screen": self.BOX}
            self.typed.append((text, queue))
            return 200, {"ok": True}
        self.mgr.tab_hook = hook
        self.chat.held, self.chat._waking = [("a", "hi")], time.time()
        status[0] = "working"
        self.chat._send_held()
        self.assertEqual((self.typed, self.chat._waking), ([("hi", True)], 0))

    def test_a_held_line_the_tab_refuses_waits_again(self):
        answers = [(200, {"ok": True}), (409, {"error": "busy"})]

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                return {"title": "x", "status": "idle", "transcript": self.path, "cli": "claude", "screen": self.BOX}
            self.typed.append(text)
            return answers.pop(0) if answers else (200, {"ok": True})
        self.mgr.tab_hook = hook
        self.chat.held = [("a", "one"), ("b", "two"), ("c", "three")]
        self.chat._send_held()
        self.assertEqual(self.typed, ["one", "two"])
        self.assertEqual([t for _k, t in self.chat.held], ["two", "three"])     # in order, nothing lost
        self.chat._send_held()
        self.assertEqual(self.typed, ["one", "two", "two", "three"])
        self.assertEqual(self.chat.held, [])

    def test_a_waiting_line_is_taken_back(self):
        self.chat.mirror_send("oops")
        key = self.chat.view()["queued"][0]["key"]
        self.assertEqual(self.chat.unqueue(key), (200, {"ok": True, "text": "oops"}))
        self.screen = self.BOX
        self.chat.mirror_poll()
        self.assertEqual(self.typed, [])

    def test_with_no_screen_open_it_goes_at_once(self):
        self.screen = self.BOX
        self.chat.mirror_send("hi")
        self.assertEqual(self.typed, ["hi"])


class PastedTest(unittest.TestCase):
    """Claude Code saves a paste wrapped in <pasted_content> tags; the chat
    shows the paste without them."""

    def user(self, text):
        return {"type": "user", "message": {"role": "user", "content": text}}

    def test_the_wrapper_goes(self):
        [ev] = tc.transcript_events(self.user(
            '\n\n<pasted_content id="6750">\ncloud team asks:\nHi FW team\n</pasted_content id="6750">\n'))
        self.assertEqual(ev["text"], "cloud team asks:\nHi FW team")

    def test_typed_text_around_it_stays(self):
        [ev] = tc.transcript_events(self.user(
            'look\n\n\n<pasted_content id="54c4">\na\nb\n</pasted_content id="54c4">\n\n\ntest'))
        self.assertEqual(ev["text"], "look\n\n\na\nb\n\n\ntest")

    def test_a_reply_or_a_tab_message_inside_a_paste_reads_as_one(self):
        [ev] = tc.transcript_events(self.user(
            '<pasted_content id="ab12">\n[In reply to Ann: "hi"]\nyes\n</pasted_content id="ab12">'))
        self.assertEqual((ev["text"], ev["reply"]), ("yes", {"who": "Ann", "snip": "hi"}))

    def test_a_tag_that_is_only_written_stays(self):
        # the user writing about the tag is not a paste
        [ev] = tc.transcript_events(self.user('why is <pasted_content id="6750"> there'))
        self.assertEqual(ev["text"], 'why is <pasted_content id="6750"> there')
        bad = '<pasted_content id="aa11">\nx\n</pasted_content id="bb22">'
        [ev] = tc.transcript_events(self.user(bad))
        self.assertEqual(ev["text"], bad)

    def test_a_saved_message_loses_it_on_load(self):
        with tempfile.TemporaryDirectory() as d:
            log = tc._Log()
            log.dir, log.events, log.seq = d, [], 0
            with open(os.path.join(d, "events.jsonl"), "w") as f:
                f.write(json.dumps({"seq": 1, "t": "user",
                                    "text": '<pasted_content id="ab12">\nhi\n</pasted_content id="ab12">'}) + "\n")
                f.write(json.dumps({"seq": 2, "t": "text",
                                    "text": 'see <pasted_content id="ab12">\nx\n</pasted_content id="ab12">'}) + "\n")
            log._load_events()
            self.assertEqual([e["text"] for e in log.events],
                             ["hi", 'see <pasted_content id="ab12">\nx\n</pasted_content id="ab12">'])


BORDER = "\x1b[38;5;244m" + "─" * 40
BELOW = "\x1b[39m  \x1b[38;5;105m◆\x1b[38;5;246m Opus 5.5\x1b[39m"


def pane(*box):
    """A Claude screen as tmux -e gives it: talk, then the box between two borders."""
    return "\n".join(["\x1b[39m● Done.", "", BORDER, *box, BORDER, BELOW, ""])


class ScreenSuggestionTest(unittest.TestCase):
    """Claude's guess at the next message: faint text in the box after a reply.
    The samples are lines tmux gave for real tabs."""

    def test_a_faint_guess(self):
        self.assertEqual(tc.screen_suggestion(pane(
            "\x1b[39m❯\xa0\x1b[2m可以commit\x1b[0m\x1b[39m\x1b[49m")), "可以commit")

    def test_words_with_plain_spaces_between(self):
        # Claude writes each word faint and the spaces between them plain
        self.assertEqual(tc.screen_suggestion(pane(
            "\x1b[39m❯\xa0\x1b[2m給我\x1b[0m\x1b[39m\x1b[49m \x1b[2mDoctor's\x1b[0m\x1b[39m\x1b[49m"
            " \x1b[2mBest\x1b[0m\x1b[39m\x1b[49m \x1b[2m的連結\x1b[0m\x1b[39m\x1b[49m")),
            "給我 Doctor's Best 的連結")

    def test_typed_text_is_no_guess(self):
        self.assertEqual(tc.screen_suggestion(pane("\x1b[39m❯\xa0fix the bug")), "")
        self.assertEqual(tc.screen_suggestion(pane(
            "\x1b[39m❯\xa0fix \x1b[2mthe bug\x1b[0m")), "")

    def test_an_empty_box(self):
        self.assertEqual(tc.screen_suggestion(pane("\x1b[39m❯\xa0")), "")

    def test_the_hint_of_a_new_session_is_no_guess(self):
        self.assertEqual(tc.screen_suggestion(pane(
            '\x1b[39m❯\xa0\x1b[2mTry "fix lint errors"\x1b[0m')), "")

    def test_a_colour_is_not_read_as_faint(self):
        # 38;2;r;g;b holds a 2: a colour, not the faint attribute
        self.assertEqual(tc.screen_suggestion(pane(
            "\x1b[39m❯\xa0\x1b[38;2;200;200;200mtyped\x1b[39m")), "")

    def test_claudes_cursor_on_the_first_letter(self):
        self.assertEqual(tc.screen_suggestion(pane(
            "\x1b[39m❯\xa0\x1b[7mr\x1b[27m\x1b[2mun the tests\x1b[0m")), "run the tests")

    def test_a_long_guess_goes_on_in_the_next_line(self):
        self.assertEqual(tc.screen_suggestion(pane(
            "\x1b[39m❯\xa0\x1b[2mcommit the fix and\x1b[0m",
            "  \x1b[2mpush it\x1b[0m")), "commit the fix and push it")

    def test_an_old_message_above_is_not_the_box(self):
        # the talk shows what was sent with ❯ too, but not under a border
        screen = "\n".join(["\x1b[39m❯\xa0\x1b[2mold\x1b[0m", "", BORDER,
                            "\x1b[39m❯\xa0", BORDER, BELOW])
        self.assertEqual(tc.screen_suggestion(screen), "")

    def test_no_box(self):
        for s in (None, "", "$ ls\nfoo\n"):
            self.assertEqual(tc.screen_suggestion(s), "")


class SuggestTest(Base):
    """A tab's chat passes the guess on while a page shows the chat."""

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        tc.MIRROR_EVERY = 3600
        self.status = "ready"
        self.cli = "claude"
        self.looked = []
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: {
            "title": "MOT", "status": self.status, "transcript": "", "cli": self.cli}

        def screen(tab):
            self.looked.append(tab)
            return pane("\x1b[39m❯\xa0\x1b[2mcommit it\x1b[0m")
        self.mgr.screen_hook = screen
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "x", "cli": self.cli}})
        self.assertEqual(code, 200, out)
        self.chat = self.mgr.get(out["chat"]["id"])

    def test_shown_while_a_page_watches(self):
        self.chat.watchers = 1
        self.chat.mirror_poll()
        self.assertEqual(self.chat.view()["suggest"], "commit it")

    def test_no_look_without_a_page(self):
        self.chat.mirror_poll()
        self.assertEqual(self.looked, [])
        self.assertEqual(self.chat.view()["suggest"], "")

    def test_gone_while_the_tab_works(self):
        self.chat.watchers = 1
        self.chat.mirror_poll()
        ver = self.chat.live_ver
        self.status = "working"
        self.looked.clear()
        self.chat.mirror_poll()
        self.assertEqual(self.chat.view()["suggest"], "")
        self.assertEqual(self.looked, [])
        self.assertGreater(self.chat.live_ver, ver)      # pushed to the page

    def test_the_stream_counts_its_page(self):
        stop, kick = threading.Event(), threading.Event()
        seen = []

        def write(b):
            seen.append(self.chat.watchers)
            stop.set()
        tc.stream(self.chat, 0, write, stop, kick)
        self.assertEqual(seen, [1])
        self.assertEqual(self.chat.watchers, 0)



PLAN = """<!-- rules -->
- [ ] Buy milk
- [ ] Dentist 2026-11-27 10:00
a note the manager wrote
- [x] Pay the power bill 2026-11-25
- [ ] Call mum 2026-11-28
"""


class PlannerParseTest(unittest.TestCase):
    def test_items_dates_and_other_lines(self):
        items = tc.planner_parse(PLAN)
        self.assertEqual([(x["i"], x["done"], x["text"], x["date"], x["time"]) for x in items], [
            (1, False, "Buy milk", "", ""),
            (2, False, "Dentist", "2026-11-27", "10:00"),
            (4, True, "Pay the power bill", "2026-11-25", ""),
            (5, False, "Call mum", "2026-11-28", "")])
        self.assertEqual(items[1]["line"], "- [ ] Dentist 2026-11-27 10:00")

    def test_a_time_in_the_text_is_text(self):
        self.assertEqual(tc.planner_parse("- [X] Meet at 10:00\n")[0]["text"], "Meet at 10:00")

    def test_add_to_an_empty_file_writes_the_rules_first(self):
        out = tc.planner_apply("", "add", {"text": "  Buy\n bread ", "date": "2026-12-01", "time": "9:30"})
        self.assertTrue(out.startswith(tc.PLANNER_HEAD))
        self.assertTrue(out.endswith("- [ ] Buy bread 2026-12-01 9:30\n"))
        self.assertEqual(tc.planner_parse(out)[-1]["time"], "9:30")

    def test_toggle_edit_delete_touch_one_line(self):
        it = tc.planner_parse(PLAN)[1]
        ref = {"i": it["i"], "block": it["block"]}
        out = tc.planner_apply(PLAN, "toggle", ref, today="2026-11-26")
        self.assertEqual(out.splitlines()[2], "- [x] Dentist 2026-11-27 10:00 ✓2026-11-26")
        self.assertEqual(out.splitlines()[3], "a note the manager wrote")
        out = tc.planner_apply(PLAN, "edit", dict(ref, text="Dentist (Dr. Lin)", date="2026-11-29"))
        self.assertEqual(out.splitlines()[2], "- [ ] Dentist (Dr. Lin) 2026-11-29")
        out = tc.planner_apply(PLAN, "delete", ref)
        self.assertNotIn("Dentist", out)
        self.assertEqual(len(out.splitlines()), len(PLAN.splitlines()) - 1)

    def test_done_date_and_on_hold(self):
        text = PLAN + "## Old heading\n- [ ] Ship it\n- [-] VBR test 2026-11-20\n\n- [x] Old one ✓2026-11-01\n"
        items = {x["text"]: x for x in tc.planner_parse(text)}
        self.assertEqual((items["VBR test"]["state"], items["VBR test"]["date"]), ("paused", "2026-11-20"))
        self.assertEqual((items["Old one"]["state"], items["Old one"]["donedate"]), ("done", "2026-11-01"))
        self.assertEqual(items["Pay the power bill"]["donedate"], "")       # done before the ✓ format
        # a tick on an item on hold makes it done; a tick on a done one opens it and drops the day
        hold = items["VBR test"]
        out = tc.planner_apply(text, "toggle", {"i": hold["i"], "block": hold["block"]}, today="2026-11-26")
        self.assertIn("- [x] VBR test 2026-11-20 ✓2026-11-26", out)
        old = items["Old one"]
        out = tc.planner_apply(text, "toggle", {"i": old["i"], "block": old["block"]})
        self.assertIn("- [ ] Old one\n", out)
        # edit sets or clears on hold, and keeps a done item's day
        ship = items["Ship it"]
        out = tc.planner_apply(text, "edit", {"i": ship["i"], "block": ship["block"], "text": "Ship it", "paused": True})
        self.assertIn("- [-] Ship it\n", out)
        out = tc.planner_apply(text, "edit", {"i": old["i"], "block": old["block"], "text": "Old", "paused": True})
        self.assertIn("- [x] Old ✓2026-11-01\n", out)
        # add goes after the last line that is not blank; a ## line is just another line
        out = tc.planner_apply(text + "\n\n", "add", {"text": "Last"}).splitlines()
        self.assertEqual(out[out.index("- [ ] Last") - 1], "- [x] Old one ✓2026-11-01")
        self.assertIn("## Old heading", out)

    def test_priority(self):
        text = ("- [ ] Plain\n"
                "- [ ] Hot\n  Priority: Urgent\n  Assigned: @a\n  Priority: low\n  words\n  > 2026-11-26 14:30 Ann: hi\n"
                "- [ ] Odd\n  Priority: high\n")
        plain, hot, odd = tc.planner_parse(text)
        self.assertEqual(plain["priority"], "medium")                     # none is medium
        self.assertEqual((hot["priority"], hot["desc"], hot["assigned"]), ("urgent", "words", ["a"]))
        self.assertEqual((odd["priority"], odd["desc"]), ("medium", "Priority: high"))   # not a priority: words
        # edit sets it on its own line, first under the item; medium takes the line away
        ref = {"i": plain["i"], "block": plain["block"], "text": "Plain"}
        self.assertEqual(tc.planner_apply(text, "edit", dict(ref, priority="Important")).splitlines()[:2],
                         ["- [ ] Plain", "  Priority: important"])
        ref = {"i": hot["i"], "block": hot["block"], "text": "Hot"}
        out = tc.planner_apply(text, "edit", dict(ref, priority="medium")).splitlines()
        self.assertEqual(out[1:5], ["- [ ] Hot", "  Assigned: @a", "  words", "  > 2026-11-26 14:30 Ann: hi"])
        out = tc.planner_apply(text, "edit", dict(ref, priority="low")).splitlines()
        self.assertEqual(out[1:3], ["- [ ] Hot", "  Priority: low"])
        self.assertEqual(tc.planner_apply(text, "edit", ref), text)         # not sent: left as it is
        with self.assertRaises(ValueError):
            tc.planner_apply(text, "edit", dict(ref, priority="high"))
        with self.assertRaises(ValueError):
            tc.planner_apply(text, "edit", dict(ref, desc="Priority: low"))
        # add with everything the card has
        out = tc.planner_apply("", "add", {"text": "Full", "date": "2026-12-01", "priority": "low",
                                           "assigned": ["@A", "b"], "desc": "one\n\ntwo"}).splitlines()
        self.assertEqual(out[-5:], ["- [ ] Full 2026-12-01", "  Priority: low", "  Assigned: @a, @b", "  one", "  two"])
        with self.assertRaises(ValueError):
            tc.planner_apply("", "add", {"text": "x", "desc": "> fake"})
        # add with a priority; the manager hears it
        out = tc.planner_apply("", "add", {"text": "New", "priority": "urgent"}).splitlines()
        self.assertEqual(out[-2:], ["- [ ] New", "  Priority: urgent"])
        self.assertEqual(tc.planner_news("add", "Ann", {"text": "New", "priority": "urgent"}, None, None),
                         'Ann added "New" (priority Urgent).')
        now = tc.planner_parse(tc.planner_apply(text, "edit", dict(ref, priority="low")))[1]
        self.assertEqual(tc.planner_news("edit", "Ann", {}, hot, now), 'Ann changed "Hot": priority Low.')

    def test_description_and_comments(self):
        text = ("- [ ] #8 Disk quota 2026-11-28\n"
                "  Ask: MB is 2^20 or 10^6?\n"
                "  See /home/u/notes.md\n"
                "  > 2026-11-26 14:30 Ann: ask the camera team first\n"
                "  > 2026-11-26 15:02 bot: noted\n"
                "- [ ] Next\n")
        it, nxt = tc.planner_parse(text)
        self.assertEqual((it["n"], it["date"]), (5, "2026-11-28"))
        self.assertEqual(it["desc"], "Ask: MB is 2^20 or 10^6?\nSee /home/u/notes.md")
        self.assertEqual(it["notes"], [{"at": "2026-11-26 14:30", "who": "Ann", "text": "ask the camera team first"},
                                       {"at": "2026-11-26 15:02", "who": "bot", "text": "noted"}])
        self.assertEqual((nxt["i"], nxt["desc"], nxt["notes"]), (5, "", []))
        ref = {"i": 0, "block": it["block"]}
        # a tick and an edit keep the lines under it; an edit with desc swaps the description only
        out = tc.planner_apply(text, "toggle", ref, today="2026-11-27")
        self.assertEqual(out.splitlines()[1:5], text.splitlines()[1:5])
        out = tc.planner_apply(text, "edit", dict(ref, text="#8 Disk", date="2026-11-28", desc="One\n\nTwo"))
        self.assertEqual(out.splitlines()[:5], ["- [ ] #8 Disk 2026-11-28", "  One", "  Two",
                                                "  > 2026-11-26 14:30 Ann: ask the camera team first",
                                                "  > 2026-11-26 15:02 bot: noted"])
        out = tc.planner_apply(text, "edit", dict(ref, text="#8 Disk"))
        self.assertEqual(out.splitlines()[1:5], text.splitlines()[1:5])
        # a comment goes last in the block; delete takes the whole block
        out = tc.planner_apply(text, "comment", dict(ref, text="done?", who="Ann"), now="2026-11-27 09:00")
        self.assertEqual(out.splitlines()[5:7], ["  > 2026-11-27 09:00 Ann: done?", "- [ ] Next"])
        self.assertEqual(tc.planner_apply(text, "delete", ref), "- [ ] Next\n")
        # a comment the manager added since: the page's block is stale
        with self.assertRaises(LookupError):
            tc.planner_apply(text.replace("- [ ] Next", "  > 2026-11-27 08:00 bot: hi\n- [ ] Next"), "toggle", ref)

    def test_assigned_tabs(self):
        text = ("- [ ] Port the fix\n"
                "  Agent：@old-style (a description line)\n"
                "  Assigned: @tab-one, @tab-two,@tab-one\n"
                "  > 2026-11-26 14:30 Ann: go\n"
                "- [ ] Next\n")
        it = tc.planner_parse(text)[0]
        self.assertEqual(it["assigned"], ["tab-one", "tab-two"])
        self.assertEqual(it["desc"], "Agent：@old-style (a description line)")
        self.assertEqual(len(it["notes"]), 1)
        ref = {"i": 0, "block": it["block"], "text": "Port the fix"}
        # a new list goes first under the item; the description and comments stay
        out = tc.planner_apply(text, "edit", dict(ref, assigned=["@tab-三", "tab-one"])).splitlines()
        self.assertEqual(out[:4], ["- [ ] Port the fix", "  Assigned: @tab-三, @tab-one",
                                   "  Agent：@old-style (a description line)", "  > 2026-11-26 14:30 Ann: go"])
        # an empty list takes the line away; leaving it out keeps it
        out = tc.planner_apply(text, "edit", dict(ref, assigned=[]))
        self.assertNotIn("Assigned", out)
        self.assertEqual(tc.planner_apply(text, "edit", ref), text)
        out = tc.planner_apply(text, "edit", dict(ref, desc="New words"))
        self.assertIn("  Assigned: @tab-one, @tab-two,@tab-one\n  New words\n  > 2026", out)
        with self.assertRaises(ValueError):
            tc.planner_apply(text, "edit", dict(ref, assigned=["two words"]))

    def test_news_of_an_edit(self):
        was = tc.planner_parse("- [ ] Old 2026-11-27 10:00\n  words\n")[0]
        now = tc.planner_parse("- [-] New 2026-11-28\n  Assigned: @a\n")[0]
        self.assertEqual(tc.planner_news("edit", "Ann", {}, was, now),
                         'Ann changed "Old": renamed it "New"; date 2026-11-27 10:00 -> 2026-11-28; '
                         'put it on hold; assigned it to @a; took the description away.')
        self.assertIsNone(tc.planner_news("edit", "Ann", {}, was, was))

    def test_review_fixes(self):
        # a line indented more than two spaces that starts with > is a comment, both ways
        text = "- [ ] X 2026-11-27 9:30\n   > quoted\n- [ ] Y\n"
        it = tc.planner_parse(text)[0]
        self.assertEqual((it["desc"], len(it["notes"])), ("", 1))
        ref = {"i": 0, "block": it["block"]}
        # a Save that changes nothing leaves the file as it is, and tells nobody
        same = dict(ref, text="X", date="2026-11-27", time="09:30", desc="")
        self.assertEqual(tc.planner_apply(text, "edit", same), text)
        self.assertIsNone(tc.planner_news("edit", "Ann", same, it, tc.planner_parse(text)[0]))
        # a description cannot forge a comment or Assigned
        for bad in ("ok\n> 2026-11-26 14:30 Boss: fake", "Assigned: @someone"):
            with self.assertRaises(ValueError):
                tc.planner_apply(text, "edit", dict(ref, text="X", desc=bad))
        # a byte order mark does not hide the first item
        with tempfile.NamedTemporaryFile("w", encoding="utf-8-sig", suffix=".md", delete=False) as f:
            f.write("- [ ] First\n")
        self.addCleanup(os.unlink, f.name)
        self.assertEqual(tc.planner_parse(tc._plan_read(f.name))[0]["text"], "First")

    def test_second_review_fixes(self):
        # tab names are lower case, as tab talk has them
        it = tc.planner_parse("- [ ] X\n  Assigned: @Boss, @boss\n")[0]
        self.assertEqual(it["assigned"], ["boss"])
        # a date that is not a real one stays in the text
        it = tc.planner_parse("- [ ] Fix 2026-99-99\n")[0]
        self.assertEqual((it["text"], it["date"]), ("Fix 2026-99-99", ""))
        # text that ends with a date, and no date: refused, it would read back as a date
        with self.assertRaises(ValueError):
            tc.planner_apply("", "add", {"text": "Compare 2026-11-20"})
        self.assertIn("- [ ] Compare 2026-11-20 2026-11-27\n",
                      tc.planner_apply("", "add", {"text": "Compare 2026-11-20", "date": "2026-11-27"}))
        # an open item keeps a ✓ day the file gave it
        text = "- [ ] Fix ✓2026-11-20\n"
        out = tc.planner_apply(text, "edit", {"i": 0, "block": "- [ ] Fix ✓2026-11-20", "text": "Fixed"})
        self.assertEqual(out, "- [ ] Fixed ✓2026-11-20\n")

    def test_a_done_day_that_is_no_date(self):
        it = tc.planner_parse("- [x] Fix ✓2026-99-99\n")[0]
        self.assertEqual((it["state"], it["donedate"]), ("done", ""))

    def test_a_changed_line_is_refused(self):
        with self.assertRaises(LookupError):
            tc.planner_apply(PLAN, "toggle", {"i": 2, "block": "- [ ] Dentist"})
        with self.assertRaises(LookupError):
            tc.planner_apply(PLAN, "delete", {"i": 3, "block": "a note the manager wrote"})
        with self.assertRaises(LookupError):
            tc.planner_apply(PLAN, "delete", {"i": 99, "block": ""})

    def test_bad_input_is_refused(self):
        for body in ({"text": ""}, {"text": "x", "date": "2026-13-01"}, {"text": "x", "time": "10:00"},
                     {"text": "x", "date": "2026-11-27", "time": "25:00"}, {"text": "x" * 501}):
            with self.assertRaises(ValueError, msg=body):
                tc.planner_apply(PLAN, "add", body)


class PlannerApiTest(Base):
    def setUp(self):
        super().setUp()
        self.file = os.path.join(self.dir, "planner.md")
        self.conf = os.path.join(self.dir, "planner.json")
        for name, value in (("PLANNER_FILE", self.file), ("PLANNER_CONF", self.conf)):
            p = mock.patch.object(tc, name, value)
            p.start()
            self.addCleanup(p.stop)

    def test_add_then_look(self):
        code, out = tc.planner_api(self.mgr, "GET", [], {})
        self.assertEqual((code, out["items"], out["manager"], out["done_days"]), (200, [], None, 14))
        code, out = tc.planner_api(self.mgr, "POST", ["add"], {"text": "Buy milk"})
        self.assertEqual(code, 200, out)
        self.assertEqual([x["text"] for x in out["items"]], ["Buy milk"])
        with open(self.file) as f:
            self.assertIn("- [ ] Buy milk", f.read())

    def test_start_makes_the_planner_chat_once(self):
        asked = []

        def new_tab_chat(body):
            asked.append(body)
            return 200, {"chat": {"id": self.new(title=body["title"]).id}}
        sent = []
        with mock.patch.object(self.mgr, "new_tab_chat", new_tab_chat), \
                mock.patch.object(tc, "api", lambda mgr, m, parts, body: (sent.append(parts[0]), (200, {}))[1]):
            out = tc.planner_api(self.mgr, "POST", ["start"], {})[1]
            again = tc.planner_api(self.mgr, "POST", ["start"], {})[1]
        self.assertEqual([(b["kind"], b["cli"], b["title"]) for b in asked], [("tab", "claude", "Planner")])
        self.assertEqual(asked[0]["cwd"], os.path.join(self.dir, "planner-chat"))     # its own folder, not home
        self.assertTrue(os.path.isdir(asked[0]["cwd"]))
        self.assertEqual((out["manager"]["title"], again["manager"]["id"]), ("Planner", out["manager"]["id"]))
        self.assertEqual(sent, [out["manager"]["id"]])                     # the note went once
        self.assertTrue(self.mgr.get(out["manager"]["id"])._waking)          # and waits until its Claude is up

    def test_a_closed_planner_chat_comes_back_when_told_something(self):
        with open(self.file, "w") as f:
            f.write("- [ ] Item\n")
        with open(self.conf, "w") as f:
            json.dump({"manager": "closed-tab", "intro": "closed-tab"}, f)
        new = []
        sent = []

        def new_tab_chat(body):
            new.append(self.new(title=body["title"]).id)
            return 200, {"chat": {"id": new[-1]}}
        with mock.patch.object(self.mgr, "new_tab_chat", new_tab_chat), \
                mock.patch.object(tc, "api", lambda mgr, m, parts, body: (sent.append(parts[0]), (200, {}))[1]):
            out = tc.planner_api(self.mgr, "POST", ["comment"], {"i": 0, "block": "- [ ] Item", "text": "ping"})[1]
        self.assertEqual(len(new), 1)
        self.assertEqual(out["manager"]["id"], new[0])
        self.assertEqual(sent, [new[0], new[0]])           # its note, then the comment news
        self.assertIn("Planner", out["told"])

    def test_a_planner_chat_that_cannot_start_again_says_so(self):
        with open(self.file, "w") as f:
            f.write("- [ ] Item\n")
        with open(self.conf, "w") as f:
            json.dump({"manager": "closed-tab"}, f)
        with mock.patch.object(self.mgr, "new_tab_chat", lambda body: (503, {"error": "tabit busy"})):
            code, out = tc.planner_api(self.mgr, "POST", ["comment"], {"i": 0, "block": "- [ ] Item", "text": "ping"})
        self.assertEqual(code, 200)                              # the comment is saved all the same
        self.assertIn("could not start again: tabit busy", out["error"])

    def test_a_stale_page_gets_409_and_the_file_stays(self):
        with open(self.file, "w") as f:
            f.write(PLAN)
        code, out = tc.planner_api(self.mgr, "POST", ["toggle"], {"i": 2, "block": "- [ ] old"})
        self.assertEqual(code, 409)
        with open(self.file) as f:
            self.assertEqual(f.read(), PLAN)
        self.assertEqual(tc.planner_api(self.mgr, "POST", ["add"], {"text": ""})[0], 400)
        self.assertEqual(tc.planner_api(self.mgr, "POST", ["nope"], {"i": 1, "block": "- [ ] Buy milk"})[0], 404)

    def test_picking_a_manager_saves_it_and_tells_the_chat(self):
        chat = self.new(title="Planner")
        sent = []
        real = tc.api

        def fake(mgr, method, parts, body):
            if parts[1:] == ["send"]:
                sent.append((parts[0], body["text"]))
                return 200, {}
            return real(mgr, method, parts, body)
        with mock.patch.object(tc, "api", fake):
            code, out = tc.planner_api(self.mgr, "POST", ["settings"], {"chat": chat.id})
            self.assertEqual(code, 200, out)
            # the days alone: the same manager is not told again
            self.assertEqual(tc.planner_api(self.mgr, "POST", ["settings"], {"done_days": 7})[1]["done_days"], 7)
        self.assertEqual(len(sent), 1)
        self.assertTrue(out["sent"])
        self.assertEqual({k: out["manager"][k] for k in ("id", "title", "gone", "state", "asks")},
                         {"id": chat.id, "title": "Planner", "gone": False, "state": chat.state, "asks": 0})
        self.assertEqual(sent[0][0], chat.id)
        self.assertIn(self.file, sent[0][1])
        self.assertEqual(tc.planner_api(self.mgr, "GET", [], {})[1]["manager"]["id"], chat.id)
        # the chat list names the manager, so the page keeps it in the Planner
        with mock.patch.object(tc.shutil, "which", lambda c: None):
            self.assertEqual(tc.api(self.mgr, "GET", [], None)[1]["planner"], chat.id)
        self.assertEqual(tc.planner_api(self.mgr, "GET", [], {})[1]["done_days"], 7)
        # structural UI edits save silently without waking the manager; comments notify manager + assigned
        self.assertEqual(tc.planner_api(self.mgr, "POST", ["settings"], {"name": "Ann"})[1]["name"], "Ann")
        worker = self.new(title="Worker")
        api = lambda op, body: tc.planner_api(self.mgr, "POST", [op], body)[1]
        first = lambda: tc.planner_api(self.mgr, "GET", [], {})[1]["items"][0]
        ref = lambda: {"i": first()["i"], "block": first()["block"]}
        with mock.patch.object(tc, "api", fake), \
                mock.patch.object(self.mgr, "tab_names", lambda: {"worker": worker, "boss": chat}):
            del sent[:]
            out = api("add", {"text": "Item", "date": "2026-12-01", "who": "x"})
            self.assertNotIn("told", out)
            out = api("edit", dict(ref(), text="Item", date="2026-12-01", assigned=["worker", "boss"]))
            self.assertNotIn("told", out)
            out = api("edit", dict(ref(), text="Item", date="2026-12-01"))       # nothing changed
            self.assertNotIn("told", out)
            out = api("comment", dict(ref(), text="hi"))
            self.assertEqual(out["items"][0]["notes"][0]["who"], "Ann")
            self.assertEqual(sorted(out["told"]), ["Planner", "Worker"])        # the manager once, not twice
            out = api("toggle", ref())
            self.assertNotIn("told", out)
            out = api("delete", ref())
            self.assertNotIn("told", out)
        self.assertEqual([c for c, _ in sent], [chat.id, worker.id])
        self.assertEqual([w.split("\n")[0] for _, w in sent], [
            '[Planner] Ann commented on "Item": hi',
            '[Planner] Ann commented on "Item": hi',
        ])
        self.assertIn("Assigned: @worker, @boss", sent[0][1])
        self.assertIn("No need to read the full planner file", sent[0][1])
        self.assertIn("assigned to you", sent[1][1])
        # the intro goes again only while it has not got through
        with mock.patch.object(tc, "api", fake):
            del sent[:]
            tc.planner_api(self.mgr, "POST", ["settings"], {"done_days": 7})
            self.assertEqual(sent, [])
            with open(self.conf, "w") as f:        # a file from before "intro": its manager was told
                json.dump({"manager": chat.id}, f)
            tc.planner_api(self.mgr, "POST", ["settings"], {"done_days": 5})
            self.assertEqual(sent, [])
        # the Planner's chat cannot be deleted
        code, out = tc.api(self.mgr, "POST", [chat.id, "delete"], {})
        self.assertEqual((code, out["error"]), (400, "the Planner's chat cannot be deleted"))
        self.assertEqual(tc.planner_api(self.mgr, "POST", ["settings"], {"chat": "nosuch"})[0], 404)
        self.assertEqual(tc.planner_api(self.mgr, "POST", ["settings"], {"done_days": 0})[0], 400)
        code, out = tc.planner_api(self.mgr, "POST", ["settings"], {"chat": ""})
        self.assertEqual((code, out["manager"], out["done_days"]), (200, None, 5))


if __name__ == "__main__":
    unittest.main()


class HandoffTextTest(unittest.TestCase):
    """What a chat hands to the AI that takes over its tab."""

    def ev(self, seq, t, text, **kw):
        return dict({"seq": seq, "t": t, "text": text}, **kw)

    def test_the_last_messages_within_the_budget_and_the_first_one(self):
        events = [self.ev(1, "user", "the goal: fix the build")]
        events += [self.ev(i, "text" if i % 2 else "user", "m%d " % i + "x" * 2000) for i in range(2, 40)]
        events.append(self.ev(40, "tool", "", name="Bash"))           # tool calls are left out
        events.append(self.ev(41, "user", "and now? " + "y" * 2800))  # mine, last: kept whole
        text = tc.handoff_text(events, "claude", "grok")
        self.assertTrue(text.startswith(tc.HANDOFF_HEAD + " Claude → Grok."))
        self.assertIn("## My first message\nthe goal: fix the build", text)
        self.assertIn("and now? " + "y" * 2800, text)
        self.assertIn("older ones left out", text)
        self.assertNotIn("m2 ", text)
        self.assertLess(len(text), tc.HANDOFF_CHARS + 3000)
        self.assertLessEqual(len(text), 20000)                        # what tabit types at once
        self.assertTrue(text.endswith("Use this context to answer the message below."))

    def test_who_said_it_follows_the_switches(self):
        events = [self.ev(1, "user", "hi"), self.ev(2, "text", "hello from claude"),
                  self.ev(3, "notice", "Claude → Grok", switch=["claude", "grok"]),
                  self.ev(4, "user", tc.HANDOFF_HEAD + " Claude → Grok. old handoff"),
                  self.ev(5, "text", "hello from grok"),
                  self.ev(6, "user", tc.HANDOFF_HEAD + " Grok → Claude. old" + tc.HANDOFF_SEP + "real follow-up")]
        text = tc.handoff_text(events, "claude", "agy")
        self.assertIn("**Claude:** hello from claude", text)
        self.assertIn("**Grok:** hello from grok", text)
        self.assertIn("**Me:** hi", text)
        self.assertIn("**Me:** real follow-up", text)
        self.assertNotIn("old handoff", text)

    def test_back_to_an_earlier_ai_only_what_it_missed(self):
        events = [self.ev(1, "user", "first"), self.ev(2, "text", "claude says"),
                  self.ev(3, "user", "to grok"), self.ev(4, "text", "grok says")]
        text = tc.handoff_text(events, "grok", "claude", since=2, resumed=True)
        self.assertIn("You are back in this conversation", text)
        self.assertNotIn("claude says", text)
        self.assertNotIn("My first message", text)
        self.assertIn("to grok", text)
        self.assertIsNone(tc.handoff_text(events, "grok", "claude", since=4, resumed=True))
        self.assertIsNone(tc.handoff_text([], "claude", "grok"))


class SwitchAITest(Base):
    """A chat whose tab runs another AI: the chat hands it the recent messages
    and goes on showing it."""

    def setUp(self):
        super().setUp()
        self.addCleanup(setattr, tc, "MIRROR_EVERY", tc.MIRROR_EVERY)
        tc.MIRROR_EVERY = 3600
        fx = os.path.join(os.path.dirname(__file__), "fixtures", "chat")
        self.paths = {"claude": os.path.join(self.dir, "c.jsonl"), "agy": os.path.join(self.dir, "a.jsonl")}
        shutil.copy(os.path.join(fx, "tab_transcript.jsonl"), self.paths["claude"])
        shutil.copy(os.path.join(fx, "agy_transcript.jsonl"), self.paths["agy"])
        self.cli, self.status, self.calls, self.ops, self.resumed = "claude", "idle", [], [], False

        self.screen = []

        def hook(tab, text=None, key=None, queue=False, screen=False):
            if text is None and key is None:
                return {"title": "MOT", "status": self.status, "cli": self.cli,
                        "transcript": self.paths[self.cli], "screen": self.screen}
            self.calls.append((text, key, queue))
            return 200, {"ok": True}

        def ops(op, target=None, body=None):
            self.ops.append((op, target, body))
            if op == "switch":
                self.cli = body["cli"]
                return 200, {"ok": True, "resumed": self.resumed}
            return 404, {"error": "no"}
        self.mgr.tab_hook, self.mgr.tab_ops = hook, ops

    def mirror(self):
        code, out = self.mgr.create({"tab": {"id": "t1", "title": "x"}})
        self.assertEqual(code, 200, out)
        chat = self.mgr.get(out["chat"]["id"])
        chat.mirror_poll()
        return chat

    def switch(self, chat, cli):
        return tc.api(self.mgr, "POST", [chat.id, "switch"], {"cli": cli})

    def test_the_new_ai_gets_the_handoff_once_it_is_up(self):
        chat = self.mirror()
        self.assertEqual(self.switch(chat, "agy"), (200, {"ok": True}))
        self.assertEqual(self.ops, [("switch", "t1", {"cli": "agy"})])
        self.assertEqual(chat.meta["tab"]["cli"], "agy")
        note = [e for e in chat.events if e["t"] == "notice" and e.get("switch")]
        self.assertEqual(note[-1]["switch"], ["claude", "agy"])
        # switching alone burns zero tokens; the handoff waits until the user sends a message
        self.assertEqual(chat.held, [])
        self.assertIsNotNone(chat._pending_handoff)
        self.assertTrue(chat._pending_handoff.startswith(tc.HANDOFF_HEAD + " Claude → Antigravity."))
        self.assertIn("fix the bug", chat._pending_handoff)
        self.status = "unknown"
        chat.mirror_poll()
        self.assertEqual(self.calls, [])
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "go on"})[0], 200)
        self.assertIsNone(chat._pending_handoff)
        self.assertEqual([q.get("held") for q in chat.queued()], [True])
        for status in ("unknown", "blocked"):     # not up yet; a trust question: it waits
            self.status = status
            chat.mirror_poll()
            self.assertEqual(self.calls, [])
        self.status = "ready"
        update = ["  Update available", "\u203a 1. Update now", "  2. Skip",
                  "  3. Skip until next version", "", "  enter continue \u00b7 esc skip"]
        self.assertEqual(tc.screen_prompt(update, "codex")["question"],
                         "Update available")              # Codex's update menu at start
        self.screen = AGY_TRUST_SCREEN
        chat.mirror_poll()
        self.assertEqual(self.calls, [])          # a menu on its screen: Enter would pick in it
        self.screen = []
        chat.mirror_poll()
        self.assertEqual(len(self.calls), 1)
        sent_text = self.calls[0][0]
        self.assertTrue(sent_text.startswith(tc.HANDOFF_HEAD + " Claude → Antigravity."))
        self.assertTrue(sent_text.endswith(tc.HANDOFF_SEP + "go on"))
        # a second message does not send the handoff again
        self.calls.clear()
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "next"})[0], 200)
        self.assertEqual(self.calls, [("next", None, True)])
        # the new AI's conversation shows, with no "new conversation" notice
        self.assertIn(("text", "Looking now."), [(e["t"], e.get("text")) for e in chat.events])
        self.assertFalse([e for e in chat.events if e.get("text") == "The tab started a new conversation."])

    def test_a_menu_the_tab_does_not_report_is_a_card_while_the_handoff_waits(self):
        chat = self.mirror()
        self.switch(chat, "agy")
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "proceed"})[0], 200)
        self.status, self.screen = "ready", AGY_PERMISSION_SCREEN   # agy says ready, a menu shows
        chat.mirror_poll()
        self.assertEqual(self.calls, [])
        [ev] = chat.view()["pending"]
        self.assertEqual(ev["questions"][0]["question"], "Run this command?")
        self.assertTrue(chat.answer(ev["rid"], False))            # Skip: its No
        self.assertEqual(self.calls, [(None, "4", False)])
        self.calls.clear()
        self.screen = []                                           # the menu closed
        chat.mirror_poll()
        self.assertEqual(chat.view()["pending"], [])
        self.assertEqual(len(self.calls), 1)                       # the handoff + prompt went in
        self.assertTrue(self.calls[0][0].startswith(tc.HANDOFF_HEAD))
        self.assertTrue(self.calls[0][0].endswith(tc.HANDOFF_SEP + "proceed"))

    def test_back_to_the_first_ai_shows_only_what_is_new(self):
        chat = self.mirror()
        self.switch(chat, "agy")
        self.status = "ready"
        self.assertEqual(tc.api(self.mgr, "POST", [chat.id, "send"], {"text": "start"})[0], 200)
        chat.mirror_poll()
        before = [e.get("text") for e in chat.events if e["t"] == "user"].count("fix the bug")
        self.resumed = True
        code, _ = self.switch(chat, "claude")
        self.assertEqual(code, 200)
        self.assertEqual(len(chat.held), 1)
        text = chat.held[0][1]
        self.assertIn("You are back in this conversation", text)
        self.assertIn("Looking now.", text)          # what Antigravity said
        self.assertNotIn("fix the bug\n", text.split("## The last messages")[0])
        chat.mirror_poll()                 # back on its file, nothing new in it yet
        chat.mirror_poll()
        with open(self.paths["claude"], "a") as f:
            f.write(json.dumps({"type": "user", "isSidechain": False,
                                "message": {"role": "user", "content": "welcome back"}}) + "\n")
        chat.mirror_poll()
        users = [e.get("text") for e in chat.events if e["t"] == "user"]
        self.assertEqual(users.count("fix the bug"), before)     # the old lines are not shown twice
        self.assertEqual(users[-1], "welcome back")

    def test_pending_handoff_safety_and_reply_quote(self):
        chat = self.mirror()
        self.switch(chat, "agy")
        chat.mirror_poll()
        chat._waking = 0
        self.assertIsNotNone(chat._pending_handoff)
        # a relay from another tab must never steal or consume _pending_handoff
        self.assertEqual(chat.mirror_send("[from @beta]: hi")[0], 200)
        self.assertTrue(self.calls[-1][0].startswith("[from @beta]:"))
        self.assertIsNotNone(chat._pending_handoff)
        # a wake or send failure preserves _pending_handoff for the next try
        orig_ops, orig_hook = self.mgr.tab_ops, self.mgr.tab_hook
        self.mgr.tab_hook = lambda *a, **k: ({"status": "exited", "asleep": True} if not k else (503, {"error": "busy"}))
        self.mgr.tab_ops = lambda *_a, **_k: (503, {"error": "tabit busy"})
        self.assertEqual(chat.mirror_send("try wake")[0], 503)
        self.assertIsNotNone(chat._pending_handoff)
        self.mgr.tab_ops = orig_ops
        self.mgr.tab_hook = lambda tab, text=None, key=None, queue=False, screen=False: (
            {"status": "idle", "cli": "agy"} if text is None and key is None else (409, {"error": "blocked"})
        )
        self.assertEqual(chat.mirror_send("blocked")[0], 409)
        self.assertIsNotNone(chat._pending_handoff)
        self.mgr.tab_hook = orig_hook
        # a non-replay user event from the desktop terminal clears stale _pending_handoff
        with open(self.paths["agy"], "a") as f:
            f.write(json.dumps({"type": "USER_INPUT", "content": "<USER_REQUEST>\ntyped at desk\n</USER_REQUEST>"}) + "\n")
        chat.mirror_poll()
        self.assertIsNone(chat._pending_handoff)
        # _typed_event still parses REPLY_LINE inside a lazy handoff message
        combined = tc.HANDOFF_HEAD + " x" + tc.HANDOFF_SEP + '[In reply to Antigravity: "snip"]\nactual reply'
        parsed = tc._typed_event(combined)
        self.assertEqual(parsed["reply"], {"who": "Antigravity", "snip": "snip"})
        self.assertEqual(parsed["text"], tc.HANDOFF_HEAD + " x" + tc.HANDOFF_SEP + "actual reply")

    def test_a_switch_made_in_tabit_is_followed(self):
        chat = self.mirror()
        self.cli = "agy"
        chat.mirror_poll()
        self.assertEqual(chat.meta["tab"]["cli"], "agy")

    def test_when_it_will_not(self):
        chat = self.mirror()
        self.assertEqual(self.switch(chat, "claude")[0], 400)
        self.assertEqual(self.switch(chat, "vim")[0], 400)
        chat.held.append(("k", "waiting line"))
        self.assertEqual(self.switch(chat, "agy")[0], 409)
        self.assertEqual(self.ops, [])
        plain = self.new()
        self.assertEqual(self.switch(plain, "agy")[0], 400)

    def test_unanswered_last_message_sends_handoff_immediately(self):
        chat = self.mirror()
        with open(self.paths["claude"], "a") as f:
            f.write(json.dumps({"type": "user", "isSidechain": False,
                                "message": {"role": "user", "content": "rate limit hit, continue"}}) + "\n")
        chat.mirror_poll()
        self.assertEqual(self.switch(chat, "agy"), (200, {"ok": True}))
        self.assertIsNone(chat._pending_handoff)
        self.assertEqual(len(chat.held), 1)
        self.assertIn("rate limit hit, continue", chat.held[0][1])
        self.assertIn("My last message has no answer yet; please answer it now.", chat.held[0][1])
        self.status = "ready"
        chat.mirror_poll()
        self.assertEqual(len(self.calls), 1)
        self.assertIn("rate limit hit, continue", self.calls[0][0])
