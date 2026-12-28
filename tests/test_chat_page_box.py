#!/usr/bin/env python3
"""The chat page tells Claude's message box from one of its own screens, also
under a conversation name so long that it fills the line above the box."""
import os
import re
import subprocess
import unittest

PAGE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "chat.html")


class TestBox(unittest.TestCase):
    def test_the_box_is_seen_under_any_name(self):
        with open(PAGE, encoding="utf-8") as f:
            src = f.read()
        fn = re.search(r"function dialogOpen\(.*?\n}\n", src, re.S).group(0)
        script = fn + r"""
const rule = "\u2500".repeat(40);
const open = (want, ...lines) => {
  if (dialogOpen(lines, "claude") !== want) { console.error(want, lines); process.exit(1); }
};
open(false, "reply", rule, "\u276f\u00a0", rule, "  Opus");
open(false, "reply", rule + " name \u2500", "\u276f\u00a0", rule, "  Opus");
open(false, "reply", "\u2500 a long name \u2026 \u2500", "\u276f\u00a0", rule, "  Opus");
open(true, "  Settings  Status  Usage", "  Esc to cancel");
open(true, "\u2500 Pick a model \u2500", "\u276f 1. Opus", "  2. Sonnet", "  Esc to cancel");
console.log("ok");
"""
        out = subprocess.run(["node", "-e", script], capture_output=True, text=True, check=False)
        self.assertEqual(out.returncode, 0, out.stderr or out.stdout)


if __name__ == "__main__":
    unittest.main()
