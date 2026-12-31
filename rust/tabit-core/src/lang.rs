//! tabit's texts in Traditional Chinese. The English text stays in the code
//! and is the key of `i18n/zh-Hant.json`, which this program holds and also
//! serves to the web pages (`settings.js` has the same rules as here). A text
//! is changed only where it is shown: what the code compares or stores stays
//! English, and a text that is not in the table is shown as it is.
//!
//! A key may have places: "Deleted {n} files ({size})." fits any text of that
//! shape. `{n}` is a number, `{word}` holds no space, `{file}` and `{files}`
//! end with the sentence, any other takes what is there. What stands in a place
//! is changed too ("switching to {what}"), but not in those of `named`: a tab
//! called "Open" keeps its name.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// The table, as the web pages get it too.
pub const ZH_HANT: &str = include_str!("../../../i18n/zh-Hant.json");

enum Bit {
    Text(&'static str),
    Place(&'static str),
}

struct Shape {
    key: Vec<Bit>,
    zh: Vec<Bit>,
    /// how much of the key is text: the closest shape wins
    text: usize,
    name: &'static str,
}

struct Table {
    exact: HashMap<&'static str, &'static str>,
    shapes: Vec<Shape>,
}

fn bits(s: &'static str) -> Vec<Bit> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(a) = rest.find('{') {
        let Some(b) = rest[a..].find('}') else { break };
        if a > 0 {
            out.push(Bit::Text(&rest[..a]));
        }
        out.push(Bit::Place(&rest[a + 1..a + b]));
        rest = &rest[a + b + 1..];
    }
    if !rest.is_empty() {
        out.push(Bit::Text(rest));
    }
    out
}

fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| {
        let all: HashMap<String, String> = serde_json::from_str(ZH_HANT).unwrap_or_default();
        let mut t = Table { exact: HashMap::new(), shapes: Vec::new() };
        for (k, v) in all {
            // kept as long as the program runs
            let (k, v): (&'static str, &'static str) = (Box::leak(k.into_boxed_str()), Box::leak(v.into_boxed_str()));
            let key = bits(k);
            if key.iter().any(|b| matches!(b, Bit::Place(_))) {
                let text = key.iter().map(|b| if let Bit::Text(s) = b { s.chars().count() } else { 0 }).sum();
                t.shapes.push(Shape { key, zh: bits(v), text, name: k });
            } else {
                t.exact.insert(k, v);
            }
        }
        t.shapes.sort_by_key(|s| (std::cmp::Reverse(s.text), s.name));
        t
    })
}

/// A place for what a person or a program has named, or typed: shown as it is.
fn named(place: &str) -> bool {
    matches!(place, "name" | "names" | "title" | "text" | "file" | "files" | "dir" | "path" | "user" | "tabs" | "repo" | "url" | "command" | "cli" | "tool" | "editor" | "packages" | "key")
}

/// What a place may hold.
fn fits(place: &str, s: &str) -> bool {
    match place {
        _ if s.is_empty() => false,
        "n" => s.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ','),
        "word" => !s.contains(char::is_whitespace),
        "file" | "files" => !s.contains(". "),
        _ => true,
    }
}

/// What stands in the places of `key`, when `s` has its shape.
fn places<'a>(key: &[Bit], s: &'a str) -> Option<Vec<(&'static str, &'a str)>> {
    let mut out = Vec::new();
    let mut rest = s;
    let mut open: Option<&'static str> = None;
    for (i, b) in key.iter().enumerate() {
        match b {
            Bit::Place(p) => open = Some(p),
            Bit::Text(t) => {
                let at = match open {
                    None => rest.starts_with(t).then_some(0)?,
                    // the last text of the key ends the whole
                    Some(_) if i + 1 == key.len() => rest.ends_with(t).then(|| rest.len() - t.len())?,
                    Some(_) => rest.find(t)?,
                };
                if let Some(p) = open.take() {
                    out.push((p, &rest[..at]));
                }
                rest = &rest[at + t.len()..];
            }
        }
    }
    match open {
        Some(p) => out.push((p, rest)),
        None if !rest.is_empty() => return None,
        None => {}
    }
    out.iter().all(|(p, v)| fits(p, v)).then_some(out)
}

fn is_han(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

/// `b` after `a`, with a space between Chinese and Latin or a number.
fn join(a: &mut String, b: &str) {
    if let (Some(x), Some(y)) = (a.chars().last(), b.chars().next()) {
        if (is_han(x) && y.is_ascii_alphanumeric()) || (x.is_ascii_alphanumeric() && is_han(y)) {
            a.push(' ');
        }
    }
    a.push_str(b);
}

/// One text as a whole, or None when the table does not have it.
fn whole(s: &str) -> Option<String> {
    let t = table();
    if let Some(v) = t.exact.get(s) {
        return Some((*v).to_string());
    }
    t.shapes.iter().find_map(|shape| {
        let got = places(&shape.key, s)?;
        let mut out = String::new();
        for b in &shape.zh {
            match b {
                Bit::Text(x) => join(&mut out, x),
                Bit::Place(p) => {
                    let v = got.iter().find(|(q, _)| q == p).map_or("", |(_, v)| v);
                    if named(p) {
                        join(&mut out, v);
                    } else {
                        join(&mut out, &chinese(v));
                    }
                }
            }
        }
        Some(out)
    })
}

/// `s` in Chinese as far as the table goes: the whole, else line by line,
/// else sentence by sentence.
fn chinese(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    if let Some(v) = whole(s) {
        return v;
    }
    if s.contains('\n') {
        return s.split('\n').map(chinese).collect::<Vec<_>>().join("\n");
    }
    // where a sentence ends: ". " or "? "
    let ends: Vec<usize> = s.char_indices().filter(|(i, c)| *c == ' ' && s[..*i].ends_with(['.', '?'])).map(|(i, _)| i).collect();
    let mut out = String::new();
    let mut from = 0;
    while from < s.len() {
        let stops = || ends.iter().copied().chain([s.len()]).filter(|e| *e > from);
        let hit = stops().rev().find_map(|e| whole(&s[from..e]).map(|v| (v, e)));
        let (piece, end) = hit.unwrap_or_else(|| {
            let e = stops().next().unwrap_or(s.len());
            (s[from..e].to_string(), e)
        });
        if from > 0 && !out.ends_with(['。', '？', '：']) {
            out.push(' ');
        }
        out.push_str(&piece);
        from = (end + 1).min(s.len()).max(end);
        if end == s.len() {
            break;
        }
    }
    out
}

static ON: AtomicBool = AtomicBool::new(false);

/// Which language tabit shows from now on.
pub fn show_chinese(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

pub fn is_chinese() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Go by the setting `ui_lang` from now on.
pub fn follow(choice: &str) {
    static LANGS: OnceLock<Vec<String>> = OnceLock::new();
    show_chinese(wants_chinese(choice, LANGS.get_or_init(system_langs)));
}

/// The same, by the settings file: for a program that has not read it.
pub fn follow_settings() {
    let raw = std::fs::read_to_string(crate::config::config_dir().join("settings.json")).unwrap_or_default();
    let all: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    follow(all.get("ui_lang").and_then(|v| v.as_str()).unwrap_or(""));
}

/// A fixed text in the language that was picked.
pub fn tr(s: &'static str) -> &'static str {
    if !is_chinese() {
        return s;
    }
    table().exact.get(s).copied().unwrap_or(s)
}

/// A text that was put together, or that came from elsewhere, the same way.
pub fn trf(s: impl AsRef<str>) -> String {
    let s = s.as_ref();
    if is_chinese() {
        chinese(s)
    } else {
        s.to_string()
    }
}

/// The same for a reader whose language is not the window's: a page that tabit
/// writes whole, for the browser's `Accept-Language`.
pub fn for_reader(accept: &str, s: &str) -> String {
    let langs: Vec<String> = accept.split(',').map(|l| l.split(';').next().unwrap_or("").trim().to_string()).collect();
    if wants_chinese("", &langs) { chinese(s) } else { s.to_string() }
}

/// Whether tabit shows in Chinese. `choice` is the setting `ui_lang`:
/// "en", "zh-Hant", or nothing for the computer's own language, of which
/// `langs` are the wishes, first one first ("zh_TW", "zh-Hant-TW", "en_US").
pub fn wants_chinese(choice: &str, langs: &[String]) -> bool {
    match choice {
        "zh-Hant" => true,
        "en" => false,
        // the first one that is here: Simplified Chinese reads this better than English
        _ => langs.iter().map(|l| l.to_lowercase()).find(|l| l.starts_with("zh") || l.starts_with("en")).is_some_and(|l| l.starts_with("zh")),
    }
}

/// The languages of this computer, the most wanted first, as gettext reads
/// them; on a Mac those of System Settings, as an app gets no such variables.
pub fn system_langs() -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/bin/defaults").args(["read", "-g", "AppleLanguages"]).output();
        let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let got: Vec<String> = text.lines().map(|l| l.trim_matches(|c: char| !c.is_ascii_alphanumeric()).to_string()).filter(|l| !l.is_empty()).collect();
        if !got.is_empty() {
            return got;
        }
    }
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let main = var("LC_ALL").or_else(|| var("LC_MESSAGES")).or_else(|| var("LANG")).unwrap_or_default();
    // gettext: with the C locale, LANGUAGE does not count
    let plain = matches!(main.split('.').next().unwrap_or(""), "" | "C" | "POSIX");
    let mut out: Vec<String> = if plain { Vec::new() } else { var("LANGUAGE").map(|l| l.split(':').map(str::to_string).collect()).unwrap_or_default() };
    out.push(main);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same cases run in the page's own code (tests/test_settings_language.py).
    #[test]
    fn texts_become_chinese_as_the_cases_say() {
        let cases: Vec<(String, String)> = serde_json::from_str(include_str!("../../../tests/lang_cases.json")).unwrap();
        assert!(cases.len() > 20);
        for (en, zh) in cases {
            assert_eq!(chinese(&en), zh, "{en}");
        }
    }

    #[test]
    fn every_place_of_a_translation_is_in_its_key() {
        let all: HashMap<String, String> = serde_json::from_str(ZH_HANT).unwrap();
        for (k, v) in all {
            let names = |s: &str| bits(Box::leak(s.to_string().into_boxed_str())).iter().filter_map(|b| if let Bit::Place(p) = b { Some(*p) } else { None }).collect::<Vec<_>>();
            let have = names(&k);
            assert!(names(&v).iter().all(|p| have.contains(p)), "{k}");
            // two places side by side cannot be told apart
            assert!(!k.contains("}{"), "{k}");
        }
    }

    #[test]
    fn the_language_is_picked() {
        let l = |s: &str| s.split(':').map(str::to_string).collect::<Vec<_>>();
        assert!(wants_chinese("", &l("zh_TW:zh:en_US:en:en_US.UTF-8")));
        assert!(wants_chinese("", &l("ja_JP:zh_TW:en")));
        assert!(!wants_chinese("", &l("en_US.UTF-8")));
        assert!(!wants_chinese("", &l("en-US:zh-Hant-TW")));
        assert!(!wants_chinese("", &[]));
        assert_eq!(for_reader("zh-TW,zh;q=0.9,en;q=0.8", "Close"), "關閉");
        assert_eq!(for_reader("en-US,en;q=0.9,zh-TW;q=0.8", "Close"), "Close");
        assert_eq!(for_reader("", "Close"), "Close");
        assert!(!wants_chinese("en", &l("zh_TW")));
        assert!(wants_chinese("zh-Hant", &l("en_US")));
    }

    #[test]
    fn english_stays_as_it_is() {
        // the one test that turns the switch: it ends where it began
        assert_eq!((tr("Save"), trf("Deleted 3 files (2 KB).").as_str()), ("Save", "Deleted 3 files (2 KB)."));
    }
}
