#!/usr/bin/env python3
"""tabit's windows in Traditional Chinese: every text that a window shows goes
through tr() or trf() and comes out in Chinese, or stands in ENGLISH here."""
import glob
import json
import os
import re
import unittest

import shown_texts_rust as shown
import test_settings_language as pages

ROOT, read = pages.ROOT, pages.read

WINDOWS = sorted(os.path.relpath(p, ROOT) for p in glob.glob(os.path.join(ROOT, "rust/tabit-gui/src/*.rs"))) + ["rust/sudo_askpass/src/main.rs"]

# shown as they are, on purpose
ENGLISH = {
    "CLI": "the word people use for it",
    "AI": "the word people use for it",
    "Claude: {a}": "a name, then what Claude said",
    "\u21b5 Enter": "the name of a key",
    "{label} {sub} \u2014 tabit": "the title of the window: the tab's name",
    "{label} \u2014 tabit": "the title of the window: the tab's name",
    "Tailscale: \u2026": "a name",
    "user@host": "what to type",
}
# tables whose texts are translated where they are shown
TABLES = [
    ("rust/tabit-gui/src/shortcuts.rs", r'pub const DEFAULT_KEY_ACTIONS.*?\n\];', r'^\s*\("\w+", "([^"]+)"', 35),
    ("rust/tabit-gui/src/shortcuts.rs", r'pub const KEY_GROUPS.*?\n\];', r'^\s*(?:\()?"([A-Z][^"]*)",', 6),
    ("rust/tabit-gui/src/chrome.rs", r'let mut items: Vec<\(&\'static str, &str, Act, &str\)>.*?\]\);', r'\("(\+ [^"]+)"', 6),
    ("rust/tabit-gui/src/chrome.rs", r'let sys_items: \[.*?\n    \];', r'\("([^"]+\u2026)"', 4),
    ("rust/tabit-gui/src/note_tools.rs", r'fn yaml_page\(\).*?\n\}', r'"([^"{}\n(]{4,})"[,\]]', 9),
    ("rust/tabit-gui/src/theme.rs", r'pub const BASE_GROUP_COLORS.*?\n\];', r'\("(\w+)"', 13),
    ("rust/tabit-gui/src/app.rs", r'const EXITED_NOTE.*?const ASLEEP_NOTE[^\n]*', r'&str = "([^"]+)"', 2),
]
SAME = {"+ AI", "+ tmux", "Tab"}
# put together from parts in the code: as they come out
BUILT = {
    "The note editor would freeze on it. Open it in {editor} (terminal){}": ["The note editor would freeze on it. Open it in vi (terminal) instead?", "The note editor would freeze on it. Open it in vi (terminal), or decode it?"],
    "{n} note{} \u00b7 {place}": ["1 note \u00b7 this computer only", "3 notes \u00b7 this computer only"],
    "Send all of {} to GitHub?\nIt holds {n} file{} already. Everything in it goes there, not only the notes.": ["Send all of ~/n to GitHub?\nIt holds 3 files already. Everything in it goes there, not only the notes."],
    "Scan the code to get the app. Then log in there with {account}.": ["Scan the code to get the app. Then log in there with the same account as here."],
}
# a sample in it stays English
SAMPLE = {"As in: [15:30:12.345] Link is up", "Tabit Font Preview \u2014 The quick brown fox jumps over 1234567890"}


class TestWindowLanguage(unittest.TestCase):
    maxDiff = None

    def chinese(self, texts):
        """Each of these texts as tabit shows it (the page has the same rules)."""
        return json.loads(pages.TestSettingsLanguage().page(f"console.log(JSON.stringify({json.dumps(texts)}.map(T)));", ["zh-TW"]))

    def test_every_shown_text_is_translated_or_english_on_purpose(self):
        plain = [(p, ln, t) for p in WINDOWS for ln, t, _ in shown.Source(read(p)).unwrapped() if t not in ENGLISH]
        self.assertEqual(plain, [], "wrap it in tr() or trf(), or give the reason in ENGLISH")

    def test_every_wrapped_text_comes_out_in_chinese(self):
        asked = []
        for p in WINDOWS:
            for ln, t, _ in shown.Source(read(p)).wrapped():
                # a place holds a number here; a line is a text of its own, or a command
                for x in BUILT.get(t, [re.sub(r"\{[^{}]*\}", "7", t)]):
                    asked += [(p, ln, y) for y in x.split("\n") if re.search(r"[A-Za-z]{2,}", re.sub(r"<[^<>]*>", "", y)) and not y.startswith("  killall")]
        asked.append(("rust/tabit-gui/src/shortcuts.rs", 0, "Tab (shortcuts)"))
        for p, table, one, least in TABLES:
            part = re.search(table, read(p), re.S)
            texts = re.findall(one, re.sub(r"\\u\{([0-9a-f]+)\}", lambda m: chr(int(m.group(1), 16)), part.group(0)), re.M)
            self.assertGreaterEqual(len(texts), least, p + ": " + table)
            if p.endswith("theme.rs"):
                texts = [t.capitalize() for t in texts]
            asked += [(p, 0, t) for t in texts if t not in SAME]
        self.assertGreater(len(asked), 600)
        left = [(p, ln, t, zh) for (p, ln, t), zh in zip(asked, self.chinese([t for _, _, t in asked]))
                if zh == t or t not in SAMPLE and re.search(r"[A-Za-z]{2,}[.,;:]? [a-z]{2,} [a-z]{2,}", zh)]
        self.assertEqual(left, [])

    def test_the_reader_sees_what_a_window_shows(self):
        src = """
fn a() {
    let tip = if x == "one" { "Two words" } else { tr("Wrapped") };
    gtk_label_new(cstr("Plain text").as_ptr()); // "a comment"
    gtk_widget_set_tooltip_text(b, cstr(&tip).as_ptr());
    gtk_label_new(cstr(&trf(format!("{n} files"))).as_ptr());
    menu_item(menu, "Open it", |a| run("no text"));
    eprintln!("a log line");
}
#[cfg(test)]
mod tests {
    fn b() { gtk_label_new(cstr("Of a test").as_ptr()); }
}
"""
        got = shown.Source(src)
        self.assertEqual([t for _, t, _ in got.unwrapped()], ["Two words", "Plain text", "Open it"])
        self.assertEqual([t for _, t, _ in got.wrapped()], ["Wrapped", "{n} files"])


if __name__ == "__main__":
    unittest.main()
