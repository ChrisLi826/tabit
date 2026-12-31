#!/usr/bin/env python3
"""Open question cards must remain visible at the bottom of the chat even when
newer events arrive below them or when the ask event fell outside tail=300."""
import os
import re
import subprocess
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PAGE = os.path.join(ROOT, "chat.html")


def _page():
    with open(PAGE, encoding="utf-8") as f:
        return f.read()


class TestPendingAskPinning(unittest.TestCase):
    def test_paint_asks_keeps_open_cards_at_bottom_and_creates_missing_pending(self):
        src = _page()
        paint_fn = re.search(r"^function paintAsks\(me\) \{.*?\n\}\n", src, re.M | re.S).group(0)
        ask_case = re.search(r'case "ask": \{.*?\n    \}', src, re.S).group(0)

        script = r"""
const children = [];
const mkEl = (tag) => {
  const el = {
    tagName: tag.toUpperCase(),
    className: "",
    dataset: {},
    innerHTML: "",
    children: [],
    parentNode: null,
    get previousElementSibling() {
      const idx = children.indexOf(el);
      return idx > 0 ? children[idx - 1] : null;
    },
    before(node) {
      const oldIdx = children.indexOf(node);
      if (oldIdx >= 0) children.splice(oldIdx, 1);
      const idx = children.indexOf(el);
      children.splice(idx, 0, node);
      node.parentNode = el.parentNode;
    },
    matches(sel) {
      return el.className.split(/\s+/).includes("ask");
    },
    get attrRid() { return el.dataset.rid; }
  };
  return el;
};
const msgs = { append(el) { children.push(el); el.parentNode = msgs; } };
const live = mkEl("div");
live.id = "live";
msgs.append(live);

const CSS = { escape: (s) => String(s) };
const $ = (id) => (id === "msgs" ? msgs : id === "live" ? live : null);
const liveSpot = () => live;
const esc = (s) => String(s);
const aiName = () => "Claude";
const colorOf = () => "#fff";
const md = (s) => String(s);
const pvOf = () => "";
const optPicked = () => false;
const document = {
  createElement: mkEl,
  querySelector(sel) {
    const m = /^#msgs \.ask\[data-rid="(.+)"\]$/.exec(sel);
    if (!m) return null;
    return children.find((c) => c.matches() && c.dataset.rid === m[1]) || null;
  },
  querySelectorAll(sel) {
    if (sel !== "#msgs .ask") return [];
    return children.filter((c) => c.matches());
  },
};
function drawAsk(me, ev) {
  switch ("ask") {
    """ + ask_case + r"""
  }
}
""" + paint_fn + r"""
const me = { id: "c1", kind: "chats", meta: { title: "t" }, pending: new Set(["scr-1"]), asks: new Map() };
const askEv = {
  t: "ask", rid: "scr-1", id: "scr-1",
  questions: [{ question: "Do you want to proceed?", options: [{ label: "Yes" }, { label: "No" }] }],
  detail: "run tool"
};

// 1. Old ask card gets buried by newer tool messages -> paintAsks moves it right before #live
const oldCard = drawAsk(me, askEv);
live.before(oldCard);
const newer = mkEl("div");
newer.className = "tool";
live.before(newer);
paintAsks(me);
if (children.indexOf(oldCard) !== children.indexOf(live) - 1) {
  console.error("buried open card not moved before #live", children.map((c) => c.dataset.rid || c.className || c.id));
  process.exit(1);
}
const htmlBefore = oldCard.innerHTML;
// Subsequent repaint with no movement preserves innerHTML (card.dataset.sig === "open")
paintAsks(me);
if (oldCard.innerHTML !== htmlBefore || !htmlBefore.includes("Do you want to proceed?")) {
  console.error("open card HTML unexpected");
  process.exit(1);
}

// 2. Open pending question missing from DOM (older than tail=300) is synthesized before #live
me.pending.add("scr-tail");
me.asks.set("scr-tail", {
  t: "ask", rid: "scr-tail", id: "scr-tail",
  questions: [{ question: "Confirm tail?", options: [{ label: "Yes" }, { label: "No" }] }],
  detail: "tail"
});
paintAsks(me);
const tailCard = document.querySelector('#msgs .ask[data-rid="scr-tail"]');
if (!tailCard || children.indexOf(tailCard) !== children.indexOf(live) - 1) {
  console.error("missing tail card not synthesized before #live");
  process.exit(1);
}
// Loading older event for scr-tail afterwards must NOT create a duplicate card
if (drawAsk(me, me.asks.get("scr-tail")) !== null) {
  console.error("duplicate ask card created");
  process.exit(1);
}

// 3. Once closed, paintAsks marks card closed
me.pending.delete("scr-1");
paintAsks(me);
if (!oldCard.className.includes("closed")) {
  console.error("card did not close");
  process.exit(1);
}
console.log("ok");
"""
        out = subprocess.run(["node", "-e", "const T = (s) => s, ownWords = T, ownLines = T;\n" + script], capture_output=True, text=True, check=False)
        self.assertEqual(out.returncode, 0, out.stderr or out.stdout)


if __name__ == "__main__":
    unittest.main()
