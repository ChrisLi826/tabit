#!/usr/bin/env python3
"""Parity tests for compiled Rust helpers (tabit-tabs, grok_status_hook) and
direct-binary Grok hook command quoting in tabit.py.
"""
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
if ROOT not in sys.path:
    sys.path.insert(0, ROOT)

import gi
gi.require_version("Gtk", "3.0")
gi.require_version("Vte", "2.91")

import tabit  # noqa: E402


def _bin(name):
    p = os.path.join(ROOT, "rust", "target", "release", name)
    return p if os.path.isfile(p) and os.access(p, os.X_OK) else None


class TestRustHelpers(unittest.TestCase):
    def test_grok_hook_command_native_vs_python(self):
        self.assertEqual(
            tabit._grok_hook_command("/tmp/d", "/opt/grok_status_hook.py"),
            "python3 /opt/grok_status_hook.py /tmp/d || exit 0",
        )
        self.assertEqual(
            tabit._grok_hook_command("/tmp/d", "/opt/grok_status_hook"),
            "/opt/grok_status_hook /tmp/d || exit 0",
        )

    def test_native_grok_status_hook_end_to_end(self):
        exe = _bin("grok_status_hook")
        if exe is None:
            self.skipTest("rust release binaries not built")

        with tempfile.TemporaryDirectory() as tmp:
            tx = os.path.join(tmp, "s.jsonl")
            with open(tx, "w", encoding="utf-8") as f:
                f.write("0123456789")
            env = {
                k: v for k, v in os.environ.items()
                if k not in ("TMUX", "TMUX_PANE", "CLAUDECODE")
            }
            env["TABIT_AGENT"] = "k-native"

            def send(payload_str):
                return subprocess.run(
                    [exe, tmp],
                    input=payload_str,
                    text=True,
                    env=env,
                    capture_output=True,
                    timeout=5,
                )

            r = send(json.dumps({
                "hook_event_name": "UserPromptSubmit",
                "transcript_path": tx,
                "promptId": "p2",
            }))
            self.assertEqual(r.returncode, 0, r.stderr)
            with open(os.path.join(tmp, "k-native"), encoding="utf-8") as f:
                lines = f.read().split("\n")
            self.assertEqual((lines[0], lines[2], lines[4]), ("working", "10", "p2"))

            # Stale prompt_id Stop is ignored.
            r = send(json.dumps({
                "hookEventName": "stop",
                "prompt_id": "p1",
                "transcriptPath": tx,
            }))
            self.assertEqual(r.returncode, 0)
            with open(os.path.join(tmp, "k-native"), encoding="utf-8") as f:
                self.assertTrue(f.read().startswith("working\n"))

            # Running backgroundTasks marks background.
            r = send(json.dumps({
                "hook_event_name": "Stop",
                "promptId": "p2",
                "backgroundTasks": [{"status": "running"}],
            }))
            self.assertEqual(r.returncode, 0)
            with open(os.path.join(tmp, "k-native"), encoding="utf-8") as f:
                self.assertTrue(f.read().startswith("background\n"))

            # Corrupt JSON still exits 0.
            r = send("{corrupt json")
            self.assertEqual(r.returncode, 0)

    def test_native_tabit_tabs_unix_http(self):
        exe = _bin("tabit-tabs")
        if exe is None:
            self.skipTest("rust release binaries not built")

        with tempfile.TemporaryDirectory() as tmp:
            sock_path = os.path.join(tmp, "tabit.sock")
            srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            srv.bind(sock_path)
            srv.listen(4)
            seen = []

            def handle():
                for _ in range(3):
                    conn, _ = srv.accept()
                    data = b""
                    while b"\r\n\r\n" not in data:
                        chunk = conn.recv(4096)
                        if not chunk:
                            break
                        data += chunk
                    head, _, rest = data.partition(b"\r\n\r\n")
                    head_txt = head.decode("utf-8", "replace")
                    req_line = head_txt.splitlines()[0]
                    cl = 0
                    for ln in head_txt.splitlines()[1:]:
                        if ln.lower().startswith("content-length:"):
                            cl = int(ln.split(":", 1)[1].strip())
                    while len(rest) < cl:
                        rest += conn.recv(4096)
                    seen.append((req_line, rest[:cl].decode("utf-8", "replace")))
                    if req_line.startswith("GET /api/status "):
                        body = json.dumps({"tabs": [
                            {"id": "t1", "type": "ai", "ai_status": "idle",
                             "title": "claude", "sub": "~/repo"},
                            {"id": "t2", "type": "shell", "ai_status": "",
                             "title": "bash", "sub": "~"},
                        ]}).encode()
                    elif "/screen?" in req_line:
                        body = json.dumps({
                            "title": "claude",
                            "ai_status": "working",
                            "lines": ["line 1", "line 2"],
                        }).encode()
                    else:
                        body = json.dumps({"ok": True}).encode()
                    resp = (
                        f"HTTP/1.1 200 OK\r\nContent-Length: {len(body)}\r\n\r\n"
                    ).encode() + body
                    conn.sendall(resp)
                    conn.close()

            th = threading.Thread(target=handle, daemon=True)
            th.start()
            try:
                env = dict(os.environ, TABIT_SOCK=sock_path,
                           TABIT_OWNER="chris", TABIT_CHAT_ID="c1")
                r_list = subprocess.run(
                    [exe, "list"], env=env, capture_output=True, text=True,
                    check=True, timeout=5)
                self.assertEqual(r_list.stdout.strip(), "t1\tidle\tclaude\t~/repo")

                r_read = subprocess.run(
                    [exe, "read", "t1", "50"], env=env, capture_output=True,
                    text=True, check=True, timeout=5)
                self.assertIn("title: claude\nstatus: working\n\nline 1\nline 2",
                              r_read.stdout)

                r_send = subprocess.run(
                    [exe, "send", "t1", "hello", "world"], env=env,
                    capture_output=True, text=True, check=True, timeout=5)
                self.assertEqual(r_send.stdout.strip(), "sent")
                th.join(5)
            finally:
                srv.close()

            self.assertEqual(seen[0][0], "GET /api/status HTTP/1.1")
            self.assertEqual(seen[1][0], "GET /api/tabs/t1/screen?back=50 HTTP/1.1")
            self.assertEqual(seen[2][0], "POST /api/chats/c1/tabs/t1/send HTTP/1.1")
            self.assertEqual(json.loads(seen[2][1]), {"text": "hello world"})


if __name__ == "__main__":
    unittest.main()
