"""The texts a web page may show, read from its source: the markup, and the
script's strings and templates, each with whether it goes through T() (or a
helper that calls T() itself). Used by test_settings_language.py."""
import html.parser
import re

ATTRS = ("title", "aria-label", "placeholder", "alt")
# they put their text through T() themselves
SINKS = ("T", "toast", "status", "planSay", "deskSay", "deskLive", "deskFail", "nearbySay", "say", "sayS", "settingsMsg", "failed", "dmsg", "kbSay", "Error")
CALL = re.compile(r"(?<![\w$.])(?:new )?(" + "|".join(SINKS) + r")\($")


class Markup(html.parser.HTMLParser):
    """(line, text) of a page's own markup: tabitLang.page() translates it."""
    def __init__(self, src):
        super().__init__(convert_charrefs=True)
        self.out, self.skip = [], 0
        self.feed(src)

    def handle_starttag(self, tag, attrs):
        self.skip += tag in ("script", "style", "title")
        for k, v in attrs:
            if k in ATTRS and v:
                self.out.append((self.getpos()[0], v.strip()))

    def handle_endtag(self, tag):
        self.skip -= tag in ("script", "style", "title")

    def handle_data(self, data):
        if not self.skip and data.strip():
            self.out.append((self.getpos()[0], data.strip()))


def strings(src, start=0, end=None):
    """(position, raw text with ${} for each place, inside T()) of every string and template."""
    out, n = [], len(src)

    def quoted(i):
        q = src[i]
        i += 1
        while src[i] != q:
            i += 2 if src[i] == "\\" else 1
        return i + 1

    def template(i, shown):
        at, i, buf = i, i + 1, ""
        while src[i] != "`":
            if src[i] == "\\":
                buf += src[i:i + 2]
                i += 2
            elif src.startswith("${", i):
                i = code(i + 2, n, shown, "}") + 1
                buf += "${}"
            else:
                buf += src[i]
                i += 1
        out.append((at, buf, shown))
        return i + 1

    def code(i, stop, shown, closer=""):
        """Walk code up to `closer` at its own depth; the calls of SINKS nest."""
        depth, calls, prev = 0, [], ""
        while i < stop:
            c = src[i]
            inside = shown or bool(calls)
            if src.startswith("//", i):
                i = src.find("\n", i)
                continue
            if src.startswith("/*", i):
                i = src.find("*/", i) + 2
                continue
            if c in "\"'":
                e = quoted(i)
                out.append((i, src[i + 1:e - 1], inside))
                i, prev = e, c
                continue
            if c == "`":
                i, prev = template(i, inside), c
                continue
            if c == "/" and (not prev or prev in "(,=:[!&|?{};+~\n" or re.search(r"(return|typeof)\s*$", src[max(0, i - 8):i])):
                i, inclass = i + 1, False
                while src[i] != "/" or inclass:
                    if src[i] == "\\":
                        i += 1
                    elif src[i] in "[]":
                        inclass = src[i] == "["
                    i += 1
                i, prev = i + 1, "/"
                continue
            if c in "([{":
                depth += 1
                if c == "(" and CALL.search(src, max(0, i - 20), i + 1):
                    calls.append(depth)
            elif c in ")]}":
                if c == closer and depth == 0:
                    return i
                if calls and calls[-1] == depth:
                    calls.pop()
                depth -= 1
            if not c.isspace():
                prev = c
            i += 1
        return i

    code(start, n if end is None else end, False)
    return sorted(out)


def scripts(src, page):
    return [(m.start(1), m.end(1)) for m in re.finditer(r"<script>(.*?)</script>", src, re.S)] if page.endswith(".html") else [(0, len(src))]


PIECE = re.compile(r'>([^<>]*)(?=<|$)|\b(?:' + "|".join(ATTRS) + r')="([^"]*)"')
WORDS = re.compile(r"[A-Za-z]{2,}")


def pieces(raw):
    """What of a string is text for the eye: all of it, or the parts between tags and in tooltips."""
    if "<" in raw and ">" in raw:
        return [t.strip() for m in PIECE.finditer(raw) for t in m.groups() if t and WORDS.search(t.replace("${}", ""))]
    return [raw]


def looks_shown(t):
    """Words for a person: a sentence, or a word with a capital; not a name of the code."""
    bare = t.replace("${}", " ").strip()
    return bool(re.search(r"[A-Za-z]{2,}[,.:;!?…]* +(\W+ )?[A-Za-z(“\"]", bare) or re.match(r"^\W*[A-Z][a-z]+[ …:.!?]*$", bare))


def unwrapped(src, page):
    """(line, text) that looks like a text for the eye and does not go through T()."""
    out = []
    for a, b in scripts(src, page):
        for at, raw, shown in strings(src, a, b):
            if shown:
                continue
            markup = "<" in raw and ">" in raw
            for t in pieces(raw):
                if (WORDS.search(t.replace("${}", "")) if markup else looks_shown(t)):
                    out.append((src.count("\n", 0, at) + 1, t))
    return out
