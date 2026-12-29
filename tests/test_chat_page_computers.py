#!/usr/bin/env python3
"""Chats of the user's other computers in the page: a chat's files are asked
of its own computer, and its id carries that computer's name."""
import os
import re
import subprocess
import unittest

PAGE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "chat.html")


class TestComputers(unittest.TestCase):
    def setUp(self):
        with open(PAGE, encoding="utf-8") as f:
            self.src = f.read()

    def test_every_file_address_says_which_computer(self):
        for what in ("api/file?path=", "api/upload?name="):
            # what Nearby received lies here
            lines = [x for x in self.src.splitlines() if what in x and "nb-got" not in x]
            self.assertTrue(lines, what)
            for x in lines:
                self.assertRegex(x, r"herePc\(\)|pcOf\(", x.strip()[:120])

    def test_the_desktop_of_another_computer(self):
        # every question of the view says whose desktop it is
        self.assertEqual([x for x in self.src.splitlines() if '"api/desk/' in x and '"api/desk/state"' not in x], [])
        url = re.search(r"const deskUrl = .*?\n", self.src).group(0)
        ask = re.search(r"async function deskAsk\(pc\) \{.*?\n\}\n", self.src, re.S).group(0)
        script = url + ask + r"""
let says; const api = async () => says;
const no = () => process.exit(2);
(async () => {
  says = { ok: true, pc: "mac-1" }; if (!(await deskAsk("mac-1")).ok) no();
  for (says of [{ ok: true }, { ok: true, pc: "other" }]) { let threw = false; try { await deskAsk("mac-1"); } catch (_e) { threw = true; } if (!threw) no(); }
})();
const got = [deskUrl("tap", ""), deskUrl("tap", "mac-1"), deskUrl("live", "", "have=a&wait=1"), deskUrl("live", "mac-1", "have=a&wait=1")];
const want = ["api/desk/tap", "api/desk/tap?pc=mac-1", "api/desk/live?have=a&wait=1", "api/desk/live?have=a&wait=1&pc=mac-1"];
if (JSON.stringify(got) !== JSON.stringify(want)) { console.error(got); process.exit(1); }
"""
        out = subprocess.run(["node", "-e", script], capture_output=True, text=True, check=False)
        self.assertEqual(out.returncode, 0, out.stderr or out.stdout)

    def test_a_new_chat_asks_its_own_computer(self):
        form = re.search(r"^async function newChat\(.*?^}\n", self.src, re.M | re.S).group(0)
        pick = re.search(r"^async function browse\(.*?^}\n", self.src, re.M | re.S).group(0)
        for what in ('"api/chats/sessions" + at', '"api/chats" + at'):
            self.assertIn(what, form)
        self.assertEqual(len(re.findall(r"api\(", form)), 2)
        self.assertEqual(len(re.findall(r"api\(", pick)), 2)
        self.assertEqual(pick.count("encodeURIComponent(pc)"), 2)
        # nothing of this computer in it: `from` is the picked one's list
        self.assertEqual(re.findall(r"cfg[?.].*", form), [])
        # what was picked last is kept for each computer
        self.assertEqual(re.findall(r"localStorage\.[gs]etItem\((?!ls\(|acctKey\()", form), [])

    def test_names_from_another_computer_are_only_text(self):
        # its list is not ours: a name with <img onerror=...> must not run here
        form = re.search(r"^async function newChat\(.*?^}\n", self.src, re.M | re.S).group(0)
        self.assertIn('<option value="${esc(c)}"${c === lastCli', form)
        raw = re.findall(r'(?:value|title|data-[a-z]+|style)="[^"$]*\$\{(?!esc\()[^}]*\}', form)
        self.assertEqual(raw, [])
        # the counts in a chat's profile are numbers
        self.assertNotIn("${lib.turns}", self.src)
        # the AIs in the form and in a chat's settings
        self.assertEqual(re.findall(r'<option value="\$\{c\}"', self.src), [])

    def test_names_in_ids(self):
        take = lambda pat: re.search(pat, self.src, re.S).group(0)
        script = "\n".join([
            "let cfg = { chats: ['here'] }, cur = null; const encode = encodeURIComponent;",
            take(r"let pcs = .*?\n"), take(r"const pcOf = .*?\n"), take(r"const pcById = .*?\n"),
            take(r"const cfgOf = .*?\n"), take(r"const herePc = .*?\n"),
            r"""
const same = (a, b) => { if (JSON.stringify(a) !== JSON.stringify(b)) { console.error(a, b); process.exit(1); } };
pcs.computers = [{ id: "mac-1", data: { chats: ["there"] } }, { id: "new", data: null }];
same([pcOf("mac-1~3f"), pcOf("3f"), pcOf("~x"), pcOf(null)], ["mac-1", "", "", ""]);
same([cfgOf("mac-1~3f").chats, cfgOf("3f").chats, cfgOf("new~1"), cfgOf("gone~1")], [["there"], ["here"], null, null]);
same(herePc(), ""); cur = { id: "3f" }; same(herePc(), ""); cur = { id: "mac-1~3f" }; same(herePc(), "&pc=mac-1");
const route = """ + take(r"/\^#\(\[cg\]\).*?\$/") + r""";
same([..."#c/mac-1~3f".match(route)].slice(1), ["c", "mac-1~3f"]);
same("#c/a b".match(route), null);
"""])
        out = subprocess.run(["node", "-e", script], capture_output=True, text=True, check=False)
        self.assertEqual(out.returncode, 0, out.stderr or out.stdout)


if __name__ == "__main__":
    unittest.main()
