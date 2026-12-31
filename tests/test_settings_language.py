#!/usr/bin/env python3
"""The settings in Traditional Chinese: the web page follows the same rules as
the program (rust/tabit-core/src/lang.rs, the same cases), every text that is
asked for has its translation, and every translation has its text."""
import glob
import html
import json
import os
import re
import subprocess
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tests"))
from test_page_language import MADE as PAGE_MADE  # noqa: E402

GUI = "rust/tabit-gui/src/"
WINDOWS = sorted(os.path.relpath(p, ROOT) for p in glob.glob(os.path.join(ROOT, GUI, "*.rs"))) + ["rust/sudo_askpass/src/main.rs"]
SERVER = [GUI + "bridge_impl.rs"] + ["rust/tabit-server/src/" + f + ".rs" for f in ("bridge", "chat_service", "computers", "desk", "http", "kb", "kb_curator", "kb_git", "kb_github", "kb_tidy", "mirror", "routes", "tailscale")]

# not in the code as they are: put together there from parts
MADE = {"Update to {version}?", "Scan the code to get the app. Then log in there with the same account as here.",
        "Scan the code to get the app. Then log in there with the same account: {name}.",
        "{n} note · {place}", "{n} notes · {place}", "It holds {n} files already. Everything in it goes there, not only the notes.",
        "It holds {n} file already. Everything in it goes there, not only the notes.",
        "“{name}” is still working. Close it?", "“{name}” waits for your answer. Close it?", "“{name}” still has work in the background. Close it?",
        "The note editor would freeze on it. Open it in {editor} (terminal) instead?", "The note editor would freeze on it. Open it in {editor} (terminal), or decode it?",
        "use Send to tab", "Tab (shortcuts)", "runs “{command}”", "types “{command}”",
        # a colour's name in the code, with a capital
        "Red", "Orange", "Yellow", "Green", "Purple", "Pink", "Gray", "Brown"}

CHINA = """默認 缺省 設置 信息 軟件 硬件 程序 登錄 登陸 註銷 賬號 賬戶 用戶 視頻 音頻 屏幕 鼠標 光標 窗口 彈窗 菜單 文檔 文件夾 剪切
粘貼 網絡 互聯網 聯網 在線 離線 服務器 服務端 客戶端 端口 接口 界面 內存 硬盤 磁盤 U盤 閃存 存儲 緩存 數據 字節 字符 源代碼 源碼 注釋
變量 函數 線程 進程 列表 鏈接 主頁 主屏 二維碼 掃碼 短信 激活 禁用 卸載 加載 重載 刷新 運行 運維 調試 日誌 報錯 崩潰 卡頓 死機 重啟
質量 優化 智能 兼容 自定義 高級 全局 批量 搜索 保存 發送 反饋 打印 攝像頭 圖標 滾動 單擊 雙擊 拖拽 後台 前台 當前 渠道 群聊 小程序
局域網 帶寬 寬帶 倉庫 鏡像 補丁 固件 芯片 分辨率 項目 模塊 組件 插件 創建 新建 添加 校驗 密鑰 秘鑰 令牌 代碼 緊湊 點擊 輸入框 電腦端 手機端 您""".split()

# China's word in it, and right in Taiwan too
FINE = {
    "登入項目": "Apple's own name for Login Items",
    "子項目": "an item, not a project",
    "符合的項目": "items, not projects",
    "離線": "what Microsoft, Apple and Google write in Taiwan too",
}
# what a translation calls by an English name, in 「」, because the screen does
NAMES = {
    "AI", "+ AI", "+ tmux", "IME", "tabit", "brew install tailscale",
    "系統設定", "隱私權與安全性", "登入項目", "一般", "輔助使用",  # macOS
    "分享", "加入主畫面",  # iOS
    ">", "- [ ]", "Assigned:", "Priority:",  # the signs of the planner's file
}


def read(p):
    with open(os.path.join(ROOT, p), encoding="utf-8") as f:
        return f.read()


def shape(s):
    """A text with its places emptied: `{n}`, `{}`, `${x}` are all the same."""
    s = re.sub(r"</?(big|b|a|span|i)\b[^>]*>", "", s)
    return re.sub(r"\$?\{[^{}]*\}", "{}", s)


def rust_texts(src):
    """Every string of a Rust file, as the program has it."""
    for raw in re.findall(r'"((?:[^"\\]|\\.)*)"', re.sub(r"(?m)^\s*//.*$", "", src), re.S):
        s = re.sub(r"\\\n\s*", "", raw)
        s = re.sub(r"\\u\{([0-9a-fA-F]+)\}", lambda m: chr(int(m.group(1), 16)), s)
        yield s.replace("\\n", "\n").replace('\\"', '"').replace("\\\\", "\\")


class TestSettingsLanguage(unittest.TestCase):
    maxDiff = None

    def setUp(self):
        self.table = json.loads(read("i18n/zh-Hant.json"))
        self.fixed = {k for k in self.table if "{" not in k}
        self.shapes = {shape(k) for k in self.table if "{" in k}

    def page(self, script, langs, choice=""):
        """Run settings.js as a browser with these languages would, then `script`."""
        head = f"""
const kept = new Map({json.dumps([["tabit-lang", choice]] if choice else [])});
globalThis.localStorage = {{ getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) }};
globalThis.window = globalThis;
globalThis.document = {{ getElementById: () => null, documentElement: {{ style: {{ setProperty() {{}} }} }} }};
Object.defineProperty(globalThis, "navigator", {{ value: {{ languages: {json.dumps(langs)} }}, configurable: true }});
let asked = 0;
globalThis.fetch = async () => {{ asked++; return {{ ok: true, text: async () => require("fs").readFileSync("i18n/zh-Hant.json", "utf-8") }}; }};
globalThis.location = {{ reload() {{}} }};
"""
        out = subprocess.run(["node", "-e", head + read("settings.js") + "\n(async () => { await new Promise((r) => setTimeout(r, 5)); const T = tabitLang.T;\n" + script + "\n})();"],
                             capture_output=True, text=True, check=False, cwd=ROOT)
        self.assertEqual(out.returncode, 0, out.stderr[-2000:] or out.stdout)
        return out.stdout

    def test_the_page_follows_the_same_rules_as_the_program(self):
        got = json.loads(self.page("""
const cases = JSON.parse(require("fs").readFileSync("tests/lang_cases.json", "utf-8"));
console.log(JSON.stringify(cases.map(([en]) => [en, T(en)])));""", ["zh-TW", "en"]))
        self.assertEqual(got, json.loads(read("tests/lang_cases.json")))

    def test_the_language_is_picked(self):
        for langs, choice, chinese in [(["zh-TW", "en"], "", True), (["zh-Hant-TW"], "", True), (["ja", "zh-TW", "en"], "", True),
                                       (["en-US", "zh-TW"], "", False), (["fr"], "", False), ([], "", False),
                                       (["zh-TW"], "en", False), (["en-US"], "zh-Hant", True)]:
            says = self.page('console.log(tabitLang.chinese(), asked, T("Save"));', langs, choice)
            self.assertEqual(says.split(), ["true", "1", "儲存"] if chinese else ["false", "0", "Save"], (langs, choice))

    def test_a_tabit_without_the_table_shows_english(self):
        says = self.page('console.log(tabitLang.chinese(), T("Save"));', ["en"])
        self.assertEqual(says.split(), ["false", "Save"])

    def test_every_text_that_is_asked_for_is_in_the_table(self):
        # those of the web pages: test_page_language.py
        missing = []
        for p in WINDOWS:
            src = read(p)
            for raw in re.findall(r'\btr\(\s*("(?:[^"\\]|\\.)*")', src, re.S):
                s = next(rust_texts(raw))
                if s not in self.fixed:
                    missing.append((p, s))
        self.assertEqual(missing, [])

    def test_every_translation_has_its_text(self):
        # a text that was changed in the code would silently show in English
        src = "\n".join(read(p) for p in WINDOWS + SERVER + ["settings.js", "chat.html", "remote.html", "kb.html", "kb.js", "rust/tabit-chat/src/planner.rs", "rust/tabit-chat/src/translate.rs", "rust/tabit-chat/src/manager.rs", "rust/tabit-chat/src/screen_menu.rs", "rust/tabit-chat/src/ask_about.rs", "rust/tabit-gui/src/desk_mac.rs"])
        src = re.sub(r"\\\n\s*", "", src).replace("\\n", "\n").replace('\\"', '"')
        src = re.sub(r"\\u\{([0-9a-fA-F]+)\}", lambda m: chr(int(m.group(1), 16)), src)
        src = html.unescape(re.sub(r"\\u([0-9a-fA-F]{4})", lambda m: chr(int(m.group(1), 16)), src))

        def made(k):  # of parts, in a page
            return any(re.fullmatch(".+".join(map(re.escape, re.split(r"\{\w+\}", k))), line) for text in PAGE_MADE for line in [text, *text.split("\\n")])
        lost = [k for k in self.table if k not in MADE and not all(bit.strip() in src for bit in re.split(r"\{\w+\}", k)) and not made(k)]
        self.assertEqual(lost, [])

    def test_the_words_are_those_of_taiwan(self):
        # the owner's rule: no word that only China uses
        found = []
        for v in self.table.values():
            left = v
            for ok in FINE:
                left = left.replace(ok, "")
            found += [(w, v) for w in CHINA if w in left]
        self.assertEqual(found, [])

    def test_a_button_is_called_by_the_name_it_has(self):
        # "press 「同步」": a button of that name must be there
        known = {re.sub(r"[…。：]$", "", v) for v in self.table.values()} | NAMES

        def begins(name, but):  # a long label is called by its beginning, or its main words
            return any(name in v and v != but and "「" + name not in v for v in self.table.values())
        lost = []
        for v in self.table.values():
            for name in re.findall(r"「([^「」]*)」", v):
                for part in re.split(r" (?:›|→) ", name):
                    if re.sub(r"[…。：]$", "", part) not in known and not re.fullmatch(r"\{\w+\}", part) and not begins(part, v):
                        lost.append((part, v))
        self.assertEqual(lost, [])

    def test_the_words_agree(self):
        # tags are typed with a comma of the keyboard: the example shows that one
        bad = [(k, v) for k, v in self.table.items()
               if re.search(r"[\u4e00-\u9fff][A-Za-z0-9]|[A-Za-z0-9][\u4e00-\u9fff]", re.sub(r"\{\w+\}", "", v).replace("  ", " ")) and "{" not in v
               or re.search(r"[\u4e00-\u9fff][,;?!()]", v) and k != "Tags: one, two" or re.search("您|默認|設置|信息|軟件|程序|登錄|賬", v)]
        self.assertEqual(bad, [])


if __name__ == "__main__":
    unittest.main()
