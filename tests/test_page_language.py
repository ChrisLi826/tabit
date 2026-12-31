#!/usr/bin/env python3
"""The web pages in Traditional Chinese: every text a page may show goes through
T() and has its translation, or stands on one of the English lists below, with
the reason. A new text in a page that is in neither place fails here."""
import json
import os
import re
import subprocess
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tests"))
import shown_texts  # noqa: E402

PAGES = ("chat.html", "remote.html", "kb.html", "kb.js", "settings.js")

# shown in English on purpose: names of programs and keys, and what a person types
NAMES = set("""AI|Claude|Codex|Grok|Antigravity|Planner|PLANNER|📅 Planner|Tabit Chat|tabit|tabit chat|BYPASS|bypass|English|Codex 
Tab|Enter|Esc|IME|Backspace|Ctrl+A|Ctrl+C|Ctrl+V|Ctrl+Z|Ctrl+Shift+C|Ctrl+Shift+V
Magic Words|word1,word2|EHR Agent|user@host|/dev/ttyUSB0|prod|auto|ap|gateway|camera|screen|kermit|picocom|ssh|telnet|HTTP {}""".replace("\n", "|").split("|"))
# words the code compares or looks up; where one of them shows, T() is there
CODE = set("""use strict|Notification|Process|Files|Escape|Write|Edit|Read|Bash|Grep|Glob|Task|Agent|You|gav n|a.path, a.file|answered in the tab|time ran out|upload cut short|Failed to fetch|AbortError|Me|Send to tab|The tab asks you to choose|It wants to run outside the sandbox.|\\n\\nThe agent and its tmux session stop, as with × in tabit.
Animals|Work|People|Rides|Sport|Apps|Dev|Ops|Ask each time|Accept edits|Plan first|Bypass (no questions)|Urgent|Important|Medium|Low|Today|This week|Older
Vermilion|Teal|Violet|Magenta|Cobalt|Emerald|Amber|Crimson|Indigo|Cyan|Rose|Slate|Steel|Phone|Chat|Mail|Headphones|Store|Web|Camera|Calendar|Bell|Home|Star|Terminal|Wrench|Bug|Rocket|Package|Database
Lightning|Lab|Gear|Bot|Brain|Notes|Cloud|Signal|Lock|Key|Chart|Plug|Search|Folder|Flame|Target|Compass|Shield|[tabit handoff]|\\n\\n[tabit message]\\n
Same as this device|New AI tabs run in tmux|New Claude tabs skip every permission question (bypass)|New AI tabs do not resume when tabit reopens|Show a message on the computer when an agent finishes or needs you
Memory low: put idle AI tabs to sleep, longest idle first|Look for a new version once a week|Show the chats of my other computers (same Tailscale account)|Files and notes can be opened from the phone
The desktop can be seen and used from the phone|Written by|who writes the notes|Tidied by|who tidies the notes|model on weekdays|on Sunday|model on Sunday|Stays until you close it|Normal|Quiet|Switch|Update
The desktop's input method is on: tap IME before you send a password.|Saved, but not every chat was told: {}|Not sent. |No connection to tabit.|top folder
tabit opened TCP port {} in the firewall while receiving, and closes it after.|TCP port {} is open in the firewall.|Others reach you on TCP port {}.
While receiving, others reach you on TCP port {}; tabit opens it in the firewall if needed.""".replace("\n", "|").split("|"))
# a selector, a class or a media query
STYLE = re.compile(r"""^(?:[.#(][\w-]|[a-z]+(?:, | \.| \[|\[)|(?:av|ask|on|row|say|note|b|summary|input|button|textarea|if|try|unsigned) [\w-]|calc\(|\d+px |left:|&times;|<|\s*style=| *--)""")
# made of parts: the whole texts as they show. T() must leave no English word in them
MADE = """5h limit: 23% used, starts again in 2h|5h limit: 23% used|5h limit: started again|7d: 5% used, starts again in 3d|1 chat|3 chats|its chats are shown: tap to drop them. as of 5m ago. Right-click or hold to change color.
tap to show its chats. as of now. Right-click or hold to change color.|off · seen 2h ago|off · seen just now|tap to show its usage|No key for 1 character.|No key for 3 characters.|next: 16:00 · 7|talk to 7|7: waiting for you; tap to talk
Wrote 7|Edited 7|Edited notebook 7|Read 7|Ran: 7|Looked for 7|Searched the web: 7|Opened 7|Asked a helper: 7|↻ Background work running|↻ Background work still running
Claude wants to run a command|Claude wants to ask you|Claude wants to start the plan|Claude wants to use Bash|A helper of Claude wants to run a command
It deletes files, and a name in the path may be empty. Then it deletes the wrong ones.|It deletes files, and a name in the path may be empty. Then it deletes the wrong ones, up to everything.|It deletes files, and a name in the path may be empty. Then it deletes the wrong ones: 7.
This opens an AI tab in tabit, in that group. The chat is that tab.|This opens an AI tab in tabit on 7, in that group. The chat is that tab.|7. The tab may be open there all the same: look in the list first.|upload: 7
the planner changed; look again Close this card and open it again.|Saved, but not sent to the chat: it failed|On until 7|On for 10 minutes|On for 1 hour|On for 8 hours|server :8080|Rename group|Rename chat
The firewall is on, and tabit may not change it (sudo asks for a password). Run this once: sudo ufw allow 47811/tcp|71 MB in 212 files · ~/.local/share/tabit/uploads|Remove the Claude account “7”?\\n\\nThis computer forgets its login. Conversations and settings stay: they are shared.
Update to v9?\\n\\ntabit restarts by itself when done: tabs outside tmux close.|Restart tabit?\\n\\nTabs outside tmux close and their programs stop. tmux tabs keep running.|talk to Planner|Answering as 7|as of 5m ago.|as of now.|3 changed files kept|Linked from no note|Linked from 3|Claude wants to use Send to tab|Type into the tab “7”|Tab: 7 (idle)|… and 3 more that delete: see the whole command|7 was deleted and left the group.|7 was taken out of the group.|Each thing sent asks you first.|Close "7"?|Close "7"?\\n\\nThe agent and its tmux session stop, as with × in tabit.|Closed. Its text is kept in 7
"7" has unsaved changes.\\n\\nClose it without saving? tabit keeps a copy of the text in ~/.local/share/tabit/closed-notes.|3 days ago|1 note|2 notes|2 notes, 1 changed this week|Unsaved text of yours: 7|No note says “7”: looked for “8”|Write: 7|Read the page: 7
7 may hold a password or a key. Look at it, then press Sync. Send it to GitHub all the same?|7 may hold a password or a key. Look at it, then press Sync. Keep it in the history all the same?
Not sent. The user said no.|Not sent. No connection to tabit. The text waits in its chat.|Folder on this computer|Folder on 7|Asked by 7|Comments|Comments (3)|MESSAGE|ACCOUNT|PLAN|METRO|CLASSIC|WORKING|WAITING|READY|IDLE|BACKGROUND|EXITED|ASLEEP
waiting|working|ready|idle|background|asleep|exited|blocked|unknown|serial|note|command|connect|ask|edits|plan""".replace("\n", "|").split("|")
FINE = re.compile(r"sudo ufw allow \d+/tcp|~/[\w./-]+|\b(?:AI|MB|v9|Planner|tabit|Claude|Bash|GitHub|TCP|IP|tmux|sudo|notebook|HTTP|[57]?[hdm])\b")


def read(p):
    with open(os.path.join(ROOT, p), encoding="utf-8") as f:
        return f.read()


def shape(s):
    s = re.sub(r"</?(?:b|i|br|code)\b[^>]*>", "", s)
    return re.sub(r"\$?\{[^{}]*\}", "{}", s)


class TestPageLanguage(unittest.TestCase):
    maxDiff = None

    def setUp(self):
        self.table = json.loads(read("i18n/zh-Hant.json"))
        self.shapes = {shape(k) for k in self.table}

    def node(self, script):
        head = """
globalThis.window = globalThis; const table = require("fs").readFileSync("i18n/zh-Hant.json", "utf-8"); let reloads = 0, asked = 0;
const kept = new Map([["tabit-lang", "zh-Hant"]]); globalThis.location = { reload() { reloads++; } };
globalThis.localStorage = { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, String(v)), removeItem: (k) => kept.delete(k) };
globalThis.document = { getElementById: () => null, documentElement: { style: { setProperty() {} } } };
globalThis.fetch = async () => { asked++; return { ok: true, text: async () => table }; };
const wait = () => new Promise((r) => setTimeout(r, 5)), start = () => (0, eval)(require("fs").readFileSync("settings.js", "utf-8"));
"""
        out = subprocess.run(["node", "-e", head + "(async () => {" + script + "})();"], capture_output=True, text=True, check=False, cwd=ROOT)
        self.assertEqual(out.returncode, 0, out.stderr[-2000:])
        return out.stdout

    def test_every_text_of_a_page_goes_through_t(self):
        lost = []
        for page in PAGES:
            for line, text in shown_texts.unwrapped(read(page), page):
                if text.replace("${}", "{}") not in NAMES | CODE and not STYLE.search(text):
                    lost.append((page, line, text))
        self.assertEqual(lost, [], "put it through T() and in i18n/zh-Hant.json, or on a list above with a reason")

    def test_a_page_loads_a_script_once(self):
        for page in ("chat.html", "remote.html", "kb.html"):
            files = re.findall(r'<script src="([^"]+)"', read(page))
            self.assertEqual(sorted(files), sorted(set(files)), page)

    def test_every_text_of_the_markup_is_in_the_table(self):
        lost = []
        for page in ("chat.html", "remote.html", "kb.html"):
            for line, text in shown_texts.Markup(read(page)).out:
                if re.search("[A-Za-z]{2,}", text) and text not in self.table and text not in NAMES:
                    lost.append((page, line, text))
            for text in re.findall(r'content:\s*"([^"]*[A-Za-z]{2,}[^"]*)"', read(page)):
                lost.append((page, 0, text + ": a style sheet's text needs var(--t-…, …)"))
        self.assertEqual(lost, [])

    def test_what_goes_through_t_is_in_the_table(self):
        lost, parts = [], "\n".join(MADE)
        for page in PAGES:
            src = read(page)
            for a, b in shown_texts.scripts(src, page):
                for at, raw, shown in shown_texts.strings(src, a, b):
                    text = shape(re.sub(r"\\u([0-9a-f]{4})", lambda m: chr(int(m.group(1), 16)), raw).replace("\\n", "\n").replace("\\'", "'").replace("&amp;", "&"))
                    if not shown or not re.search("[A-Za-z]{3,}", text.replace("{}", "")) or text in NAMES | CODE | self.shapes:
                        continue
                    if all(x in self.shapes or not re.search("[A-Za-z]{2,}", x) for x in re.split(r"(?<=[.?]) |\n+", text)):
                        continue
                    # a part of a text: one of the whole ones of MADE has it
                    bits = [x.strip(" .") for x in re.split(r"\{\}|\n", text) if re.search("[A-Za-z]{3,}", x)]
                    if not re.search("[A-Z ]", text.strip()) and len(text) < 12 or all(x in parts for x in bits):
                        continue
                    lost.append((page, src.count("\n", 0, at) + 1, text))
        self.assertEqual(lost, [])

    def test_the_texts_made_of_parts_are_chinese(self):
        got = json.loads(self.node("start(); await wait(); console.log(JSON.stringify(" + json.dumps(MADE).replace("\\\\n", "\\n") + ".map((s) => [s, tabitLang.T(s)])));"))
        self.assertEqual([(en, zh) for en, zh in got if re.search("[A-Za-z]{2,}", FINE.sub("", zh)) or zh == en], [])

    def test_the_first_table_starts_the_page_again_once(self):
        says = self.node("""start(); const first = tabitLang.chinese(); await wait(); const a = reloads;
start(); const second = [tabitLang.chinese(), tabitLang.T("Close")]; await wait(); console.log(JSON.stringify([first, a, second, reloads, asked]));""")
        self.assertEqual(json.loads(says), [False, 1, [True, "關閉"], 1, 2])

    def test_a_newer_table_is_taken_with_no_new_start(self):
        says = self.node("""kept.set("tabit-zh", JSON.stringify({ Close: "舊" })); start(); const was = tabitLang.T("Close"); await wait();
console.log(JSON.stringify([was, tabitLang.T("Close"), reloads, kept.get("tabit-zh") === table]));""")
        self.assertEqual(json.loads(says), ["舊", "關閉", 0, True])

    def test_a_browser_that_keeps_nothing_does_not_start_again_for_ever(self):
        says = self.node("""localStorage.setItem = () => { throw new Error("full"); }; start(); await wait();
console.log(JSON.stringify([tabitLang.T("Close"), reloads]));""")
        self.assertEqual(json.loads(says), ["關閉", 0])


if __name__ == "__main__":
    unittest.main()
