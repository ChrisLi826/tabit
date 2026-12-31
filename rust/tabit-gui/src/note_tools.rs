//! Pure note helpers ported from Python tabit: file classification, the
//! huge-file guard, Base64 / JSON transforms, Markdown -> HTML, the YAML
//! browser page, find in text, and the closed-notes copy. No GTK here, so
//! every part is unit-tested.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use tabit_core::lang::tr;

/// A file past this many bytes freezes GtkSourceView on open.
pub const NOTE_MAX_OPEN_SIZE: usize = 5_000_000;
/// A single line past this many characters freezes it too.
pub const NOTE_MAX_OPEN_LINE: usize = 20_000;
/// Bytes read to decide text vs binary.
pub const PATH_TEXT_PROBE: usize = 8192;
/// Base64 files past this size are not offered for decoding.
const B64_FILE_MAX: u64 = 50_000_000;

/// Shown rendered rather than as text: WebKit paints all of these.
pub const RENDER_SUFFIXES: &[&str] = &[
    ".html", ".htm", ".xhtml", ".svg", ".pdf", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".ico",
];
/// The rendered ones that are also source you may want to edit.
pub const HTML_SUFFIXES: &[&str] = &[".html", ".htm", ".xhtml", ".svg"];
/// Markdown is written to be read, so it opens as a document.
pub const MARKDOWN_SUFFIXES: &[&str] = &[".md", ".markdown", ".mdown", ".mkd"];

fn has_suffix(path: &str, list: &[&str]) -> bool {
    let low = path.to_lowercase();
    list.iter().any(|s| low.ends_with(s))
}

pub fn is_markdown(path: &str) -> bool {
    has_suffix(path, MARKDOWN_SUFFIXES)
}

/// Whether a click would render this rather than edit it.
pub fn is_browser_page(path: &str) -> bool {
    Path::new(path).is_file() && has_suffix(path, RENDER_SUFFIXES)
}

/// Whether the preview takes the whole tab (a page, a picture, Markdown).
pub fn opens_full_width(path: &str) -> bool {
    is_browser_page(path) || is_markdown(path)
}

/// Whether a rendered file also has source text worth showing.
pub fn has_source(path: &str) -> bool {
    has_suffix(path, HTML_SUFFIXES)
}

/// A rendered file with no text behind it: an image or a PDF.
pub fn is_binary_render(path: &str) -> bool {
    has_suffix(path, RENDER_SUFFIXES) && !has_suffix(path, HTML_SUFFIXES)
}

/// Whether this opens sensibly in a note tab, by looking, not by suffix:
/// a NUL byte means binary, and anything that decodes as UTF-8 is text.
pub fn is_text_file(path: &Path) -> bool {
    let Ok(f) = fs::File::open(path) else {
        return false;
    };
    let mut chunk = Vec::with_capacity(PATH_TEXT_PROBE);
    if f.take(PATH_TEXT_PROBE as u64).read_to_end(&mut chunk).is_err() {
        return false;
    }
    if chunk.contains(&0) {
        return false;
    }
    match std::str::from_utf8(&chunk) {
        Ok(_) => true,
        // a full probe may cut a multi-byte character in half at the end
        Err(e) => chunk.len() >= PATH_TEXT_PROBE && e.valid_up_to() >= chunk.len().saturating_sub(4),
    }
}

/// True when the file is too big or too long-lined for the note editor
/// (Python `_note_file_too_big`). Reads instead of trusting the size:
/// a /proc file reports 0 and reads 15MB.
pub fn file_too_big(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() > NOTE_MAX_OPEN_SIZE as u64 {
        return true;
    }
    let Ok(f) = fs::File::open(path) else {
        return false;
    };
    let mut data = Vec::new();
    if f.take(NOTE_MAX_OPEN_SIZE as u64 + 1).read_to_end(&mut data).is_err() {
        return false;
    }
    if data.len() > NOTE_MAX_OPEN_SIZE {
        return true;
    }
    data.split(|b| *b == b'\n').map(<[u8]>::len).max().unwrap_or(0) > NOTE_MAX_OPEN_LINE
}

/// Whether a transform result must go to a file instead of the editor
/// (Python `_note_replace_range` limits, counted in characters).
pub fn result_too_big(text: &str) -> bool {
    let longest = text.lines().map(|l| l.chars().count()).max().unwrap_or(0);
    longest > NOTE_MAX_OPEN_LINE || text.chars().count() > NOTE_MAX_OPEN_SIZE
}

/// If the whole file is valid Base64, the decoded bytes (Python `_b64_decode_file`).
pub fn b64_decode_file(path: &Path) -> Option<Vec<u8>> {
    use base64::Engine;
    if fs::metadata(path).ok()?.len() > B64_FILE_MAX {
        return None;
    }
    let raw = fs::read(path).ok()?;
    let compact: Vec<u8> = raw.into_iter().filter(|b| !b.is_ascii_whitespace()).collect();
    if compact.is_empty() || !compact.len().is_multiple_of(4) {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(&compact).ok()
}

/// Base64 of the UTF-8 text (Python `_note_b64_encode`).
pub fn b64_encode(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
}

/// Decode Base64 to UTF-8 text the way Python's
/// `base64.b64decode(raw, validate=False).decode("utf-8")` does: characters
/// outside the alphabet are dropped, the data ends at the first padding,
/// and missing padding is an error.
pub fn b64_decode(text: &str) -> Result<String, String> {
    use base64::Engine;
    let kept: String = text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '/' || *c == '=')
        .collect();
    let data_end = kept.find('=').unwrap_or(kept.len());
    let data = &kept[..data_end];
    let pads = kept[data_end..].chars().take_while(|c| *c == '=').count();
    match data.len() % 4 {
        1 => {
            return Err(format!(
                "Invalid base64-encoded string: number of data characters ({}) cannot be 1 more than a multiple of 4",
                data.len()
            ))
        }
        r @ (2 | 3) if pads < 4 - r => return Err("Incorrect padding".to_string()),
        _ => {}
    }
    let need = (4 - data.len() % 4) % 4;
    let padded = format!("{data}{}", "=".repeat(need));
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(padded.as_bytes())
        .map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|e| {
        let pos = e.utf8_error().valid_up_to();
        let byte = e.as_bytes().get(pos).copied().unwrap_or(0);
        format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {pos}: invalid start byte")
    })
}

// ---------------------------------------------------------------- JSON

/// An ordered JSON-like value: keys keep their first position, as in a
/// Python dict. Shared by the JSON formatter and the YAML browser.
#[derive(Debug, Clone, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    /// A whole number, kept as its decimal digits (any size, like Python int).
    Int(String),
    Float(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    /// Insert or replace a key; a repeated key keeps its first position
    /// and takes the last value (Python dict).
    fn obj_set(items: &mut Vec<(String, J)>, key: String, val: J) {
        if let Some(slot) = items.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = val;
        } else {
            items.push((key, val));
        }
    }

    /// Text a JSON object key gets for this value (Python `json.dumps`).
    fn as_key(&self) -> String {
        match self {
            J::Str(s) => s.clone(),
            J::Null => "null".into(),
            J::Bool(b) => b.to_string(),
            J::Int(i) => i.clone(),
            J::Float(f) => py_float_repr(*f),
            J::Arr(_) | J::Obj(_) => {
                let mut out = String::new();
                self.write(&mut out, None, 0, false);
                out
            }
        }
    }

    /// Serialize. `indent` None is compact (`, ` and `: `, Python's
    /// default); Some(n) is pretty. `escape_lt` writes `<` as `<`
    /// so the text is safe inside a `<script>` block.
    pub fn write(&self, out: &mut String, indent: Option<usize>, depth: usize, escape_lt: bool) {
        match self {
            J::Null => out.push_str("null"),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            J::Int(i) => out.push_str(i),
            J::Float(f) => out.push_str(&py_float_json(*f)),
            J::Str(s) => write_json_str(out, s, escape_lt),
            J::Arr(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                        if indent.is_none() {
                            out.push(' ');
                        }
                    }
                    newline_indent(out, indent, depth + 1);
                    v.write(out, indent, depth + 1, escape_lt);
                }
                newline_indent(out, indent, depth);
                out.push(']');
            }
            J::Obj(items) => {
                if items.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                for (i, (k, v)) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                        if indent.is_none() {
                            out.push(' ');
                        }
                    }
                    newline_indent(out, indent, depth + 1);
                    write_json_str(out, k, escape_lt);
                    out.push_str(": ");
                    v.write(out, indent, depth + 1, escape_lt);
                }
                newline_indent(out, indent, depth);
                out.push('}');
            }
        }
    }
}

fn newline_indent(out: &mut String, indent: Option<usize>, depth: usize) {
    if let Some(n) = indent {
        out.push('\n');
        out.push_str(&" ".repeat(n * depth));
    }
}

/// JSON string with `ensure_ascii=False` escaping.
fn write_json_str(out: &mut String, s: &str, escape_lt: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '<' if escape_lt => out.push_str("\\u003c"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Python `repr(float)`: shortest round-trip digits, positional between
/// 1e-4 and 1e16, else `1e+16` style.
pub fn py_float_repr(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if f == 0.0 {
        return if f.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    let sci = format!("{:e}", f); // like "-1.2345e3", shortest digits
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(char::is_ascii_digit).collect();
    let sign = if neg { "-" } else { "" };
    if (-4..16).contains(&exp) {
        let point = exp + 1; // digits before the decimal point
        let s = if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if point as usize >= digits.len() {
            format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
        } else {
            format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
        };
        format!("{sign}{s}")
    } else {
        let m = if digits.len() > 1 {
            format!("{}.{}", &digits[..1], &digits[1..])
        } else {
            digits
        };
        let es = if exp < 0 { "-" } else { "+" };
        format!("{sign}{m}e{es}{:02}", exp.abs())
    }
}

/// `json.dumps` of a float (NaN / Infinity spelled the JSON-ish way).
fn py_float_json(f: f64) -> String {
    if f.is_nan() {
        "NaN".into()
    } else if f.is_infinite() {
        if f > 0.0 { "Infinity".into() } else { "-Infinity".into() }
    } else {
        py_float_repr(f)
    }
}

/// A JSON syntax error in Python's words, with a char offset for the cursor.
#[derive(Debug, PartialEq, Eq)]
pub struct JsonError {
    pub msg: String,
    /// Character offset into the parsed text.
    pub pos: usize,
    pub line: usize,
    pub col: usize,
}

impl std::fmt::Display for JsonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Line {}, col {}: {}", self.line, self.col, self.msg)
    }
}

struct JsonParser<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
}

impl<'a> JsonParser<'a> {
    fn err(&self, msg: &str, byte_pos: usize) -> JsonError {
        let head = &self.s[..byte_pos.min(self.s.len())];
        let pos = head.chars().count();
        let line = head.matches('\n').count() + 1;
        let col = match head.rfind('\n') {
            Some(nl) => head[nl + 1..].chars().count() + 1,
            None => pos + 1,
        };
        JsonError {
            msg: msg.to_string(),
            pos,
            line,
            col,
        }
    }

    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn starts(&self, lit: &str) -> bool {
        self.b[self.i..].starts_with(lit.as_bytes())
    }

    fn value(&mut self, depth: usize) -> Result<J, JsonError> {
        if depth > 2000 {
            return Err(self.err("Too deeply nested", self.i));
        }
        let Some(&c) = self.b.get(self.i) else {
            return Err(self.err("Expecting value", self.i));
        };
        match c {
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            b'"' => Ok(J::Str(self.string()?)),
            b'n' if self.starts("null") => {
                self.i += 4;
                Ok(J::Null)
            }
            b't' if self.starts("true") => {
                self.i += 4;
                Ok(J::Bool(true))
            }
            b'f' if self.starts("false") => {
                self.i += 5;
                Ok(J::Bool(false))
            }
            b'N' if self.starts("NaN") => {
                self.i += 3;
                Ok(J::Float(f64::NAN))
            }
            b'I' if self.starts("Infinity") => {
                self.i += 8;
                Ok(J::Float(f64::INFINITY))
            }
            b'-' if self.starts("-Infinity") => {
                self.i += 9;
                Ok(J::Float(f64::NEG_INFINITY))
            }
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(self.err("Expecting value", self.i)),
        }
    }

    fn number(&mut self) -> Result<J, JsonError> {
        let start = self.i;
        if self.b[self.i] == b'-' {
            self.i += 1;
        }
        match self.b.get(self.i) {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.b.get(self.i), Some(b'0'..=b'9')) {
                    self.i += 1;
                }
            }
            _ => return Err(self.err("Expecting value", start)),
        }
        let mut is_float = false;
        if self.b.get(self.i) == Some(&b'.') && matches!(self.b.get(self.i + 1), Some(b'0'..=b'9')) {
            is_float = true;
            self.i += 1;
            while matches!(self.b.get(self.i), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            let mut j = self.i + 1;
            if matches!(self.b.get(j), Some(b'+' | b'-')) {
                j += 1;
            }
            if matches!(self.b.get(j), Some(b'0'..=b'9')) {
                is_float = true;
                while matches!(self.b.get(j), Some(b'0'..=b'9')) {
                    j += 1;
                }
                self.i = j;
            }
        }
        let lit = &self.s[start..self.i];
        if is_float {
            Ok(J::Float(lit.parse().unwrap_or(f64::NAN)))
        } else if lit == "-0" {
            Ok(J::Int("0".into()))
        } else {
            Ok(J::Int(lit.to_string()))
        }
    }

    fn hex4(&self, at: usize) -> Option<u32> {
        let h = self.s.get(at..at + 4)?;
        if !h.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(h, 16).ok()
    }

    fn string(&mut self) -> Result<String, JsonError> {
        let start = self.i;
        self.i += 1;
        let mut out = String::new();
        loop {
            let Some(&c) = self.b.get(self.i) else {
                return Err(self.err("Unterminated string starting at", start));
            };
            match c {
                b'"' => {
                    self.i += 1;
                    return Ok(out);
                }
                b'\\' => {
                    let Some(&e) = self.b.get(self.i + 1) else {
                        return Err(self.err("Unterminated string starting at", start));
                    };
                    let simple = match e {
                        b'"' => Some('"'),
                        b'\\' => Some('\\'),
                        b'/' => Some('/'),
                        b'b' => Some('\u{8}'),
                        b'f' => Some('\u{c}'),
                        b'n' => Some('\n'),
                        b'r' => Some('\r'),
                        b't' => Some('\t'),
                        _ => None,
                    };
                    if let Some(ch) = simple {
                        out.push(ch);
                        self.i += 2;
                        continue;
                    }
                    if e != b'u' {
                        return Err(self.err("Invalid \\escape", self.i));
                    }
                    let Some(hi) = self.hex4(self.i + 2) else {
                        return Err(self.err("Invalid \\uXXXX escape", self.i + 1));
                    };
                    self.i += 6;
                    let mut cp = hi;
                    if (0xd800..0xdc00).contains(&hi) && self.s[self.i..].starts_with("\\u") {
                        if let Some(lo) = self.hex4(self.i + 2) {
                            if (0xdc00..0xe000).contains(&lo) {
                                cp = 0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00);
                                self.i += 6;
                            }
                        }
                    }
                    out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                }
                c if c < 0x20 => return Err(self.err("Invalid control character at", self.i)),
                _ => {
                    // copy one whole UTF-8 character
                    let rest = &self.s[self.i..];
                    let ch = rest.chars().next().unwrap_or('\u{fffd}');
                    out.push(ch);
                    self.i += ch.len_utf8().max(1);
                }
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<J, JsonError> {
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.b.get(self.i) == Some(&b']') {
            self.i += 1;
            return Ok(J::Arr(items));
        }
        loop {
            self.ws();
            items.push(self.value(depth + 1)?);
            self.ws();
            match self.b.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(J::Arr(items));
                }
                _ => return Err(self.err("Expecting ',' delimiter", self.i)),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<J, JsonError> {
        self.i += 1;
        let mut items: Vec<(String, J)> = Vec::new();
        // key -> position, so a huge object is not quadratic
        let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        self.ws();
        if self.b.get(self.i) == Some(&b'}') {
            self.i += 1;
            return Ok(J::Obj(items));
        }
        loop {
            self.ws();
            if self.b.get(self.i) != Some(&b'"') {
                return Err(self.err("Expecting property name enclosed in double quotes", self.i));
            }
            let key = self.string()?;
            self.ws();
            if self.b.get(self.i) != Some(&b':') {
                return Err(self.err("Expecting ':' delimiter", self.i));
            }
            self.i += 1;
            self.ws();
            let val = self.value(depth + 1)?;
            match index.get(&key) {
                Some(&at) => items[at].1 = val,
                None => {
                    index.insert(key.clone(), items.len());
                    items.push((key, val));
                }
            }
            self.ws();
            match self.b.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(J::Obj(items));
                }
                _ => return Err(self.err("Expecting ',' delimiter", self.i)),
            }
        }
    }
}

/// Parse JSON the way Python's `json.loads` does (key order kept).
pub fn json_parse(text: &str) -> Result<J, JsonError> {
    let mut p = JsonParser {
        s: text,
        b: text.as_bytes(),
        i: 0,
    };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i < p.b.len() {
        return Err(p.err("Extra data", p.i));
    }
    Ok(v)
}

/// Python `_note_json_format`: `json.dumps(json.loads(text), indent=2,
/// ensure_ascii=False)`, keeping a final newline.
pub fn json_format(text: &str) -> Result<String, JsonError> {
    let v = json_parse(text)?;
    let mut out = String::new();
    v.write(&mut out, Some(2), 0, false);
    if text.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

// ---------------------------------------------------------------- Markdown

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// Markdown body as HTML: tables on, and a single newline is a line break
/// (Python-Markdown's `nl2br`). Fenced code is CommonMark already.
pub fn md_body(text: &str) -> String {
    use pulldown_cmark::{html, Event, Options, Parser};
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    let events = Parser::new_ext(text, opts).map(|ev| match ev {
        Event::SoftBreak => Event::HardBreak,
        other => other,
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    out
}

/// Markdown rendered to a dark-themed page (Python `_md_to_html`); a
/// light tabit theme gets the same page in light colours.
pub fn md_to_html(text: &str) -> String {
    themed(&md_page("@@BODY@@")).replacen("@@BODY@@", &md_body(text), 1)
}

/// The note pages' dark colours and their light twins. Swapped in the
/// page's own text, before the note goes in.
const LIGHT_PAGE: &[(&str, &str)] = &[
    ("#101016", "#ffffff"), ("#d5d5df", "#1f2328"), ("#ececf4", "#1f2328"), ("#2c2c38", "#d0d7de"),
    ("#1a1a24", "#f3f4f6"), ("#9a9aa8", "#57606a"), ("#1a1b26", "#ffffff"), ("#15161e", "#f6f8fa"),
    ("#24283b", "#f3f4f6"), ("#414868", "#d0d7de"), ("#c0caf5", "#1f2328"), ("#a9b1d6", "#1f2328"),
    ("#565f89", "#6e7781"), ("#7dcfff", "#0a7ea4"), ("#7aa2f7", "#0969da"), ("#f7768e", "#cf222e"),
    ("#ff9e64", "#bc4c00"), ("#e0af68", "#9a6700"), ("#bb9af7", "#8250df"), ("#9ece6a", "#1a7f37"),
    ("#89ddff", "#0550ae"), ("#2ac3de", "#1b7c83"),
    ("rgba(26, 27, 38, 0.88)", "rgba(255, 255, 255, 0.92)"), ("rgba(65, 72, 104, 0.5)", "rgba(208, 215, 222, 0.8)"),
];

/// A note page as it is on a dark tabit theme, in light colours on a light one.
fn themed(page: &str) -> String {
    if crate::chrome::ui_dark() { page.to_string() } else { light_page(page) }
}

fn light_page(page: &str) -> String {
    LIGHT_PAGE.iter().fold(page.to_string(), |p, (a, b)| p.replace(a, b))
}

fn md_page(body: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html><head><meta charset="utf-8">
<style>
  body {{ background:#101016; color:#d5d5df; font-family:sans-serif;
         padding:16px 22px; line-height:1.55; max-width:52em; }}
  a {{ color:#7aa2f7; }}
  h1,h2,h3,h4 {{ color:#ececf4; border-bottom:1px solid #2c2c38;
                 padding-bottom:.2em; }}
  code, pre {{ background:#1a1a24; border-radius:4px; font-size:.92em; }}
  code {{ padding:.1em .35em; }}
  pre {{ padding:12px; overflow:auto; }}
  pre code {{ padding:0; background:none; }}
  blockquote {{ border-left:3px solid #7aa2f7; margin-left:0;
                padding-left:12px; color:#9a9aa8; }}
  table {{ border-collapse:collapse; }}
  th, td {{ border:1px solid #2c2c38; padding:6px 10px; }}
  hr {{ border:none; border-top:1px solid #2c2c38; }}
  img {{ max-width:100%; }}
</style></head><body>{body}</body></html>"#
    )
}

// ---------------------------------------------------------------- YAML

/// The YAML browser page (Python `_note_render_yaml`), with two
/// placeholders for the data and the key -> line map.
const YAML_BROWSER_HTML: &str = include_str!("yaml_browser.html");

/// That page in the language that was picked.
fn yaml_page() -> String {
    if !tabit_core::lang::is_chinese() {
        return YAML_BROWSER_HTML.into();
    }
    let page = ["🔍 Filter key or value...", "Expand All", "Collapse All", "Copied Path!"].iter().fold(YAML_BROWSER_HTML.to_string(), |p, s| p.replace(s, tr(s)));
    // a Chinese colon has its own space
    let page = ["JSON Parse Error:", "Click to copy path:", "Copied:"].iter().fold(page, |p, s| p.replace(&format!("{s} "), tr(s)));
    ["items", "keys"].iter().fold(page, |p, s| p.replace(&format!("}} {s}<"), &format!("}} {}<", tr(s))))
}

/// First line of each top-level-looking `key:` (Python's line map).
pub fn yaml_line_map(text: &str) -> J {
    let mut items: Vec<(String, J)> = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let st = line.trim();
        if st.is_empty() || st.starts_with('#') || !st.contains(':') {
            continue;
        }
        let kp = st.split(':').next().unwrap_or("").trim().trim_matches(|c| c == '\'' || c == '"');
        if !kp.is_empty() && !kp.starts_with('-') && !items.iter().any(|(k, _)| k == kp) {
            items.push((kp.to_string(), J::Int((idx + 1).to_string())));
        }
    }
    J::Obj(items)
}

/// The YAML browser document for the note text: the tree, or the syntax
/// error box when the text does not parse.
pub fn yaml_browser_doc(text: &str) -> String {
    match yaml_parse(text) {
        Ok(v) => {
            let v = if v == J::Null { J::Obj(Vec::new()) } else { v };
            let mut data = String::new();
            v.write(&mut data, None, 0, true);
            let mut lines = String::new();
            yaml_line_map(text).write(&mut lines, None, 0, true);
            themed(&yaml_page())
                .replacen("@@YAML_DATA@@", &data, 1)
                .replacen("@@YAML_LINES@@", &lines, 1)
        }
        Err(e) => themed(&format!(
            r#"<!DOCTYPE html><html><head><meta charset="utf-8">
<style>
  body {{ background-color: #1a1b26; color: #a9b1d6; font-family: monospace; padding: 16px; }}
  .err-box {{ background: rgba(247, 118, 142, 0.15); border-left: 4px solid #f7768e; color: #f7768e; padding: 12px; border-radius: 4px; white-space: pre-wrap; }}
</style></head><body>
<div class="err-box"><b>{}</b><br><br>@@ERR@@</div>
</body></html>"#,
            tr("YAML Syntax Error:")
        ))
        .replacen("@@ERR@@", &html_escape(&e), 1),
    }
}

/// Resolve a plain YAML scalar the YAML 1.1 way PyYAML's safe loader does.
fn yaml_plain_scalar(s: &str) -> J {
    match s {
        "" | "~" | "null" | "Null" | "NULL" => return J::Null,
        "true" | "True" | "TRUE" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => return J::Bool(true),
        "false" | "False" | "FALSE" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => return J::Bool(false),
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => return J::Float(f64::INFINITY),
        "-.inf" | "-.Inf" | "-.INF" => return J::Float(f64::NEG_INFINITY),
        ".nan" | ".NaN" | ".NAN" => return J::Float(f64::NAN),
        _ => {}
    }
    let (sign, body) = match s.as_bytes()[0] {
        b'-' => ("-", &s[1..]),
        b'+' => ("", &s[1..]),
        _ => ("", s),
    };
    let clean: String = body.chars().filter(|c| *c != '_').collect();
    let to_int = |digits: &str, radix: u32| -> Option<J> {
        if digits.is_empty() {
            return None;
        }
        let n = u128::from_str_radix(digits, radix).ok()?;
        let n = if sign == "-" { format!("-{n}") } else { n.to_string() };
        Some(J::Int(if n == "-0" { "0".into() } else { n }))
    };
    if body.starts_with(|c: char| c.is_ascii_digit()) {
        if let Some(h) = clean.strip_prefix("0x") {
            if let Some(v) = to_int(h, 16) {
                return v;
            }
        } else if let Some(b) = clean.strip_prefix("0b") {
            if let Some(v) = to_int(b, 2) {
                return v;
            }
        } else if clean.len() > 1 && clean.starts_with('0') && clean.bytes().all(|c| (b'0'..=b'7').contains(&c)) {
            if let Some(v) = to_int(&clean[1..], 8) {
                return v;
            }
        } else if clean.bytes().all(|c| c.is_ascii_digit()) {
            if let Some(v) = to_int(&clean, 10) {
                return v;
            }
        }
    }
    // float: [-+]?([0-9][0-9_]*)?\.[0-9_]*([eE][-+][0-9]+)?
    let is_float = {
        let (mant, exp) = match clean.find(['e', 'E']) {
            Some(i) => (&clean[..i], Some(&clean[i + 1..])),
            None => (clean.as_str(), None),
        };
        let exp_ok = exp.is_none_or(|e| {
            let d = e.strip_prefix(['+', '-']);
            d.is_some_and(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()))
        });
        let dot = mant.find('.');
        exp_ok
            && dot.is_some()
            && mant.bytes().filter(|c| *c == b'.').count() == 1
            && mant.bytes().all(|c| c.is_ascii_digit() || c == b'.')
            && mant != "."
            && !mant.starts_with('.')
            || (exp_ok && mant.starts_with('.') && mant.len() > 1 && mant[1..].bytes().all(|c| c.is_ascii_digit()))
    };
    if is_float && body.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        if let Ok(f) = format!("{sign}{clean}").parse::<f64>() {
            return J::Float(f);
        }
    }
    J::Str(s.to_string())
}

/// One logical line of YAML: indent, content without the comment, line number.
#[derive(Debug, Clone)]
struct YLine {
    indent: usize,
    text: String,
    no: usize,
}

/// Cut a trailing ` # comment` that is outside quotes.
fn strip_comment(s: &str) -> &str {
    let mut in_s = false;
    let mut in_d = false;
    let mut prev_space = true;
    for (i, c) in s.char_indices() {
        match c {
            '\'' if !in_d => in_s = !in_s,
            '"' if !in_s => in_d = !in_d,
            '#' if !in_s && !in_d && prev_space => return s[..i].trim_end(),
            _ => {}
        }
        prev_space = c == ' ' || c == '\t';
    }
    s.trim_end()
}

fn yerr(msg: &str, line: usize, col: usize) -> String {
    format!("{msg}\n  in \"<unicode string>\", line {line}, column {col}")
}

/// Find `key: ` outside quotes and flow brackets; the byte index of ':'.
fn find_map_colon(s: &str) -> Option<usize> {
    if s.starts_with('"') || s.starts_with('\'') {
        let q = s.as_bytes()[0];
        let mut i = 1;
        let b = s.as_bytes();
        while i < b.len() {
            if b[i] == b'\\' && q == b'"' {
                i += 2;
                continue;
            }
            if b[i] == q {
                if q == b'\'' && b.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                let rest = &s[i + 1..];
                let off = rest.len() - rest.trim_start().len();
                let j = i + 1 + off;
                return (b.get(j) == Some(&b':') && matches!(b.get(j + 1), None | Some(b' ' | b'\t'))).then_some(j);
            }
            i += 1;
        }
        return None;
    }
    if s.starts_with(['[', '{']) {
        return None;
    }
    let b = s.as_bytes();
    (0..b.len()).find(|&i| b[i] == b':' && matches!(b.get(i + 1), None | Some(b' ' | b'\t')))
}

struct YamlParser {
    lines: Vec<YLine>,
    pos: usize,
    anchors: Vec<(String, J)>,
    raw: Vec<String>,
    /// Whether the text ends with a line break (a block scalar on the last
    /// line gets no final newline otherwise).
    ends_nl: bool,
}

impl YamlParser {
    fn new(text: &str) -> Result<Self, String> {
        let raw: Vec<String> = text.lines().map(str::to_string).collect();
        let mut lines = Vec::new();
        for (i, l) in raw.iter().enumerate() {
            let indent = l.len() - l.trim_start_matches(' ').len();
            let body = &l[indent..];
            if body.is_empty() || body.starts_with('#') {
                continue;
            }
            if indent == 0 && (body == "---" || body.starts_with("--- ")) {
                // a second document after content: PyYAML's safe_load refuses it
                if !lines.is_empty() {
                    return Err(yerr(
                        "expected a single document in the stream\nbut found another document",
                        i + 1,
                        1,
                    ));
                }
                let rest = strip_comment(body[3..].trim_start());
                if !rest.is_empty() {
                    lines.push(YLine {
                        indent: 4,
                        text: rest.to_string(),
                        no: i + 1,
                    });
                }
                continue;
            }
            if indent == 0 && (body == "..." || body.starts_with('%')) {
                continue;
            }
            lines.push(YLine {
                indent,
                text: body.to_string(),
                no: i + 1,
            });
        }
        Ok(Self {
            lines,
            pos: 0,
            anchors: Vec::new(),
            raw,
            ends_nl: text.ends_with('\n'),
        })
    }

    fn peek(&self) -> Option<&YLine> {
        self.lines.get(self.pos)
    }

    /// Parse the block that starts at the current line, at `indent`.
    fn block(&mut self, indent: usize) -> Result<J, String> {
        self.block_p(indent, indent)
    }

    /// `block`, where a scalar may continue on lines deeper than `parent`
    /// (the indent of the key or dash that owns it).
    fn block_p(&mut self, indent: usize, parent: usize) -> Result<J, String> {
        let Some(first) = self.peek().cloned() else {
            return Ok(J::Null);
        };
        let t = strip_comment(&first.text).to_string();
        if t == "-" || t.starts_with("- ") {
            self.sequence(first.indent)
        } else if find_map_colon(&t).is_some() || t.starts_with("? ") {
            self.mapping(first.indent)
        } else {
            let _ = indent;
            self.pos += 1;
            let v = self.inline_value(&t, first.no, first.indent, parent)?;
            if let Some(next) = self.peek() {
                if next.indent > parent && next.indent >= first.indent {
                    return Err(yerr("expected <block end>, but found another value", next.no, next.indent + 1));
                }
            }
            Ok(v)
        }
    }

    fn sequence(&mut self, indent: usize) -> Result<J, String> {
        let mut items = Vec::new();
        while let Some(l) = self.peek().cloned() {
            if l.indent < indent {
                break;
            }
            if l.indent > indent {
                return Err(yerr("expected <block end>, but found '<block sequence start>'", l.no, l.indent + 1));
            }
            let t = strip_comment(&l.text).to_string();
            if !(t == "-" || t.starts_with("- ")) {
                if find_map_colon(&t).is_some() {
                    // "key:" at the parent indent ends this sequence
                    break;
                }
                return Err(yerr("expected <block end>, but found '<scalar>'", l.no, l.indent + 1));
            }
            let rest = t[1..].trim_start().to_string();
            if rest.is_empty() {
                self.pos += 1;
                items.push(self.child_block(indent, true)?);
                continue;
            }
            // "- item" behaves like a block indented to where item starts
            let inner = indent + (t.len() - rest.len());
            self.lines[self.pos] = YLine {
                indent: inner,
                text: rest,
                no: l.no,
            };
            items.push(self.block_p(inner, indent)?);
        }
        Ok(J::Arr(items))
    }

    /// The value of `key:` or `-` with nothing after it: a deeper block,
    /// a sequence at the same indent (for a key), or null.
    fn child_block(&mut self, indent: usize, in_seq: bool) -> Result<J, String> {
        match self.peek() {
            Some(n) if n.indent > indent => {
                let ni = n.indent;
                self.block_p(ni, indent)
            }
            Some(n) if !in_seq && n.indent == indent && (n.text == "-" || n.text.starts_with("- ")) => {
                self.sequence(indent)
            }
            _ => Ok(J::Null),
        }
    }

    fn mapping(&mut self, indent: usize) -> Result<J, String> {
        let mut items: Vec<(String, J)> = Vec::new();
        while let Some(l) = self.peek().cloned() {
            if l.indent < indent {
                break;
            }
            if l.indent > indent {
                return Err(yerr("mapping values are not allowed here", l.no, l.indent + 1));
            }
            let t = strip_comment(&l.text).to_string();
            if t.starts_with("? ") {
                return Err(yerr("complex mapping keys are not supported here", l.no, l.indent + 1));
            }
            if t == "-" || t.starts_with("- ") {
                return Err(yerr("expected <block end>, but found '-'", l.no, l.indent + 1));
            }
            let Some(colon) = find_map_colon(&t) else {
                return Err(yerr(
                    "could not find expected ':'\n  while scanning a simple key",
                    l.no,
                    l.indent + 1,
                ));
            };
            let key_txt = t[..colon].trim_end();
            let key = self.scalar_token(key_txt, l.no, l.indent)?.as_key();
            let rest = t[colon + 1..].trim_start().to_string();
            self.pos += 1;
            let val_col = l.indent + (t.len() - rest.len());
            let val = if rest.is_empty() {
                self.child_block(indent, false)?
            } else if let Some(name) = rest.strip_prefix('&').filter(|r| !r.contains(' ')) {
                // "key: &anchor" with the value in the block below
                let v = self.child_block(indent, false)?;
                self.anchors.push((name.to_string(), v.clone()));
                v
            } else {
                self.inline_value(&rest, l.no, val_col, indent)?
            };
            if key == "<<" {
                // merge key: copy the mapping(s) in without overriding
                let sources = match val {
                    J::Arr(a) => a,
                    v => vec![v],
                };
                for src in sources {
                    if let J::Obj(kv) = src {
                        for (k, v) in kv {
                            if !items.iter().any(|(e, _)| *e == k) {
                                items.push((k, v));
                            }
                        }
                    }
                }
                continue;
            }
            J::obj_set(&mut items, key, val);
        }
        Ok(J::Obj(items))
    }

    /// A value written on the same line as its key or dash, plus any
    /// continuation lines (plain multi-line, block scalar, multi-line flow).
    fn inline_value(&mut self, rest: &str, no: usize, col: usize, parent: usize) -> Result<J, String> {
        let mut rest = rest.to_string();
        let mut anchor = None;
        if let Some(r) = rest.strip_prefix('&') {
            let (name, tail) = r.split_once(' ').unwrap_or((r, ""));
            anchor = Some(name.to_string());
            rest = tail.trim_start().to_string();
        }
        let mut force_str = false;
        if let Some(r) = rest.strip_prefix("!!") {
            let (tag, tail) = r.split_once(' ').unwrap_or((r, ""));
            force_str = tag == "str";
            rest = tail.trim_start().to_string();
        }
        let v = if let Some(name) = rest.strip_prefix('*') {
            match self.anchors.iter().rev().find(|(n, _)| n == name) {
                Some((_, v)) => v.clone(),
                None => return Err(yerr(&format!("found undefined alias '{name}'"), no, col + 1)),
            }
        } else if rest.starts_with('|') || rest.starts_with('>') {
            self.block_scalar(&rest, parent, no)
        } else if rest.starts_with('[') || rest.starts_with('{') {
            let mut flow = rest.clone();
            while !flow_balanced(&flow) {
                match self.peek() {
                    Some(n) if n.indent > parent => {
                        flow.push(' ');
                        flow.push_str(strip_comment(&n.text));
                        self.pos += 1;
                    }
                    _ => break,
                }
            }
            let mut fp = FlowParser {
                s: flow.chars().collect(),
                i: 0,
                no,
                col,
                depth: 0,
            };
            let v = fp.value()?;
            fp.skip_ws();
            if fp.i < fp.s.len() {
                return Err(yerr("expected <block end>, but found ','", no, col + fp.i + 1));
            }
            v
        } else if rest.starts_with('"') || rest.starts_with('\'') {
            self.quoted_multiline(&rest, no, col, parent)?
        } else {
            // plain scalar, maybe folded over deeper lines
            let mut s = rest.clone();
            while let Some(n) = self.peek() {
                if n.indent <= parent {
                    break;
                }
                let nt = strip_comment(&n.text);
                if find_map_colon(nt).is_some() || nt.starts_with("- ") {
                    return Err(yerr("mapping values are not allowed here", n.no, n.indent + 1));
                }
                s.push(' ');
                s.push_str(nt);
                self.pos += 1;
            }
            if force_str {
                J::Str(s)
            } else {
                yaml_plain_scalar(&s)
            }
        };
        let v = match (force_str, v) {
            (true, J::Int(i)) => J::Str(i),
            (true, J::Bool(b)) => J::Str(b.to_string()),
            (_, v) => v,
        };
        if let Some(a) = anchor {
            self.anchors.push((a, v.clone()));
        }
        Ok(v)
    }

    fn quoted_multiline(&mut self, rest: &str, no: usize, col: usize, parent: usize) -> Result<J, String> {
        let mut s = rest.to_string();
        loop {
            let mut fp = FlowParser {
                s: s.chars().collect(),
                i: 0,
                no,
                col,
                depth: 0,
            };
            match fp.quoted() {
                Ok(v) => {
                    fp.skip_ws();
                    if fp.i < fp.s.len() {
                        return Err(yerr("expected <block end>, but found '<scalar>'", no, col + fp.i + 1));
                    }
                    return Ok(v);
                }
                Err(e) => match self.peek() {
                    Some(n) if n.indent > parent || n.text.trim().is_empty() => {
                        s.push(' ');
                        s.push_str(n.text.trim());
                        self.pos += 1;
                    }
                    _ => return Err(e),
                },
            }
        }
    }

    /// `|` literal or `>` folded block scalar, with `-` / `+` chomping.
    /// Reads the raw lines after the header line `no`, so blank lines and
    /// `#` lines inside it stay content.
    fn block_scalar(&mut self, header: &str, parent: usize, no: usize) -> J {
        let literal = header.starts_with('|');
        let chomp = if header.contains('-') {
            '-'
        } else if header.contains('+') {
            '+'
        } else {
            ' '
        };
        let mut body: Vec<String> = Vec::new();
        let mut block_indent = None;
        let mut last_content = no;
        let mut n = no + 1;
        while n <= self.raw.len() {
            let r = &self.raw[n - 1];
            if r.trim().is_empty() {
                body.push(String::new());
                n += 1;
                continue;
            }
            let ind = r.len() - r.trim_start_matches(' ').len();
            if ind <= parent {
                break;
            }
            let bi = *block_indent.get_or_insert(ind);
            if ind < bi {
                break;
            }
            body.push(r[bi..].to_string());
            last_content = n;
            n += 1;
        }
        while self.peek().is_some_and(|l| l.no <= last_content) {
            self.pos += 1;
        }
        let mut trail = 0;
        while body.last().is_some_and(String::is_empty) {
            body.pop();
            trail += 1;
        }
        if body.is_empty() {
            return J::Str(String::new());
        }
        let mut out = if literal {
            body.join("\n")
        } else {
            // fold: a single break between two plain lines is a space;
            // breaks around a more-indented line and blank lines stay
            let mut s = String::new();
            let mut prev_more: Option<bool> = None;
            let mut blanks = 0;
            for line in &body {
                if line.is_empty() {
                    blanks += 1;
                    continue;
                }
                let more = line.starts_with([' ', '\t']);
                match prev_more {
                    None => s.push_str(&"\n".repeat(blanks)),
                    Some(pm) if pm || more => s.push_str(&"\n".repeat(blanks + 1)),
                    Some(_) if blanks > 0 => s.push_str(&"\n".repeat(blanks)),
                    Some(_) => s.push(' '),
                }
                s.push_str(line);
                prev_more = Some(more);
                blanks = 0;
            }
            s
        };
        let at_eof = last_content == self.raw.len() && !self.ends_nl;
        match chomp {
            '-' => {}
            _ if at_eof => {}
            '+' => {
                out.push('\n');
                out.push_str(&"\n".repeat(trail));
            }
            _ => out.push('\n'),
        }
        J::Str(out)
    }
}

fn flow_balanced(s: &str) -> bool {
    let mut depth = 0i32;
    let mut in_s = false;
    let mut in_d = false;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            esc = false;
            continue;
        }
        match c {
            '\\' if in_d => esc = true,
            '\'' if !in_d => in_s = !in_s,
            '"' if !in_s => in_d = !in_d,
            '[' | '{' if !in_s && !in_d => depth += 1,
            ']' | '}' if !in_s && !in_d => depth -= 1,
            _ => {}
        }
    }
    depth <= 0 && !in_s && !in_d
}

/// Flow collections and quoted scalars on one (joined) line.
struct FlowParser {
    s: Vec<char>,
    i: usize,
    no: usize,
    col: usize,
    depth: usize,
}

impl FlowParser {
    fn err(&self, msg: &str) -> String {
        yerr(msg, self.no, self.col + self.i + 1)
    }

    fn skip_ws(&mut self) {
        while self.i < self.s.len() && (self.s[self.i] == ' ' || self.s[self.i] == '\t') {
            self.i += 1;
        }
    }

    fn value(&mut self) -> Result<J, String> {
        // a deep "[[[[..." must not overflow the stack and abort the app
        if self.depth > 500 {
            return Err(self.err("flow collection is nested too deeply"));
        }
        self.depth += 1;
        let v = self.value_inner();
        self.depth -= 1;
        v
    }

    fn value_inner(&mut self) -> Result<J, String> {
        self.skip_ws();
        match self.s.get(self.i) {
            Some('[') => {
                self.i += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    match self.s.get(self.i) {
                        Some(']') => {
                            self.i += 1;
                            return Ok(J::Arr(items));
                        }
                        None => return Err(self.err("expected ',' or ']', but got <stream end>")),
                        _ => {}
                    }
                    let v = self.value()?;
                    // "[a: b]" is a one-pair mapping in a sequence
                    self.skip_ws();
                    let v = if self.s.get(self.i) == Some(&':') {
                        self.i += 1;
                        let val = self.value()?;
                        J::Obj(vec![(v.as_key(), val)])
                    } else {
                        v
                    };
                    items.push(v);
                    self.skip_ws();
                    match self.s.get(self.i) {
                        Some(',') => self.i += 1,
                        Some(']') => {}
                        _ => return Err(self.err("did not find expected ',' or ']'")),
                    }
                }
            }
            Some('{') => {
                self.i += 1;
                let mut items: Vec<(String, J)> = Vec::new();
                loop {
                    self.skip_ws();
                    match self.s.get(self.i) {
                        Some('}') => {
                            self.i += 1;
                            return Ok(J::Obj(items));
                        }
                        None => return Err(self.err("expected ',' or '}', but got <stream end>")),
                        _ => {}
                    }
                    let k = self.value()?.as_key();
                    self.skip_ws();
                    let v = if self.s.get(self.i) == Some(&':') {
                        self.i += 1;
                        self.skip_ws();
                        if matches!(self.s.get(self.i), Some(',') | Some('}')) {
                            J::Null
                        } else {
                            self.value()?
                        }
                    } else {
                        J::Null
                    };
                    J::obj_set(&mut items, k, v);
                    self.skip_ws();
                    match self.s.get(self.i) {
                        Some(',') => self.i += 1,
                        Some('}') => {}
                        _ => return Err(self.err("did not find expected ',' or '}'")),
                    }
                }
            }
            Some('"') | Some('\'') => self.quoted(),
            Some(_) => {
                let start = self.i;
                while let Some(&c) = self.s.get(self.i) {
                    if c == ',' || c == ']' || c == '}' {
                        break;
                    }
                    if c == ':' && matches!(self.s.get(self.i + 1), None | Some(' ') | Some(',') | Some(']') | Some('}')) {
                        break;
                    }
                    self.i += 1;
                }
                let txt: String = self.s[start..self.i].iter().collect();
                Ok(yaml_plain_scalar(txt.trim()))
            }
            None => Ok(J::Null),
        }
    }

    fn quoted(&mut self) -> Result<J, String> {
        let q = self.s[self.i];
        let start = self.i;
        self.i += 1;
        let mut out = String::new();
        while let Some(&c) = self.s.get(self.i) {
            if c == q {
                if q == '\'' && self.s.get(self.i + 1) == Some(&'\'') {
                    out.push('\'');
                    self.i += 2;
                    continue;
                }
                self.i += 1;
                return Ok(J::Str(out));
            }
            if c == '\\' && q == '"' {
                let e = self.s.get(self.i + 1).copied().unwrap_or(' ');
                self.i += 2;
                let hex = |p: &mut Self, n: usize| -> Option<char> {
                    let h: String = p.s.get(p.i..p.i + n)?.iter().collect();
                    p.i += n;
                    char::from_u32(u32::from_str_radix(&h, 16).ok()?)
                };
                let ch = match e {
                    'n' => '\n',
                    't' | '\t' => '\t',
                    'r' => '\r',
                    '0' => '\0',
                    'a' => '\u{7}',
                    'b' => '\u{8}',
                    'e' => '\u{1b}',
                    'f' => '\u{c}',
                    'v' => '\u{b}',
                    ' ' => ' ',
                    '/' => '/',
                    '"' => '"',
                    '\\' => '\\',
                    'N' => '\u{85}',
                    '_' => '\u{a0}',
                    'x' => hex(self, 2).ok_or_else(|| self.err("expected escape sequence of 2 hexadecimal numbers"))?,
                    'u' => hex(self, 4).ok_or_else(|| self.err("expected escape sequence of 4 hexadecimal numbers"))?,
                    'U' => hex(self, 8).ok_or_else(|| self.err("expected escape sequence of 8 hexadecimal numbers"))?,
                    other => {
                        self.i -= 1;
                        return Err(self.err(&format!(
                            "while parsing a quoted scalar\nfound unknown escape character '{other}'"
                        )));
                    }
                };
                out.push(ch);
                continue;
            }
            out.push(c);
            self.i += 1;
        }
        self.i = start;
        Err(self.err("while scanning a quoted scalar\nfound unexpected end of stream"))
    }
}

impl YamlParser {
    /// A mapping key: plain or quoted scalar.
    fn scalar_token(&mut self, txt: &str, no: usize, col: usize) -> Result<J, String> {
        if txt.starts_with('"') || txt.starts_with('\'') {
            let mut fp = FlowParser {
                s: txt.chars().collect(),
                i: 0,
                no,
                col,
                depth: 0,
            };
            return fp.quoted();
        }
        Ok(yaml_plain_scalar(txt))
    }
}

/// Parse the block-style YAML subset that notes hold (block mappings and
/// sequences, plain / quoted / block scalars, one-line or multi-line flow
/// collections, anchors, aliases and `<<` merges) into an ordered tree,
/// resolving scalars as PyYAML's safe loader does. Not supported: complex
/// `? ` keys, multiple documents, and most tags. Errors read like PyYAML.
pub fn yaml_parse(text: &str) -> Result<J, String> {
    let mut p = YamlParser::new(text)?;
    if p.lines.is_empty() {
        return Ok(J::Null);
    }
    let indent = p.lines[0].indent;
    let v = p.block(indent)?;
    if let Some(l) = p.peek() {
        return Err(yerr("expected '<document start>', but found '<block mapping start>'", l.no, l.indent + 1));
    }
    Ok(v)
}

// ---------------------------------------------------------------- find

/// Find `needle` in `hay`, ignoring case, wrapping around. Offsets are in
/// characters, as GtkTextBuffer counts them. Forward searches from
/// `sel_end` (the end of the current match); backward finds the last match
/// that starts before `sel_start`. Returns (start, end).
#[cfg(test)]
pub fn find_match(hay: &str, needle: &str, sel_start: usize, sel_end: usize, forward: bool) -> Option<(usize, usize)> {
    find_match_opts(hay, needle, sel_start, sel_end, forward, false, false)
}

/// Every match of the needle as char offsets (Python's search context
/// with Match Case / Whole Word).
pub fn all_matches(hay: &str, needle: &str, match_case: bool, whole_word: bool) -> Vec<(usize, usize)> {
    let fold = |c: char| if match_case { c } else { c.to_lowercase().next().unwrap_or(c) };
    let h: Vec<char> = hay.chars().map(fold).collect();
    let n: Vec<char> = needle.chars().map(fold).collect();
    if n.is_empty() || n.len() > h.len() {
        return Vec::new();
    }
    let word = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric() || *c == '_');
    (0..=h.len() - n.len())
        .filter(|&i| h[i..i + n.len()] == n[..])
        .filter(|&i| !whole_word || (!word(i.checked_sub(1).and_then(|j| h.get(j))) && !word(h.get(i + n.len()))))
        .map(|i| (i, i + n.len()))
        .collect()
}

/// `find_match` with Match Case and Whole Word.
pub fn find_match_opts(
    hay: &str,
    needle: &str,
    sel_start: usize,
    sel_end: usize,
    forward: bool,
    match_case: bool,
    whole_word: bool,
) -> Option<(usize, usize)> {
    let all = all_matches(hay, needle, match_case, whole_word);
    if forward {
        all.iter().find(|m| m.0 >= sel_end).or(all.first()).copied()
    } else {
        all.iter().rev().find(|m| m.0 < sel_start).or(all.last()).copied()
    }
}


// ---------------------------------------------------------------- closed notes

/// Local time as `%Y-%m-%d-%H%M%S`.
fn local_stamp() -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut tm) };
    format!(
        "{:04}-{:02}-{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// File name a closed note's copy gets: runs of non-word characters
/// become `_`, at most 80 characters (Python `_keep_closed_note`).
pub fn closed_note_name(file_path: Option<&Path>) -> String {
    let base = file_path
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "untitled".into());
    let mut out = String::new();
    let mut in_bad = false;
    for c in base.chars() {
        if c.is_alphanumeric() || c == '_' || c == '.' || c == '-' {
            out.push(c);
            in_bad = false;
        } else if !in_bad {
            out.push('_');
            in_bad = true;
        }
    }
    out.chars().take(80).collect()
}

/// Write a note's unsaved text into `dir` (0700) as a new 0600 file
/// before the note closes; the copy's path.
pub fn keep_closed_note(dir: &Path, file_path: Option<&Path>, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let name = closed_note_name(file_path);
    let stamp = local_stamp();
    for n in 0..100 {
        let path = if n == 0 {
            dir.join(format!("{stamp}-{name}"))
        } else {
            dir.join(format!("{stamp}-{n}-{name}"))
        };
        match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
            Ok(mut f) => {
                f.write_all(text.as_bytes())?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(format!("no free name in {}", dir.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(label: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "tabit-notetools-{label}-{}-{}",
            std::process::id(),
            crate::session::generate_tab_id()
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn base64_round_trip_and_python_errors() {
        assert_eq!(b64_encode("héllo"), "aMOpbGxv");
        assert_eq!(b64_decode("aMOp\nbGxv").unwrap(), "héllo");
        // characters outside the alphabet are dropped, like validate=False
        assert_eq!(b64_decode("aGk=!!").unwrap(), "hi");
        assert_eq!(b64_decode("aGk").unwrap_err(), "Incorrect padding");
        assert!(b64_decode("a").unwrap_err().contains("cannot be 1 more than a multiple of 4"));
        assert!(b64_decode("/w==").unwrap_err().starts_with("'utf-8' codec can't decode byte 0xff"));
    }

    #[test]
    fn json_format_keeps_order_and_matches_python() {
        let out = json_format("{\"b\": 1, \"a\": [1.50, true, null, \"é\\n\"], \"e\": {}, \"f\": []}\n").unwrap();
        assert_eq!(
            out,
            "{\n  \"b\": 1,\n  \"a\": [\n    1.5,\n    true,\n    null,\n    \"é\\n\"\n  ],\n  \"e\": {},\n  \"f\": []\n}\n"
        );
        // a repeated key keeps its first place and the last value
        assert_eq!(json_format("{\"a\":1,\"b\":2,\"a\":3}").unwrap(), "{\n  \"a\": 3,\n  \"b\": 2\n}");
        assert_eq!(json_format("1E2").unwrap(), "100.0");
        assert_eq!(json_format("-0").unwrap(), "0");
        assert_eq!(json_format("1e16").unwrap(), "1e+16");
        assert_eq!(json_format("0.0001").unwrap(), "0.0001");
        assert_eq!(json_format("0.00001").unwrap(), "1e-05");
        assert_eq!(json_format("\"\\ud83d\\ude00\"").unwrap(), "\"😀\"");
    }

    #[test]
    fn json_errors_carry_python_line_col_and_char_offset() {
        let e = json_parse("{\n  \"é\": 1,\n  oops\n}").unwrap_err();
        assert_eq!(e.msg, "Expecting property name enclosed in double quotes");
        assert_eq!((e.line, e.col, e.pos), (3, 3, 14));
        assert_eq!(e.to_string(), "Line 3, col 3: Expecting property name enclosed in double quotes");
        assert_eq!(json_parse("[1 2]").unwrap_err().msg, "Expecting ',' delimiter");
        assert_eq!(json_parse("{} x").unwrap_err().msg, "Extra data");
        assert_eq!(json_parse("").unwrap_err().msg, "Expecting value");
        assert_eq!(json_parse("\"abc").unwrap_err().msg, "Unterminated string starting at");
    }

    #[test]
    fn light_note_preview_has_no_dark_colours() {
        let doc = light_page(&md_page("<p>x</p>"));
        assert!(doc.contains("background:#ffffff") && doc.contains("color:#1f2328"));
        for dark in ["#101016", "#d5d5df", "#2c2c38", "#1a1a24", "#9a9aa8", "#ececf4"] {
            assert!(!doc.contains(dark), "{dark} left");
        }
        let yaml = light_page(YAML_BROWSER_HTML);
        for dark in ["#1a1b26", "#15161e", "#24283b", "#c0caf5", "#a9b1d6", "rgba(26, 27, 38"] {
            assert!(!yaml.contains(dark), "yaml {dark} left");
        }
    }

    #[test]
    fn markdown_renders_tables_fences_and_line_breaks() {
        let h = md_body("# T\n\na\nb\n\n| x | y |\n|---|---|\n| 1 | 2 |\n\n```\ncode <x>\n```\n");
        assert!(h.contains("<h1>T</h1>"));
        assert!(h.contains("a<br />\nb"), "{h}");
        assert!(h.contains("<table>"));
        assert!(h.contains("<pre><code>code &lt;x&gt;"));
        let doc = md_to_html("hi");
        assert!(doc.starts_with("<!DOCTYPE html>") && doc.contains("background:#101016"));
    }

    #[test]
    fn yaml_block_subset_parses_like_pyyaml() {
        let y = "# top\nname: tabit\nversion: 3\nratio: 0.5\non: yes\nnothing:\nlist:\n  - a\n  - 0x1f\n  - {k: v, n: [1, 2]}\nnested:\n  deep:\n    x: 'it''s'\n    y: \"tab\\tq\"\nseq_same:\n- p\n- q: 1\n  r: 2\ntext: |\n  line1\n  line2\nfold: >-\n  a\n  b\nbase: &b {u: 1}\nuse:\n  <<: *b\n  w: 2\n";
        let v = yaml_parse(y).unwrap();
        let mut s = String::new();
        v.write(&mut s, None, 0, false);
        assert_eq!(
            s,
            r#"{"name": "tabit", "version": 3, "ratio": 0.5, "true": true, "nothing": null, "list": ["a", 31, {"k": "v", "n": [1, 2]}], "nested": {"deep": {"x": "it's", "y": "tab\tq"}}, "seq_same": ["p", {"q": 1, "r": 2}], "text": "line1\nline2\n", "fold": "a b", "base": {"u": 1}, "use": {"u": 1, "w": 2}}"#
        );
        assert_eq!(yaml_parse("").unwrap(), J::Null);
        assert_eq!(yaml_parse("- 1\n- -2.5e+3\n- ~\n").unwrap(), J::Arr(vec![J::Int("1".into()), J::Float(-2500.0), J::Null]));
    }

    #[test]
    fn yaml_errors_and_browser_page() {
        let e = yaml_parse("a: 1\n  b: 2\n").unwrap_err();
        assert!(e.contains("line 2"), "{e}");
        assert!(yaml_parse("a: [1, 2\n").is_err());
        assert!(yaml_parse("a: 1\n---\nb: 2\n").unwrap_err().contains("single document"));
        assert!(yaml_parse(&format!("a: {}", "[".repeat(5000))).is_err());
        let page = yaml_browser_doc("k: \"</script>\"\nn: 1\n");
        assert!(page.contains(r#"{"k": "\u003c/script>", "n": 1}"#), "{page}");
        assert!(page.contains(r#"{"k": 1, "n": 2}"#));
        assert!(!page.contains("@@YAML_"));
        assert!(page.contains("function renderTree"));
        let bad = yaml_browser_doc("a: 1\n  b: <2\n");
        assert!(bad.contains("YAML Syntax Error") && !bad.contains("<2"));
    }

    #[test]
    fn find_wraps_both_ways_and_ignores_case() {
        let t = "Foo bar FOO baz foo";
        // from the start
        assert_eq!(find_match(t, "foo", 0, 0, true), Some((0, 3)));
        // next after the first match (insert mark at its end)
        assert_eq!(find_match(t, "foo", 0, 3, true), Some((8, 11)));
        // wraps from the last match to the first
        assert_eq!(find_match(t, "foo", 16, 19, true), Some((0, 3)));
        // previous from the second match finds the first
        assert_eq!(find_match(t, "foo", 8, 11, false), Some((0, 3)));
        // previous from the first wraps to the last
        assert_eq!(find_match(t, "foo", 0, 3, false), Some((16, 19)));
        assert_eq!(find_match(t, "zzz", 0, 0, true), None);
        assert_eq!(find_match("中文ABC", "abc", 0, 0, true), Some((2, 5)));
        assert_eq!(find_match("ab", "", 0, 0, true), None);
    }

    #[test]
    fn huge_file_guard_and_text_probe() {
        let d = tmp("guard");
        let small = d.join("a.txt");
        fs::write(&small, "hello\nworld\n").unwrap();
        assert!(!file_too_big(&small));
        assert!(is_text_file(&small));
        let long = d.join("long.txt");
        fs::write(&long, "x".repeat(NOTE_MAX_OPEN_LINE + 1)).unwrap();
        assert!(file_too_big(&long));
        let big = d.join("big.txt");
        fs::write(&big, "y\n".repeat(NOTE_MAX_OPEN_SIZE / 2 + 1)).unwrap();
        assert!(file_too_big(&big));
        let bin = d.join("b.bin");
        fs::write(&bin, b"ab\0cd").unwrap();
        assert!(!is_text_file(&bin));
        assert!(!file_too_big(&d.join("missing")));
        // base64 file detection
        let b64 = d.join("x.b64");
        fs::write(&b64, "aGVs\nbG8=\n").unwrap();
        assert_eq!(b64_decode_file(&b64).unwrap(), b"hello");
        assert!(b64_decode_file(&small).is_none());
        assert!(result_too_big(&"z".repeat(NOTE_MAX_OPEN_LINE + 1)));
        assert!(!result_too_big("short\nlines"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn suffix_classes_follow_python() {
        assert!(is_binary_render("/x/a.PNG") && !is_binary_render("/x/a.svg"));
        assert!(has_source("/x/a.html") && !has_source("/x/a.pdf"));
        assert!(is_markdown("/x/README.md") && opens_full_width("/x/README.md"));
        assert!(!is_browser_page("/no/such/file.html"));
    }

    #[test]
    fn closed_note_copy_is_private_and_never_overwrites() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("closed").join("closed-notes");
        assert_eq!(closed_note_name(Some(Path::new("/a/my note (1).md"))), "my_note_1_.md");
        assert_eq!(closed_note_name(None), "untitled");
        let a = keep_closed_note(&d, Some(Path::new("/a/n.md")), "one").unwrap();
        let b = keep_closed_note(&d, Some(Path::new("/a/n.md")), "two").unwrap();
        assert_ne!(a, b);
        assert_eq!(fs::read_to_string(&a).unwrap(), "one");
        assert_eq!(fs::read_to_string(&b).unwrap(), "two");
        assert_eq!(fs::metadata(&a).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        let _ = fs::remove_dir_all(d.parent().unwrap());
    }
}
