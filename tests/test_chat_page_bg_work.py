#!/usr/bin/env python3
"""Work beside an AI turn on the chat page: the tile's foot tag and corner,
and the note under the working dots (Rust tabit sends `bg` while the tab
works, and `unseen` while it replied and work still runs)."""
import os
import re
import subprocess
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PAGE = os.path.join(ROOT, "chat.html")


def _page():
    with open(PAGE, encoding="utf-8") as f:
        return f.read()


def _fn(src, name):
    return re.search(r"^function " + name + r"\(.*?\n\}\n", src, re.M | re.S).group(0)


class TestBgWork(unittest.TestCase):
    def test_tags_corner_and_note(self):
        src = _page()
        code = "const esc = (s) => String(s);\n" + "".join(
            _fn(src, n) for n in ("bgRingHtml", "bgCornerHtml", "tileFootTag", "bgNoteHtml"))
        script = code + r"""
const eq = (a, b, what) => { if (a !== b) { console.error(what, JSON.stringify(a), "!=", JSON.stringify(b)); process.exit(1); } };
const tab = { tab: { cli: "claude" } };
eq(tileFootTag("working", { ...tab, bg_count: 2 }, false), "RUN · 2", "run n");
eq(tileFootTag("working", { ...tab, bg_count: 0 }, false), "RUN", "run 0");
eq(tileFootTag("background", { ...tab, bg_count: 2, unseen: true }, false), "DONE · BG 2", "done bg n");
eq(tileFootTag("background", { ...tab, bg_count: 0, unseen: true }, false), "DONE · BG", "done bg 0");
eq(tileFootTag("background", { ...tab, bg_count: 2 }, false), "BG", "bg seen");
eq(tileFootTag("ready", tab, false), "DONE", "ready");
eq(tileFootTag("idle", { tab: { group: "red" } }, false), "red", "idle group");
// the corner: ring and ✓ side by side while unseen; the ring alone once seen
const both = bgCornerHtml({ bg_count: 2, unseen: true });
if (!/^<span class="t-corner"><span class="bg-spinner has-n"[^>]*><b>2<\/b><\/span><span class="t-badge-num">&#10003;<\/span><\/span>$/.test(both)) { console.error(both); process.exit(1); }
eq(bgCornerHtml({ bg_count: 2 }).includes("t-badge-num"), false, "seen corner");
eq(bgCornerHtml({ bg_count: 0 }), '<span class="bg-spinner" aria-label="Background running"></span>', "dot");
// the note: kind, what, time while it works; no Stop then; nothing when none runs
const w = bgNoteHtml("working", ["general-purpose: Probing Xvfb and screenshot too… · 6m 42s", "shell: background shell #1"]);
eq(w.startsWith('<div class="note">↻ Background work running'), true, "work head");
eq(w.includes('<span class="bgt">general-purpose: Probing Xvfb and screenshot too… · 6m 42s</span>'), true, "work line");
eq(w.includes("bgstop"), false, "no stop while working");
eq(bgNoteHtml("working", []), "", "none");
eq(bgNoteHtml("working", undefined), "", "none undef");
const b = bgNoteHtml("background", ["shell: npm run dev (b7)"]);
eq(b.includes("still running") && b.includes('data-tid="b7"'), true, "stop after reply");
console.log("ok");
"""
        out = subprocess.run(["node", "-e", script], capture_output=True, text=True, check=False)
        self.assertEqual(out.returncode, 0, out.stderr or out.stdout)

    def test_page_acks_an_unseen_reply_beside_background_work(self):
        src = _page()
        self.assertRegex(src, r'd\.state === "background" && d\.unseen\)\) && d\.meta\.tab && !document\.hidden\)\s*\n\s*api\(`api/tabs/')


if __name__ == "__main__":
    unittest.main()
