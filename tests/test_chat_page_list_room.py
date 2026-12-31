#!/usr/bin/env python3
"""The chat list keeps room for the chats: what stands above them (usage, the
Planner's line, Chats/Groups, the computers) scrolls away with them, also on a
wide screen, and the usage of several computers stands side by side."""
import os
import re
import subprocess
import unittest

PAGE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "chat.html")


class TestListRoom(unittest.TestCase):
    def setUp(self):
        with open(PAGE, encoding="utf-8") as f:
            self.src = f.read()

    def test_one_scroller_at_every_width(self):
        # display: contents on it left only the chats to scroll, in 163 of 690 px
        self.assertNotRegex(self.src, r"#scroller[^{};]*\{[^}]*display:\s*contents")
        self.assertNotRegex(self.src, r"#cards[^{};]*\{[^}]*overflow-y:\s*auto[^}]*\}\s*\n\s*\.card \{ border: 0")
        self.assertRegex(self.src, r"#scroller #cards \{ flex: none; overflow: visible; \}")
        self.assertIn('const listScroll = () => $("scroller");', self.src)

    def test_usage_of_each_computer_is_one_group(self):
        fn = re.search(r"^function usagePartsHtml\(.*?^}\n", self.src, re.M | re.S).group(0)
        script = """
const esc = (s) => String(s).replace(/[&<>"]/g, (c) => "&#" + c.charCodeAt(0) + ";"), useFold = new Set(["b"]), useCount = () => null;
const usageHtml = (l, _c, pc) => l.map((u) => `<u ${pc}${u}>`).join("");
""" + fn + """
const part = (id, pc, usage) => ({ id, pc, name: "<" + id, data: { usage, chats: [] } });
const no = (w) => { console.error(w); process.exit(1); };
if (usagePartsHtml([part("~", "", [1, 2])]) !== "<u 1><u 2>") no("one computer: no groups, no names");
const h = usagePartsHtml([part("~", "", [1, 2]), part("b", "b", [3])]);
if ((h.match(/class="u-grp/g) || []).length !== 2 || !h.includes("--n:2") || !h.includes('<div class="u-row"><u 1><u 2></div>')) no(h);
if (h.includes("<u b3>") || !h.includes('class="u-grp shut"') || !h.includes('aria-expanded="false"')) no("folded: only its name " + h);
if (h.includes("<b") || h.includes("<~")) no("a name is only text " + h);
"""
        out = subprocess.run(["node", "-e", "const T = (s) => s;\n" + script], capture_output=True, text=True, check=False)
        self.assertEqual(out.returncode, 0, out.stderr or out.stdout)


if __name__ == "__main__":
    unittest.main()
