//! Terminal links, right-click menu and file drops (Python
//! `_on_term_button`, `_term_link_at_event`, `_open_path`,
//! `_on_term_drag_data_received`).
//!
//! Ctrl+click opens the link under the pointer (plain click stays
//! selection and focus). Right-click shows Open Link / Open Path, Open in
//! Browser, Copy Link / Copy Path, Copy, Paste, Select All and Record Log.
//! Files dropped from a file manager paste as shell-quoted paths.

use crate::note_tools::{file_too_big, is_browser_page, is_markdown, is_text_file};
use libc::c_void;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tabit_core::lang::tr;
use tabit_vte::events::{connect_drag_data_received, connect_event, connect_void, idle_add};
use tabit_vte::gtk::{
    clipboard_set_text, cstr, drag_dest_set_uri_list, event_button, event_type, filename_from_uri,
    gtk_drag_finish, gtk_menu_item_new_with_label, gtk_menu_new, gtk_menu_popup_at_pointer,
    gtk_menu_shell_append, gtk_separator_menu_item_new, gtk_widget_destroy, gtk_widget_grab_focus,
    gtk_widget_set_sensitive, gtk_widget_show_all, selection_uris, GDK_BUTTON_PRESS, GDK_CONTROL_MASK,
};
use tabit_vte::VteTerminal;

/// Sentence punctuation that may trail a URL or a path in prose.
pub const TERM_URL_TRAILING: &[char] = &['.', ',', ';', ':', '!', '?'];
/// How many line folds a rejoined path may cross.
pub const PATH_REJOIN_LINES: usize = 3;

/// Drop punctuation a sentence left on the end of a URL.
pub fn strip_url_tail(url: &str) -> Option<String> {
    if url.is_empty() {
        return None;
    }
    let t = url.trim_end_matches(TERM_URL_TRAILING);
    Some(if t.is_empty() { url } else { t }.to_string())
}

/// Expand a leading `~` to $HOME.
fn expand_user(p: &str) -> String {
    if p == "~" || p.starts_with("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{home}{}", &p[1..]);
        }
    }
    p.to_string()
}

/// `/a/b.c:42` -> (`/a/b.c`, 42). A real file wins over the split, and the
/// tail is a line number only when what is left is a text file (so
/// `/dev/ttyUSB0:115200` stays a baud rate, never a note).
pub fn split_path_line(raw: &str) -> (String, u32) {
    if Path::new(&expand_user(raw)).exists() {
        return (raw.to_string(), 0);
    }
    let Some(colon) = raw.rfind(':') else {
        return (raw.to_string(), 0);
    };
    let digits = &raw[colon + 1..];
    if digits.is_empty() || digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return (raw.to_string(), 0);
    }
    let base = &raw[..colon];
    let head = PathBuf::from(expand_user(base));
    if !(head.is_file() && is_text_file(&head)) {
        return (raw.to_string(), 0);
    }
    (base.to_string(), digits.parse().unwrap_or(0))
}

/// Make a path absolute and lexically clean, like Python `os.path.abspath`.
fn abspath(p: &str) -> PathBuf {
    let joined = if p.starts_with('/') {
        PathBuf::from(p)
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(p)
    };
    let mut out = PathBuf::from("/");
    for comp in joined.components() {
        match comp {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(c) => out.push(c),
            _ => {}
        }
    }
    out
}

/// Terminal text -> (path, line), or None when no such file exists. A file
/// may really end in a dot, so the exact text wins; the trim only catches
/// the period a sentence left on a path.
pub fn resolve_term_path(raw: &str) -> Option<(PathBuf, u32)> {
    let (path, line) = split_path_line(raw);
    let path = abspath(&expand_user(&path));
    if path.exists() {
        return Some((path, line));
    }
    let s = path.to_string_lossy();
    let trimmed = s.trim_end_matches(TERM_URL_TRAILING);
    if trimmed == s || !Path::new(trimmed).exists() {
        return None;
    }
    Some((PathBuf::from(trimmed), line))
}

/// Match `(/?)[ \t]*\n[ \t]*([/A-Za-z0-9._+@~-]+)` at the start of `tail`:
/// what a fold leaves behind. Returns (text to append, bytes consumed).
fn path_tail(tail: &str) -> Option<(String, usize)> {
    let b = tail.as_bytes();
    let mut i = 0;
    let slash = b.first() == Some(&b'/');
    if slash {
        i += 1;
    }
    while matches!(b.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    if b.get(i) != Some(&b'\n') {
        return None;
    }
    i += 1;
    while matches!(b.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    let start = i;
    while let Some(&c) = b.get(i) {
        if c.is_ascii_alphanumeric() || b"/._+@~-".contains(&c) {
            i += 1;
        } else {
            break;
        }
    }
    if i == start {
        return None;
    }
    let mut piece = String::new();
    if slash {
        piece.push('/');
    }
    piece.push_str(&tail[start..i]);
    Some((piece, i))
}

/// Put back a path an app split over lines (Python `_rejoin_wrapped_n`):
/// the joined path and how many line breaks it crossed, or (raw, 0).
pub fn rejoin_wrapped_n(screen: &str, raw: &str, exists: impl Fn(&str) -> bool) -> (String, usize) {
    if raw.is_empty() {
        return (raw.to_string(), 0);
    }
    let mut from = 0;
    while let Some(off) = screen[from..].find(raw) {
        let at = from + off;
        let mut joined = raw.to_string();
        let mut tail = &screen[at + raw.len()..];
        for step in 1..=PATH_REJOIN_LINES {
            let Some((piece, used)) = path_tail(tail) else {
                break;
            };
            joined.push_str(&piece);
            tail = &tail[used..];
            if exists(&joined) {
                return (joined, step);
            }
        }
        // step one character on, staying on a char boundary
        from = at + raw.chars().next().map_or(1, char::len_utf8);
    }
    (raw.to_string(), 0)
}

/// Rejoin a path match with the screen text (Python `_rejoin_path_n`). A
/// fold that landed on a slash leaves a real directory behind, so only a
/// file is worth trading it for.
pub fn rejoin_path(screen: &str, raw: &str) -> String {
    let got = resolve_term_path(raw);
    if got.as_ref().is_some_and(|(p, _)| p.is_file()) {
        return raw.to_string();
    }
    let want_file = got.is_some();
    rejoin_wrapped_n(screen, raw, |cand| match resolve_term_path(cand) {
        Some((p, _)) => p.is_file() || !want_file,
        None => false,
    })
    .0
}

/// Python `shlex.quote`.
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    let safe = s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b));
    if safe {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// Text a drop of `uris` pastes: the quoted local paths, space separated.
pub fn drop_text(uris: &[String], to_path: impl Fn(&str) -> Option<String>) -> String {
    uris.iter()
        .filter_map(|u| to_path(u))
        .map(|p| shlex_quote(&p))
        .collect::<Vec<_>>()
        .join(" ")
}

/// What opening a terminal path means (Python `_open_path`).
#[derive(Debug, PartialEq, Eq)]
pub enum PathOpen {
    /// A note tab. `read`: open with the preview on (a page, a picture,
    /// Markdown). `line`: put the cursor there (0 = none).
    Note { path: String, line: u32, read: bool },
    /// Text, but too big or too long-lined for the note editor.
    BigFile(String),
    /// Anything else goes to the desktop's own handler.
    Desktop(String),
}

/// Decide how a terminal path opens; None when nothing is there.
pub fn decide_open(raw: &str, has_webkit: bool) -> Option<PathOpen> {
    let (path, line) = resolve_term_path(raw)?;
    let ps = path.to_string_lossy().into_owned();
    let render = has_webkit && is_browser_page(&ps);
    let reading = render || (has_webkit && is_markdown(&ps));
    let text = path.is_file() && is_text_file(&path);
    if render || (text && !file_too_big(&path)) {
        let line = if render { 0 } else { line };
        return Some(PathOpen::Note { path: ps, line, read: reading });
    }
    if text {
        return Some(PathOpen::BigFile(ps));
    }
    Some(PathOpen::Desktop(ps))
}

/// Link under the pointer as (target, is_path). OSC 8 names its own
/// target, so it is always a URI and keeps its trailing punctuation.
pub fn link_at_event(term: &VteTerminal, event: *mut c_void) -> Option<(String, bool)> {
    if let Some(uri) = term.hyperlink_check_event(event) {
        return Some((uri, false));
    }
    let (text, tag) = term.match_check_event(event)?;
    if tag >= 0 && tag == term.path_tag() {
        return Some((rejoin_path(&term.screen_text(), &text), true));
    }
    strip_url_tail(&text).map(|u| (u, false))
}

/// Handler that opens a path from terminal text: (target, in_browser).
pub type PathOpener = Rc<dyn Fn(&str, bool)>;

fn open_target(target: &str, is_path: bool, open_path: &PathOpener) {
    if is_path {
        open_path(target, false);
    } else {
        tabit_vte::gtk::open_uri(target);
    }
}

fn menu_item(menu: *mut c_void, label: &str, on_activate: impl FnMut() + 'static) -> *mut c_void {
    let cs = cstr(label);
    let item = unsafe { gtk_menu_item_new_with_label(cs.as_ptr()) };
    connect_void(item, "activate", on_activate);
    unsafe { gtk_menu_shell_append(menu, item) };
    item
}

/// Wire Ctrl+click links, the right-click menu and file drops into `term`.
/// Closures hold only a Weak, so the terminal can still be freed.
pub fn attach(term: &Rc<VteTerminal>, open_path: PathOpener) {
    let widget = term.as_ptr();
    let weak = Rc::downgrade(term);
    connect_event(widget, "button-press-event", move |ev| {
        // a double click repeats BUTTON_PRESS first; only act on that one
        if event_type(ev) != GDK_BUTTON_PRESS {
            return false;
        }
        let Some(t) = weak.upgrade() else {
            return false;
        };
        let (btn, state) = event_button(ev);
        if btn == 1 && state & GDK_CONTROL_MASK != 0 {
            // plain click stays selection and focus, so links take Ctrl
            return match link_at_event(&t, ev) {
                Some((target, is_path)) => {
                    open_target(&target, is_path, &open_path);
                    true
                }
                None => false,
            };
        }
        if btn != 3 {
            return false;
        }
        show_menu(&t, ev, &open_path);
        true
    });

    drag_dest_set_uri_list(widget);
    let weak_drop = Rc::downgrade(term);
    connect_drag_data_received(widget, move |ctx, sel, time| {
        let uris = selection_uris(sel);
        if let Some(t) = weak_drop.upgrade() {
            let text = drop_text(&uris, filename_from_uri);
            if !text.is_empty() {
                t.feed_child(text.as_bytes());
                unsafe { gtk_widget_grab_focus(t.as_ptr()) };
            }
        }
        if !ctx.is_null() {
            unsafe { gtk_drag_finish(ctx, 1, 0, time) };
        }
    });
}

fn show_menu(term: &Rc<VteTerminal>, ev: *mut c_void, open_path: &PathOpener) {
    let menu = unsafe { gtk_menu_new() };
    if let Some((target, is_path)) = link_at_event(term, ev) {
        let (t1, op1) = (target.clone(), Rc::clone(open_path));
        menu_item(menu, if is_path { tr("Open Path") } else { tr("Open Link") }, move || {
            open_target(&t1, is_path, &op1);
        });
        let page = is_path
            && resolve_term_path(&target).is_some_and(|(p, _)| is_browser_page(&p.to_string_lossy()));
        if page {
            let (t2, op2) = (target.clone(), Rc::clone(open_path));
            menu_item(menu, tr("Open in Browser"), move || op2(&t2, true));
        }
        menu_item(menu, if is_path { tr("Copy Path") } else { tr("Copy Link") }, move || {
            clipboard_set_text(&target);
        });
        unsafe { gtk_menu_shell_append(menu, gtk_separator_menu_item_new()) };
    }
    let w = Rc::downgrade(term);
    let copy = menu_item(menu, tr("Copy"), move || {
        if let Some(t) = w.upgrade() {
            t.copy_clipboard();
        }
    });
    unsafe { gtk_widget_set_sensitive(copy, i32::from(term.has_selection())) };
    let w = Rc::downgrade(term);
    menu_item(menu, tr("Paste"), move || {
        if let Some(t) = w.upgrade() {
            t.paste_clipboard();
        }
    });
    let w = Rc::downgrade(term);
    menu_item(menu, tr("Select All"), move || {
        if let Some(t) = w.upgrade() {
            t.select_all();
        }
    });
    // Record Log, for a terminal of a tab
    if let Some(rc) = crate::chrome::app_rc() {
        if let Ok(app) = rc.try_borrow() {
            if let Some(id) = app.tab_of_terminal(term) {
                crate::reclog::append_menu(&app, menu, &id);
            }
        }
    }
    // Free the menu once it closes. "deactivate" comes before the chosen
    // item's "activate", so destroy it from idle, after that handler.
    let menu_addr = menu as usize;
    let mut freed = false;
    connect_void(menu, "deactivate", move || {
        if !std::mem::replace(&mut freed, true) {
            idle_add(move || unsafe { gtk_widget_destroy(menu_addr as *mut c_void) });
        }
    });
    unsafe {
        gtk_widget_show_all(menu);
        gtk_menu_popup_at_pointer(menu, ev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmp(label: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "tabit-termmenu-{label}-{}-{}",
            std::process::id(),
            crate::session::generate_tab_id()
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn url_tail_strip_keeps_a_bare_punctuation_url() {
        assert_eq!(strip_url_tail("https://a.b/c.").as_deref(), Some("https://a.b/c"));
        assert_eq!(strip_url_tail("https://a.b/c?!,").as_deref(), Some("https://a.b/c"));
        assert_eq!(strip_url_tail("...").as_deref(), Some("..."));
        assert_eq!(strip_url_tail(""), None);
    }

    #[test]
    fn path_line_split_and_resolve_follow_python() {
        let d = tmp("resolve");
        let f = d.join("main.rs");
        fs::write(&f, "fn main() {}\n").unwrap();
        let fs_ = f.to_string_lossy().to_string();
        assert_eq!(split_path_line(&format!("{fs_}:42")), (fs_.clone(), 42));
        // a non-text file keeps its :number (a baud rate, not a line)
        let bin = d.join("tty");
        fs::write(&bin, b"\0\0").unwrap();
        let bs = bin.to_string_lossy().to_string();
        assert_eq!(split_path_line(&format!("{bs}:115200")), (format!("{bs}:115200"), 0));
        // a sentence period is trimmed only when the exact text is missing
        assert_eq!(resolve_term_path(&format!("{fs_}.")), Some((f.clone(), 0)));
        assert_eq!(resolve_term_path(&format!("{fs_}:7")), Some((f.clone(), 7)));
        assert_eq!(resolve_term_path("/no/such/tabit/file"), None);
        // `..` is a real directory and resolves lexically
        let up = format!("{}/sub/../main.rs", d.display());
        assert_eq!(resolve_term_path(&up), Some((f.clone(), 0)));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn folded_path_rejoins_only_into_a_real_file() {
        let d = tmp("rejoin");
        fs::create_dir_all(d.join("scratchpad")).unwrap();
        let f = d.join("scratchpad/fig3.png");
        fs::write(&f, b"x").unwrap();
        let head = format!("{}/scratchpad", d.display());
        // the fold landed on the slash: `.../scratchpad` is a real dir
        let screen = format!("saved to {head}/   \n    fig3.png and done");
        assert_eq!(rejoin_path(&screen, &head), f.to_string_lossy());
        // a fold mid-name leaves nothing real; any real path is better
        let cut = format!("{}/scratchpad/fi", d.display());
        let screen2 = format!("{cut}\ng3.png");
        assert_eq!(rejoin_path(&screen2, &cut), f.to_string_lossy());
        // `ERROR in /etc/hosts` then `retry` keeps meaning /etc/hosts
        assert_eq!(rejoin_wrapped_n("ERROR in /etc\nhosts", "/etc", |_| false), ("/etc".to_string(), 0));
        let (j, n) = rejoin_wrapped_n("x /a/b\nc/\nd.txt", "/a/b", |p| p == "/a/bc/d.txt");
        assert_eq!((j.as_str(), n), ("/a/bc/d.txt", 2));
        // CJK around the match never splits a character
        assert_eq!(rejoin_wrapped_n("文件:/a 文件:/a", "/a", |_| false).1, 0);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn shlex_quote_and_drop_text_match_python() {
        assert_eq!(shlex_quote(""), "''");
        assert_eq!(shlex_quote("/home/u/a.txt"), "/home/u/a.txt");
        assert_eq!(shlex_quote("/tmp/my file"), "'/tmp/my file'");
        assert_eq!(shlex_quote("it's"), "'it'\"'\"'s'");
        assert_eq!(shlex_quote("文件"), "'文件'");
        let uris = vec!["file:///tmp/a%20b".to_string(), "https://x.y/".to_string(), "file:///c".to_string()];
        let conv = |u: &str| u.strip_prefix("file://").map(|p| p.replace("%20", " "));
        assert_eq!(drop_text(&uris, conv), "'/tmp/a b' /c");
    }

    #[test]
    fn open_decision_matches_python_open_path() {
        let d = tmp("open");
        let txt = d.join("notes.txt");
        fs::write(&txt, "hi\n").unwrap();
        let md = d.join("README.md");
        fs::write(&md, "# hi\n").unwrap();
        let png = d.join("a.png");
        fs::write(&png, b"\x89PNG\0").unwrap();
        let big = d.join("big.log");
        fs::write(&big, "z".repeat(crate::note_tools::NOTE_MAX_OPEN_LINE + 5)).unwrap();
        let s = |p: &PathBuf| p.to_string_lossy().to_string();
        assert_eq!(
            decide_open(&format!("{}:3", s(&txt)), true),
            Some(PathOpen::Note { path: s(&txt), line: 3, read: false })
        );
        assert_eq!(decide_open(&s(&md), true), Some(PathOpen::Note { path: s(&md), line: 0, read: true }));
        assert_eq!(decide_open(&s(&md), false), Some(PathOpen::Note { path: s(&md), line: 0, read: false }));
        assert_eq!(decide_open(&s(&png), true), Some(PathOpen::Note { path: s(&png), line: 0, read: true }));
        assert_eq!(decide_open(&s(&png), false), Some(PathOpen::Desktop(s(&png))));
        assert_eq!(decide_open(&s(&big), true), Some(PathOpen::BigFile(s(&big))));
        assert_eq!(decide_open(&s(&d), true), Some(PathOpen::Desktop(s(&d))));
        assert_eq!(decide_open("/no/such/thing", true), None);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn link_patterns_compile_in_vte_pcre2() {
        // VTE's PCRE2 takes the lookbehinds the Rust regex crate cannot
        assert!(tabit_vte::match_regex_compiles(tabit_vte::TERM_URL_PATTERN));
        assert!(tabit_vte::match_regex_compiles(tabit_vte::TERM_PATH_PATTERN));
        assert!(!tabit_vte::match_regex_compiles("(unclosed"));
    }
}
