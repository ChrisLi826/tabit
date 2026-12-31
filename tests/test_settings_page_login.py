#!/usr/bin/env python3
"""Every login in the page's Settings can be logged in again: a login that
stopped working still counts as "logged in" for the AI's own status."""
import os
import re
import subprocess
import unittest

PAGE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "settings.js")


class TestAccountRow(unittest.TestCase):
    def test_each_row_has_a_login_button(self):
        with open(PAGE, encoding="utf-8") as f:
            src = f.read()
        fn = re.search(r"  const acctRow = .*?</div>`;\n", src, re.S).group(0)
        script = "const esc = (s) => String(s ?? ''), T = (s) => s, BIN = '<svg/>';\n" + fn + r"""
const not = (row, p) => { if (row.includes(p)) { console.error(p, "is in", row); process.exit(1); } };
const want = (row, ...parts) => {
  for (const p of parts) if (!row.includes(p)) { console.error(p, "is not in", row); process.exit(1); }
};
want(acctRow({ cli: "claude", name: "", loggedIn: false }), "not logged in", 'class="slogin"', ">Log in<", 'data-n=""');
want(acctRow({ cli: "codex", name: "work", loggedIn: true, email: "a@b", plan: "pro" }),
  "a@b \u00b7 pro", 'class="slogin"', ">Log in again<", 'data-c="codex"', 'data-n="work"');
const claude = (login) => acctRow({ cli: "claude", name: "", loggedIn: true, email: "a@b", plan: "pro", login });
want(claude("expired"), "a@b", "login expired", ">Log in again<");
want(claude("unknown"), "a@b", "not checked", ">Log in again<");
for (const p of ["expired", "not checked"]) not(claude("ok"), p);
// an extra login can be removed; the computer's own cannot
want(acctRow({ cli: "codex", name: "work", loggedIn: false }), 'class="sdel" data-c="codex" data-n="work"', 'aria-label="Remove account work"');
not(claude("ok"), "sdel");
"""
        out = subprocess.run(["node", "-e", script], capture_output=True, text=True, check=False)
        self.assertEqual(out.returncode, 0, out.stderr or out.stdout)

    def test_a_refusal_shows_under_its_account(self):
        """The end of the sheet is out of sight from the accounts: a refused
        removal looked as if nothing happened."""
        with open(PAGE, encoding="utf-8") as f:
            src = f.read()
        show = re.search(r"let refused = null;\n.*?\n}\n", src, re.S).group(0)
        run = re.search(r"  const run = async .*?\n  };\n", src, re.S).group(0)
        script = r"""
const T = (s) => s;
let end = "", under = [], scrolls = 0, draws = 0;
const settingsMsg = (t) => { end = t; };
const row = { after: (m) => under.push(m.textContent) };
const button = { dataset: { c: "claude", n: "work" }, closest: () => row };
const $ = () => ({ querySelectorAll: () => [button] });
const document = { createElement: () => ({ style: {}, setAttribute() {}, scrollIntoView() { scrolls++; } }) };
const drawSettings = () => { draws++; showRefused(); };
""" + show + run + r"""
const same = (a, b) => { if (JSON.stringify(a) !== JSON.stringify(b)) { console.error(a, "is not", b); process.exit(1); } };
const no = async () => { throw new Error("in use by api"); };
(async () => {
  await run(no, () => acctLine("claude", "work"));
  same([under, end, scrolls], [["in use by api"], "", 1]);
  drawSettings();                                  // drawn again: still there, no jump
  same([under.length, scrolls], [2, 1]);
  under = [];
  await run(async () => {}, () => acctLine("claude", "work"));
  same([under, end], [[], ""]);                    // it worked: the words go
  await run(no, () => acctLine("claude", "gone"));
  same([under, end], [[], "in use by api"]);       // no such row: at the end, as before
  same(draws, 4);
})();
"""
        out = subprocess.run(["node", "-e", script], capture_output=True, text=True, check=False)
        self.assertEqual(out.returncode, 0, out.stderr or out.stdout)


if __name__ == "__main__":
    unittest.main()
