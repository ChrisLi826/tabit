"""The texts a window of tabit may show, read from the Rust source: every string
that reaches a GTK call or a helper that shows it, and whether it goes through
tr() or trf() on its way. Used by test_settings_language.py."""
import re

# what puts a text before the eye: the call, and which of its arguments do it
SINKS = {
    "gtk_label_new": (0,), "gtk_label_set_text": (1,), "gtk_label_set_markup": (1,), "set_label": (1,), "label": (0,), "label_left": (0,), "hint_label": (0,), "hint": (0,),
    "gtk_button_new_with_label": (0,), "gtk_button_set_label": (1,), "gtk_check_button_new_with_label": (0,), "gtk_radio_button_new_with_label_from_widget": (1,),
    "gtk_toggle_button_new_with_label": (0,), "gtk_menu_item_new_with_label": (0,), "gtk_expander_new": (0,), "gtk_combo_box_text_append": (2,),
    "gtk_tree_view_column_new_with_attributes": (0,), "gtk_dialog_add_button": (1,), "gtk_dialog_new_with_buttons": (0, 3, 5), "gtk_window_set_title": (1,),
    "gtk_widget_set_tooltip_text": (1,), "gtk_entry_set_placeholder_text": (1,), "gtk_message_dialog_new": (5,), "gtk_message_dialog_format_secondary_text": (2,),
    "flat_icon_button": (1,), "icon_btn": (1,), "flat": (0,), "chk": (0,), "menu_item": (1,), "new_file_chooser": (1, 3), "new_dialog": (1, 2),
    "message": (1, 2), "show_message": (1, 2, 3), "show_warning": (0, 1), "log_failed": (0, 1), "confirm": (1, 3), "question": (1, 2, 3), "prompt_text": (1, 2, 4), "prompt_placeholder": (1, 2, 3),
    "say_key_hint": (1,), "set_row_sub": (1,), "slot_widget": (2,), "set_row_agent_tip": (1,), "DesktopNote::new": (0, 1, 3), "line": (1,), "add": (0,),
}
# they translate what they are given, or these arguments of it
OWN = {"tr", "trf", "feed_note"}
OWN_ARGS = {"confirm": (2,), "tool": (0, 2), "tip": (1,), "text": (1,), "remote_show": (1,), "feed_note": (0,)}
TESTS = re.compile(r"^( *)#\[cfg\((?:all\()?test[^\n]*\n", re.M)
NAME = re.compile(r"((?:\w+::)*\w+!?)\s*$")


def unescape(raw):
    s = re.sub(r"\\\n\s*", "", raw)
    s = re.sub(r"\\u\{([0-9a-fA-F]+)\}", lambda m: chr(int(m.group(1), 16)), s)
    return s.replace("\\n", "\n").replace("\\0", "\0").replace('\\"', '"').replace("\\\\", "\\")


def tokens(src):
    """(position, kind, text) of the strings, names and signs; comments left out."""
    out, i, n = [], 0, len(src)
    one = re.compile(r"//[^\n]*|/\*.*?\*/|b?'(?:\\u\{\w+\}|\\x..|\\.|[^'\\])'|'\w+|b?c?r(#*)\".*?\"\1|[bc]?\"(?:[^\"\\]|\\.)*\"|\w+|\s+|.", re.S)
    while i < n:
        m = one.match(src, i)
        t, i = m.group(0), m.end()
        if t[:2] in ("//", "/*") or t.isspace():
            continue
        q = t.find('"')
        if q >= 0 and t.endswith('"') and q < 3 and "r" not in t[:q]:
            out.append((m.start(), "text", unescape(t[q + 1:-1])))
        elif re.match(r"\w", t):
            out.append((m.start(), "name", t))
        else:
            out.append((m.start(), "sign", t))
    return out


def without_tests(src):
    """The source with its tests blanked, every line where it was."""
    for m in list(TESTS.finditer(src)):
        end = src.find("\n", m.end())
        if src[m.end():end].rstrip().endswith("{"):
            end = re.compile(r"^%s[})]" % m.group(1), re.M).search(src, end).end()
        src = src[:m.start()] + re.sub(r"[^\n]", " ", src[m.start():end]) + src[end:]
    return src


class Source:
    """Each string with the calls round it, innermost last: (position, text, [(call, argument)])."""
    def __init__(self, src):
        self.src = src = without_tests(src)
        self.strings, self.names, stack = [], [], []
        toks = tokens(src)
        for k, (at, kind, t) in enumerate(toks):
            if kind == "text":
                before = "".join(x[2] if x[1] != "text" else '""' for x in toks[max(0, k - 2):k])
                after = "".join(x[2] for x in toks[k + 1:k + 3])
                self.strings.append((at, t, [tuple(c) for c in stack if c[0] is not None], before, after))
            elif kind == "name":
                self.names.append((at, t, [tuple(c) for c in stack if c[0] is not None]))
            elif t in "([{":
                m = NAME.search(src, max(0, at - 90), at) if t == "(" else None
                stack.append([m.group(1) if m else None, 0])
            elif t in ")]}" and stack:
                stack.pop()
            elif t == "," and stack:
                stack[-1][1] += 1

    def line(self, at):
        return self.src.count("\n", 0, at) + 1

    @staticmethod
    def shows(calls):
        """The call of these that puts a text on the screen untranslated, or None."""
        for name, arg in reversed(calls):
            short = name.split("::")[-1]
            if short in OWN:
                return None
            for key in (name, short) if "::" not in name else (name, "::".join(name.split("::")[-2:]), short):
                if arg in SINKS.get(key, ()):
                    return key
        return None

    def given(self, name, at):
        """Where the value of `name` that is used at `at` was written: (from, to), or None."""
        start = max(self.src.rfind("\nfn ", 0, at), self.src.rfind(" fn ", 0, at), 0)
        pat = re.compile(r"\b(?:let|for)\s+(?:mut\s+)?(?:%s\b(?!\s*\()|\([^=;)]*\b%s\b[^=;)]*\))[^=;{]*?(?:=(?!=)|\bin\b)" % (name, name))
        found = [m for m in pat.finditer(self.src, start, at)]
        if not found:
            return None
        a = found[-1].end()
        depth, i = 0, a
        for p, kind, t in tokens(self.src[a:at]):
            if kind == "sign":
                depth += (t in "([{") - (t in ")]}")
                if depth < 0 or (t == ";" and depth == 0) or (t == "{" and depth == 1 and found[-1].group(0).startswith("for")):
                    break
            i = a + p + 1
        return a, i

    def unwrapped(self):
        """(line, text, where it shows) of each string that is shown as it is."""
        out, spans = [], []
        for at, t, calls in self.names:
            sink = self.shows(calls)
            if sink and t[0].islower():
                span = self.given(t, at)
                if span:
                    spans.append((span, sink))
        for at, t, calls, before, after in self.strings:
            sink = self.shows(calls)
            if not sink:
                sink = next((s for (a, b), s in spans if a <= at < b and not any(c[0].split("::")[-1] in OWN for c in calls)), None)
            bare = re.sub(r"<[^<>]*>|\{[^{}]*\}", " ", t)
            if not sink or not re.search(r"[A-Za-z]{2,}", bare):
                continue
            # compared, looked up, or a name of the code
            if before.endswith(("==", "!=")) or after.startswith(("=>", "|", "==", "if")) or re.fullmatch(r"[a-z0-9_/.:#-]+(-symbolic|=.*)?", bare.strip()) and not re.search(r" ", bare.strip()):
                continue
            inner = calls[-1][0].split("::")[-1] if calls else ""
            if inner in ("contains", "starts_with", "ends_with", "strip_prefix", "strip_suffix", "get", "join", "find", "split", "matches!", "which", "and_then", "is_some_and", "trim_end_matches", "trim_start_matches", "connect_void", "in_lang"):
                continue
            out.append((self.line(at), t, sink))
        return sorted(set(out))

    def wrapped(self):
        """(line, text, "tr" or "trf") of each string given to them, a match's answers too."""
        out = []
        for at, t, calls, before, after in self.strings:
            own = [k for k, c in enumerate(calls) if c[0].split("::")[-1] in ("tr", "trf") or c[1] in OWN_ARGS.get(c[0].split("::")[-1], ())]
            if not own:
                continue
            k = own[-1]
            inner = [c[0] for c in calls[k + 1:]]
            if after.startswith(("=>", "|")) or before.endswith(("==", "!=")) or any(x not in ("format!", "concat!") for x in inner) or inner and calls[-1][1] > 0 and calls[-1][0] == "format!":
                continue
            out.append((self.line(at), t, calls[k][0].split("::")[-1]))
        # tr(NAME): what the constant holds
        for at, t, calls in self.names:
            if t.isupper() and calls and calls[-1][0].split("::")[-1] in OWN:
                m = re.search(r'const %s: &str = ("(?:[^"\\]|\\.)*");' % t, self.src)
                if m:
                    out.append((self.line(m.start()), unescape(m.group(1)[1:-1]), t))
        return out
