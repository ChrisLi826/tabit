#!/usr/bin/env python3
"""AI tabs run on tmux socket -L tabit, so `tmux kill-server` on the user's
own server leaves them alone. ai-* sessions an older tabit started on the
default socket are still found, reattached, listed and closed there."""
import os
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT)

import gi
gi.require_version("Gtk", "3.0")
gi.require_version("Vte", "2.91")

import tabit  # noqa: E402

T = tabit.Tabit
INNER = ["/bin/sh", "-c", "cd /w || exit 1; exec claude"]


def wrap(inner=INNER, session="ai-claude-w-123456", scopes=False):
    with mock.patch.object(tabit, "_ai_scopes_on", return_value=scopes), \
            mock.patch.object(tabit, "USER_TMUX_CONF", "/nonexistent"):
        return T._ai_tmux_argv(inner, session)


class TestWrapperString(unittest.TestCase):

    def test_exact_plain_wrapper(self):
        # the Rust port builds this same string
        t = "=ai-claude-w-123456:"
        opts = "".join(
            f" tmux $S set-option -t {t} {k} {v} >/dev/null 2>&1;"
            for k, v in (("set-titles", "on"), ("set-titles-string", "'#{pane_title}'"),
                         ("status", "off"), ("prefix", "C-a")))
        self.assertEqual(wrap()[2], (
            f"tmux -L tabit has-session -t {t} 2>/dev/null"
            f" || ! tmux -L default has-session -t {t} 2>/dev/null"
            f" && S='-L tabit' || S='-L default' ;"
            f" tmux $S has-session -t {t} 2>/dev/null"
            f" || tmux $S new-session -d -s ai-claude-w-123456"
            f" 'cd /w || exit 1; exec claude' ;"
            f"{opts}"
            f" exec tmux $S attach-session -t {t}"))

    def test_every_tmux_call_names_its_socket(self):
        # a bare tmux follows $TMUX when it is set and would hide the old server
        for scopes in (False, True):
            with mock.patch.object(tabit, "USER_TMUX_CONF", os.path.abspath(__file__)):
                with mock.patch.object(tabit, "_ai_scopes_on", return_value=scopes):
                    cmd = T._ai_tmux_argv(INNER, "ai-x")[2]
            calls = re.findall(r"(?<![\w.-])tmux (\S+)", cmd)
            self.assertTrue(calls)
            self.assertEqual(set(calls) - {"-L", "$S"}, set(), cmd)

    def test_exact_scoped_wrapper(self):
        # the branch this machine runs (systemd-run is there)
        t = "=ai-a:"
        opts = "".join(
            f" tmux $S set-option -t {t} {k} {v} >/dev/null 2>&1;"
            for k, v in (("set-titles", "on"), ("set-titles-string", "'#{pane_title}'"),
                         ("status", "off"), ("prefix", "C-a")))
        run = "systemd-run --user --scope -q --collect --slice=app.slice -p Delegate=yes"
        self.assertEqual(wrap(["/bin/sh", "-c", "exec claude"], "ai-a", scopes=True)[2], (
            f"tmux -L tabit has-session -t {t} 2>/dev/null"
            f" || ! tmux -L default has-session -t {t} 2>/dev/null"
            f" && S='-L tabit' || S='-L default' ;"
            f" tmux $S has-session -t {t} 2>/dev/null || {{"
            f" set -- /bin/sh -c 'exec claude' ;"
            f" systemctl --user reset-failed tabit-ai-a.scope tabit-tmux-tabit.scope >/dev/null 2>&1 ;"
            f" systemctl --user is-active --quiet tabit-ai-a.scope"
            f' || set -- {run} --unit=tabit-ai-a.scope -- "$@" ;'
            f" tmux $S list-sessions >/dev/null 2>&1"
            f" || {run} --unit=tabit-tmux-tabit.scope --"
            f' tmux $S new-session -d -s ai-a "$@" ;'
            f" tmux $S has-session -t {t} 2>/dev/null"
            f' || tmux $S new-session -d -s ai-a "$@" ; }} ;'
            f"{opts}"
            f" exec tmux $S attach-session -t {t}"))

    def test_an_older_wrapper_still_unwraps(self):
        old = ["/bin/sh", "-c",
               "tmux has-session -t =ai-x: 2>/dev/null"
               " || tmux new-session -d -s ai-x 'exec claude' ;"
               " exec tmux attach-session -t =ai-x:"]
        inner, sess = T._ai_tmux_unwrap(old)
        self.assertEqual((inner, sess), (["/bin/sh", "-c", "exec claude"], "ai-x"))
        self.assertIn("tmux -L tabit has-session", wrap(inner, sess)[2])


def _fake_run(have):
    """subprocess.run stand-in: `have` maps a socket name to its sessions."""
    calls = []

    def run(argv, **_kw):
        calls.append(argv)
        sock = "default"
        args = argv[1:]
        if args[:1] == ["-L"]:
            sock, args = args[1], args[2:]
        names = have.get(sock)
        if args[0] == "has-session":
            name = args[2][1:-1]
            return subprocess.CompletedProcess(argv, 0 if name in (names or ()) else 1, "", "")
        if args[0] == "list-sessions":
            if names is None:
                return subprocess.CompletedProcess(argv, 1, "", "no server")
            out = "".join(f"{n}\t/p/{sock}\t0\n" for n in names)
            return subprocess.CompletedProcess(argv, 0, out, "")
        return subprocess.CompletedProcess(argv, 0, "", "")
    return run, calls


class TestSocketHelper(unittest.TestCase):

    def sock(self, name, have):
        run, calls = _fake_run(have)
        with mock.patch.object(tabit.subprocess, "run", run):
            return tabit._tmux_sock(name), calls

    def test_tabit_socket_first(self):
        got, _ = self.sock("ai-a", {"tabit": ["ai-a"], "default": ["ai-a"]})
        self.assertEqual(got, ["-L", "tabit"])

    def test_falls_back_to_the_old_server(self):
        got, _ = self.sock("ai-a", {"tabit": [], "default": ["ai-a"]})
        self.assertEqual(got, ["-L", "default"])

    def test_nowhere_means_tabit(self):
        got, _ = self.sock("ai-a", {})
        self.assertEqual(got, ["-L", "tabit"])

    def test_the_users_own_sessions_are_not_probed(self):
        for name in ("conn-sn1", "work", "", None):
            got, calls = self.sock(name, {"tabit": ["work"]})
            self.assertEqual((got, calls), ([], []))

    def test_kill_uses_it(self):
        run, calls = _fake_run({"default": ["ai-a"]})
        with mock.patch.object(tabit.subprocess, "run", run):
            tabit._tmux_kill_session("ai-a")
        self.assertEqual(calls[-1], ["tmux", "-L", "default", "kill-session", "-t", "=ai-a:"])


class TestListing(unittest.TestCase):

    HAVE = {"tabit": ["ai-new", "ai-both", "stray"],
            "default": ["ai-old", "ai-both", "work", "conn-sn1"]}

    def test_ai_sessions_from_both_sockets(self):
        run, _ = _fake_run(self.HAVE)
        with mock.patch.object(tabit.subprocess, "run", run):
            rows = T._ai_tmux_sessions()
        self.assertEqual([(r[0], r[2]) for r in rows],
                         [("ai-new", "/p/tabit"), ("ai-both", "/p/tabit"),
                          ("ai-old", "/p/default")])

    def test_plus_tmux_lists_ai_from_both_and_the_users_own(self):
        run, _ = _fake_run(self.HAVE)
        win = T.__new__(T)
        with mock.patch.object(tabit.subprocess, "run", run):
            rows = T._tmux_sessions(win)
        self.assertEqual([(r["name"], r["path"]) for r in rows],
                         [("ai-new", "/p/tabit"), ("ai-both", "/p/tabit"),
                          ("ai-old", "/p/default"), ("work", "/p/default"),
                          ("conn-sn1", "/p/default")])

    def test_one_server_down_still_lists_the_other(self):
        run, _ = _fake_run({"default": ["ai-old"]})
        with mock.patch.object(tabit.subprocess, "run", run):
            self.assertEqual([r[0] for r in T._ai_tmux_sessions()], ["ai-old"])


class TestRealServers(unittest.TestCase):
    """Real tmux, on two servers of the test's own: own socket names in a
    private TMUX_TMPDIR, standing for -L tabit and -L default."""

    def setUp(self):
        d = tempfile.TemporaryDirectory(prefix="tbt")
        self.addCleanup(d.cleanup)
        env = {k: v for k, v in os.environ.items() if k not in ("TMUX", "TMUX_PANE")}
        env["TMUX_TMPDIR"] = d.name
        p = mock.patch.dict(os.environ, env, clear=True)
        p.start()
        self.addCleanup(p.stop)
        self.new, self.old = f"tbtnew{os.getpid()}", f"tbtold{os.getpid()}"
        for name, sock in (("TMUX_AI_SOCKET", self.new), ("TMUX_OLD_SOCKET", self.old)):
            p = mock.patch.object(tabit, name, ("-L", sock))
            p.start()
            self.addCleanup(p.stop)
            self.addCleanup(subprocess.run, ["tmux", "-L", sock, "kill-server"],
                            capture_output=True)

    def start(self, sock, name):
        subprocess.run(["tmux", "-L", sock, "new-session", "-d", "-s", name, "sleep 60"],
                       check=True)

    def wrapper_socket(self, name):
        """Run the wrapper up to the attach; return what $S was."""
        script = wrap(["/bin/sh", "-c", "sleep 60"], name)[2]
        script = script.rsplit("exec tmux $S attach-session", 1)[0] + 'echo "$S"'
        return subprocess.run(["/bin/sh", "-c", script], capture_output=True,
                              text=True, timeout=10).stdout.strip()

    def has(self, sock, name):
        return subprocess.run(["tmux", "-L", sock, "has-session", "-t", f"={name}:"],
                              capture_output=True).returncode == 0

    def test_migration(self):
        self.start(self.old, "ai-old")
        self.assertEqual(tabit._tmux_sock("ai-old"), ["-L", self.old])
        # the wrapper reattaches there and starts no second copy
        self.assertEqual(self.wrapper_socket("ai-old"), "-L " + self.old)
        self.assertFalse(self.has(self.new, "ai-old"))
        # a new one goes on the tabit socket
        self.assertEqual(self.wrapper_socket("ai-new"), "-L " + self.new)
        self.assertTrue(self.has(self.new, "ai-new"))
        self.assertEqual(sorted(r[0] for r in T._ai_tmux_sessions()), ["ai-new", "ai-old"])
        tabit._tmux_kill_session("ai-old")
        self.assertFalse(self.has(self.old, "ai-old"))
        self.assertTrue(self.has(self.new, "ai-new"))


if __name__ == "__main__":
    unittest.main()
