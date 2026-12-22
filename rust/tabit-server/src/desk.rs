//! The desktop view (`/api/desk/*`): see this computer's whole screen and
//! send it taps, scrolls, text and keys from the phone. Here: what the routes
//! check and the key tables. The bridge does the X and GTK work.

use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// What a bridge without the desktop view says.
pub const NOT_HERE: &str = "the desktop view is not in this build";
pub const FRAME_MIN_W: i32 = 320;
pub const FRAME_DEFAULT_W: i32 = 960;
pub const TYPE_MAX_CHARS: usize = 500;

pub const XK_SPACE: u32 = 0x20;
pub const XK_RETURN: u32 = 0xff0d;
pub const XK_TAB: u32 = 0xff09;
pub const XK_INSERT: u32 = 0xff63;
pub const XK_SHIFT_L: u32 = 0xffe1;
pub const XK_CONTROL_L: u32 = 0xffe3;
pub const XK_ALT_L: u32 = 0xffe9;
pub const XK_SUPER_L: u32 = 0xffeb;

/// One input for the screen. x and y are fractions of the screen (0..1).
#[derive(Clone)]
pub enum DeskInput {
    Tap { x: f64, y: f64, button: u32, count: u32 },
    Scroll { x: f64, y: f64, dy: i32 },
    /// Typed text can be a password: never log it. `hidden`: the page's eye
    /// is closed, so it most likely is one.
    Type { text: String, hidden: bool },
    /// The key's keysym and the modifier keysyms held around it.
    Key { keysym: u32, mods: Vec<u32> },
}

impl std::fmt::Debug for DeskInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tap { x, y, button, count } => write!(f, "Tap({x}, {y}, button {button}, count {count})"),
            Self::Scroll { x, y, dy } => write!(f, "Scroll({x}, {y}, dy {dy})"),
            // the text itself stays out
            Self::Type { text, .. } => write!(f, "Type({} chars)", text.chars().count()),
            Self::Key { keysym, mods } => write!(f, "Key({keysym:#x}, mods {mods:x?})"),
        }
    }
}

/// One whole-screen picture: the JPEG and the screen size in device pixels.
pub struct DeskFrame {
    pub jpeg: Vec<u8>,
    pub screen_w: i32,
    pub screen_h: i32,
}

/// The `w` of a frame request: 960 when not given, at least 320 (a page
/// that measures before layout sends 0). The bridge clamps it to the screen
/// width, which only it knows. None when it is not a number.
pub fn frame_width(asked: Option<&str>) -> Option<i32> {
    match asked {
        None | Some("") => Some(FRAME_DEFAULT_W),
        Some(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|w| w.is_finite())
            .map(|w| w.round().clamp(f64::from(FRAME_MIN_W), 100_000.0) as i32),
    }
}

/// The width a picture is scaled to: `asked`, no wider than the screen.
pub fn clamp_width(asked: i32, screen_w: i32) -> i32 {
    asked.max(FRAME_MIN_W).min(screen_w).max(1)
}

/// A fraction of the screen (0..1) to a pixel inside it.
pub fn frac_to_px(f: f64, size: i32) -> i32 {
    if size <= 0 {
        return 0;
    }
    let px = (f.clamp(0.0, 1.0) * f64::from(size)).floor() as i32;
    px.clamp(0, size - 1)
}

/// A short hex name of a picture: two equal pictures have the same one.
pub fn frame_hash(jpeg: &[u8]) -> String {
    let mut h = DefaultHasher::new();
    jpeg.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// The keysym that types `c`, None for a control character.
pub fn char_keysym(c: char) -> Option<u32> {
    let cp = c as u32;
    match cp {
        0x0a => Some(XK_RETURN),
        0x09 => Some(XK_TAB),
        0x20..=0x7e | 0xa0..=0xff => Some(cp),
        0x00..=0x1f | 0x7f..=0x9f => None,
        _ => Some(0x0100_0000 | cp),
    }
}

/// Whether the input method `name` (`ibus engine`) can turn typed letters
/// into something else: any but a plain keyboard layout ("xkb:us::eng").
/// Its own Chinese / English switch (Shift) cannot be asked.
pub fn ime_takes_letters(name: &str) -> bool {
    !name.is_empty() && !name.starts_with("xkb:")
}

/// A key name of `/api/desk/key` to its keysym and the modifiers it needs
/// (`ime` is Super+space, the GNOME input-source switch).
pub fn key_keysym(name: &str) -> Option<(u32, Vec<u32>)> {
    let sym = match name {
        "enter" => XK_RETURN,
        "tab" => XK_TAB,
        "esc" => 0xff1b,
        "backspace" => 0xff08,
        "delete" => 0xffff,
        "up" => 0xff52,
        "down" => 0xff54,
        "left" => 0xff51,
        "right" => 0xff53,
        "home" => 0xff50,
        "end" => 0xff57,
        "pgup" => 0xff55,
        "pgdn" => 0xff56,
        "space" => XK_SPACE,
        "ime" => return Some((XK_SPACE, vec![XK_SUPER_L])),
        _ => {
            let mut it = name.chars();
            match (it.next(), it.next()) {
                (Some(c), None) if (' '..='~').contains(&c) => c as u32,
                _ => return None,
            }
        }
    };
    Some((sym, Vec::new()))
}

pub fn mod_keysym(name: &str) -> Option<u32> {
    match name {
        "ctrl" => Some(XK_CONTROL_L),
        "alt" => Some(XK_ALT_L),
        "shift" => Some(XK_SHIFT_L),
        "super" => Some(XK_SUPER_L),
        _ => None,
    }
}

fn fraction(body: &Value, k: &str) -> Result<f64, String> {
    body.get(k)
        .and_then(Value::as_f64)
        .filter(|f| (0.0..=1.0).contains(f))
        .ok_or_else(|| format!("{k} must be a number from 0 to 1"))
}

/// A whole number from `lo` to `hi`, `dflt` when not given.
fn whole(body: &Value, k: &str, dflt: i64, lo: i64, hi: i64) -> Result<i64, String> {
    match body.get(k) {
        None | Some(Value::Null) => Ok(dflt),
        Some(v) => v
            .as_i64()
            .filter(|n| (lo..=hi).contains(n))
            .ok_or_else(|| format!("{k} must be a whole number from {lo} to {hi}")),
    }
}

/// The body of `POST /api/desk/<op>` (tap, scroll, type, key) checked. The
/// error is for a 400 and never holds the typed text.
pub fn parse_input(op: &str, body: &Value) -> Result<DeskInput, String> {
    match op {
        "tap" => {
            let (x, y) = (fraction(body, "x")?, fraction(body, "y")?);
            let button = whole(body, "button", 1, 1, 3)?;
            if button == 2 {
                return Err("button must be 1 or 3".into());
            }
            let count = whole(body, "count", 1, 1, 2)?;
            Ok(DeskInput::Tap { x, y, button: button as u32, count: count as u32 })
        }
        "scroll" => {
            let (x, y) = (fraction(body, "x")?, fraction(body, "y")?);
            let dy = whole(body, "dy", 0, -10, 10)?;
            Ok(DeskInput::Scroll { x, y, dy: dy as i32 })
        }
        "type" => {
            let text = body.get("text").and_then(Value::as_str).ok_or("text must be a string")?;
            if text.is_empty() {
                return Err("write something first".into());
            }
            if text.chars().count() > TYPE_MAX_CHARS {
                return Err(format!("at most {TYPE_MAX_CHARS} characters at a time"));
            }
            let hidden = body.get("hidden").and_then(Value::as_bool).unwrap_or(false);
            Ok(DeskInput::Type { text: text.to_string(), hidden })
        }
        "key" => {
            let name = body.get("key").and_then(Value::as_str).unwrap_or("");
            let (keysym, mut mods) = key_keysym(name).ok_or("unknown key")?;
            let names = match body.get("mods") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(a)) => a.clone(),
                Some(_) => return Err("mods must be a list".into()),
            };
            for m in &names {
                let sym = m.as_str().and_then(mod_keysym).ok_or("mods can be ctrl, alt, shift and super")?;
                if !mods.contains(&sym) {
                    mods.push(sym);
                }
            }
            Ok(DeskInput::Key { keysym, mods })
        }
        _ => Err("unknown desk action".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frame_width_has_a_default_and_a_floor() {
        assert_eq!(frame_width(None), Some(960));
        assert_eq!(frame_width(Some("")), Some(960));
        assert_eq!(frame_width(Some("100")), Some(320));
        assert_eq!(frame_width(Some("1280")), Some(1280));
        assert_eq!(frame_width(Some("1000.6")), Some(1001));
        assert_eq!(frame_width(Some("-5")), Some(320));
        assert_eq!(frame_width(Some("0")), Some(320));
        assert_eq!(frame_width(Some("abc")), None);
        assert_eq!(frame_width(Some("inf")), None);
        assert_eq!(frame_width(Some("NaN")), None);
    }

    #[test]
    fn frame_width_is_clamped_to_the_screen() {
        assert_eq!(clamp_width(960, 1920), 960);
        assert_eq!(clamp_width(5000, 1920), 1920);
        assert_eq!(clamp_width(100, 1920), 320);
        // a screen narrower than the floor gives its own width
        assert_eq!(clamp_width(960, 200), 200);
    }

    #[test]
    fn fractions_become_pixels_inside_the_screen() {
        assert_eq!(frac_to_px(0.0, 1920), 0);
        assert_eq!(frac_to_px(0.5, 1920), 960);
        assert_eq!(frac_to_px(1.0, 1920), 1919);
        assert_eq!(frac_to_px(0.99999, 1080), 1079);
        assert_eq!(frac_to_px(-3.0, 1080), 0);
        assert_eq!(frac_to_px(7.0, 1080), 1079);
        assert_eq!(frac_to_px(f64::NAN, 1080), 0);
        assert_eq!(frac_to_px(0.5, 0), 0);
    }

    #[test]
    fn chars_map_to_keysyms() {
        assert_eq!(char_keysym('a'), Some(0x61));
        assert_eq!(char_keysym('~'), Some(0x7e));
        assert_eq!(char_keysym(' '), Some(0x20));
        assert_eq!(char_keysym('é'), Some(0xe9));
        assert_eq!(char_keysym('\n'), Some(XK_RETURN));
        assert_eq!(char_keysym('\t'), Some(XK_TAB));
        assert_eq!(char_keysym('€'), Some(0x0100_20ac));
        assert_eq!(char_keysym('中'), Some(0x0100_4e2d));
        assert_eq!(char_keysym('\r'), None);
        assert_eq!(char_keysym('\x1b'), None);
        assert_eq!(char_keysym('\u{85}'), None);
    }

    #[test]
    fn key_names_map_to_keysyms() {
        assert_eq!(key_keysym("enter"), Some((0xff0d, vec![])));
        assert_eq!(key_keysym("esc"), Some((0xff1b, vec![])));
        assert_eq!(key_keysym("pgdn"), Some((0xff56, vec![])));
        assert_eq!(key_keysym("ime"), Some((XK_SPACE, vec![XK_SUPER_L])));
        assert_eq!(key_keysym("a"), Some((0x61, vec![])));
        assert_eq!(key_keysym("A"), Some((0x41, vec![])));
        assert_eq!(key_keysym(" "), Some((0x20, vec![])));
        assert_eq!(key_keysym("ab"), None);
        assert_eq!(key_keysym("é"), None);
        assert_eq!(key_keysym("\n"), None);
        assert_eq!(key_keysym(""), None);
        assert_eq!(key_keysym("F1"), None);
        assert_eq!(mod_keysym("ctrl"), Some(XK_CONTROL_L));
        assert_eq!(mod_keysym("meta"), None);
    }

    #[test]
    fn input_bodies_are_checked() {
        let ok = |op: &str, b: Value| parse_input(op, &b).is_ok();
        assert!(ok("tap", json!({"x": 0.5, "y": 0})));
        assert!(ok("tap", json!({"x": 1, "y": 1, "button": 3, "count": 2})));
        assert!(!ok("tap", json!({"x": 1.5, "y": 0})));
        assert!(!ok("tap", json!({"x": "0.5", "y": 0})));
        assert!(!ok("tap", json!({"y": 0})));
        assert!(!ok("tap", json!({"x": 0, "y": 0, "button": 2})));
        assert!(!ok("tap", json!({"x": 0, "y": 0, "button": 4})));
        assert!(!ok("tap", json!({"x": 0, "y": 0, "count": 3})));
        assert!(ok("scroll", json!({"x": 0.1, "y": 0.2, "dy": -10})));
        assert!(!ok("scroll", json!({"x": 0.1, "y": 0.2, "dy": 11})));
        assert!(!ok("scroll", json!({"x": 0.1, "y": 0.2, "dy": 1.5})));
        assert!(ok("type", json!({"text": "x".repeat(500)})));
        assert!(!ok("type", json!({"text": "x".repeat(501)})));
        assert!(!ok("type", json!({"text": ""})));
        assert!(!ok("type", json!({"text": 5})));
        assert!(ok("key", json!({"key": "a", "mods": ["ctrl", "shift"]})));
        assert!(!ok("key", json!({"key": "a", "mods": ["hyper"]})));
        assert!(!ok("key", json!({"key": "a", "mods": "ctrl"})));
        assert!(!ok("key", json!({"key": "f13"})));
        assert!(!ok("nope", json!({})));
        match parse_input("key", &json!({"key": "ime", "mods": ["super", "ctrl"]})).unwrap() {
            DeskInput::Key { keysym, mods } => {
                assert_eq!(keysym, XK_SPACE);
                assert_eq!(mods, vec![XK_SUPER_L, XK_CONTROL_L]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn typed_text_stays_out_of_errors_and_debug() {
        let secret = "hunter2-secret";
        let long = secret.repeat(40);
        assert!(matches!(parse_input("type", &json!({ "text": "a" })), Ok(DeskInput::Type { hidden: false, .. })));
        assert!(matches!(parse_input("type", &json!({ "text": "a", "hidden": true })), Ok(DeskInput::Type { hidden: true, .. })));
        assert!(ime_takes_letters("chewing") && !ime_takes_letters("xkb:us::eng") && !ime_takes_letters(""));
        let err = parse_input("type", &json!({ "text": long })).unwrap_err();
        assert!(!err.contains("hunter2"));
        let shown = format!("{:?}", parse_input("type", &json!({ "text": secret })).unwrap());
        assert!(!shown.contains("hunter2"), "{shown}");
    }

    #[test]
    fn equal_pictures_have_equal_hashes() {
        assert_eq!(frame_hash(b"abc"), frame_hash(b"abc"));
        assert_ne!(frame_hash(b"abc"), frame_hash(b"abd"));
        assert_eq!(frame_hash(b"abc").len(), 16);
    }
}
