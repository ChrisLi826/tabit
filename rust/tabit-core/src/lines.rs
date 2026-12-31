//! The bytes a program sends to its terminal, made into lines of text.
//!
//! For Record Log. Colours and other escape codes are left out, an edited
//! command line comes out as it was sent, and what a full-screen program (vi,
//! top) draws on the terminal's other screen is no output. Only the line the
//! cursor is on can change: it is given out once the program goes on.

/// A line this long is given out in parts, so that one without an end does
/// not fill the memory.
const LONGEST: usize = 100_000;
/// No terminal is this wide: a bigger number in an escape code is a mistake.
const FAR: usize = 5000;

#[derive(Default, PartialEq)]
enum State {
    #[default]
    Text,
    /// After ESC.
    Escape,
    /// ESC and one of `( ) * + # %`: one more letter.
    Charset,
    /// ESC [ and its numbers.
    Control(String),
    /// A title and the like: until BEL or ESC \.
    Name,
    NameEscape,
}

pub struct LineMaker {
    /// The line the cursor is on; the second half of a wide letter is '\0'.
    line: Vec<char>,
    /// Accents and the like, each with the place of its letter.
    marks: Vec<(usize, char)>,
    at: usize,
    /// How wide the terminal is: `\r` goes to the start of the row, and a
    /// long line has more than one.
    cols: usize,
    /// The row the cursor was sent to, counted on from there.
    row: Option<usize>,
    /// So many rows below the cursor are there already: moving down over
    /// them makes no empty lines.
    below: usize,
    /// Text came since the line was given out.
    new: bool,
    other: bool,
    state: State,
    /// The start of a letter whose rest is in the next part.
    cut: Vec<u8>,
    last: char,
    out: Vec<String>,
}

fn width(c: char) -> usize {
    match c as u32 {
        0x300..=0x36f | 0x200b..=0x200f | 0xfe00..=0xfe0f | 0x20d0..=0x20ff => 0,
        0x1100..=0x115f
        | 0x2e80..=0x303e
        | 0x3041..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe6f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

impl LineMaker {
    /// `open` is the unfinished line the terminal shows already.
    pub fn new(cols: usize, open: &str) -> Self {
        let mut m = LineMaker {
            line: Vec::new(),
            marks: Vec::new(),
            at: 0,
            cols: cols.max(1),
            row: None,
            below: 0,
            new: false,
            other: false,
            state: State::Text,
            cut: Vec::new(),
            last: ' ',
            out: Vec::new(),
        };
        open.chars().for_each(|c| m.put(c));
        m
    }

    /// The program has the terminal's other screen now.
    pub fn on_other_screen(mut self) -> Self {
        self.other = true;
        self
    }

    pub fn set_cols(&mut self, cols: usize) {
        self.cols = cols.max(1);
    }

    /// The lines that are finished with these bytes.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        let joined;
        let mut rest = if self.cut.is_empty() {
            bytes
        } else {
            joined = [std::mem::take(&mut self.cut).as_slice(), bytes].concat();
            &joined[..]
        };
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    self.text(s);
                    break;
                }
                Err(e) => {
                    let (good, bad) = rest.split_at(e.valid_up_to());
                    self.text(std::str::from_utf8(good).unwrap_or_default());
                    let Some(n) = e.error_len() else {
                        self.cut = bad.to_vec();
                        break;
                    };
                    // a serial line at the wrong speed: say that there was something
                    self.text("\u{fffd}");
                    rest = &bad[n..];
                }
            }
        }
        std::mem::take(&mut self.out)
    }

    /// The unfinished line, at the end.
    pub fn rest(&mut self) -> Option<String> {
        self.done();
        self.out.pop()
    }

    fn text(&mut self, s: &str) {
        s.chars().for_each(|c| self.one(c));
    }

    fn one(&mut self, c: char) {
        match (&mut self.state, c) {
            // these end what was begun, wherever they come
            (State::Name, '\x07') => self.state = State::Text,
            (State::Name, '\x1b') => self.state = State::NameEscape,
            // noise on a serial line looked like the start of a name
            (State::Name, '\n') => {
                self.state = State::Text;
                self.control(c);
            }
            (State::Name, _) => {}
            (State::NameEscape, _) => self.state = State::Text,
            (_, '\x1b') => self.state = State::Escape,
            (_, '\x18' | '\x1a') => self.state = State::Text,
            // a control letter inside an escape code still counts
            (_, '\0'..='\x1f' | '\x7f') => self.control(c),
            (State::Text, _) => self.put(c),
            (State::Charset, _) => self.state = State::Text,
            (State::Escape, _) => {
                self.state = match c {
                    '[' => State::Control(String::new()),
                    ']' | 'P' | '_' | '^' | 'X' | 'k' => State::Name,
                    '(' | ')' | '*' | '+' | '#' | '%' | ' ' => State::Charset,
                    _ => State::Text,
                };
                match c {
                    // the terminal starts anew
                    'c' => {
                        self.done();
                        (self.other, self.row, self.below) = (false, None, 0);
                    }
                    'D' | 'E' => self.down(1),
                    'M' => self.up(1),
                    _ => {}
                }
            }
            (State::Control(n), ' '..='?') if n.len() < 100 => n.push(c),
            (State::Control(_), ' '..='?') => {}
            (State::Control(n), _) => {
                let n = std::mem::take(n);
                self.state = State::Text;
                self.code(c, &n);
            }
        }
    }

    fn control(&mut self, c: char) {
        match c {
            '\n' | '\x0b' | '\x0c' => self.down(1),
            '\r' => self.at = self.row_start(),
            '\x08' => self.at = self.at.saturating_sub(1).max(self.row_start()),
            '\t' => {
                let to = (self.at / 8 + 1) * 8;
                self.go(to);
            }
            _ => {}
        }
    }

    /// Where the row of the cursor begins. After the last column of a row
    /// the cursor is still on it.
    fn row_start(&self) -> usize {
        let full = self.at > 0 && self.at % self.cols == 0 && self.at == self.line.len();
        (self.at - usize::from(full)) / self.cols * self.cols
    }

    fn go(&mut self, at: usize) {
        self.at = at.min(LONGEST);
    }

    fn put(&mut self, c: char) {
        if self.other {
            return;
        }
        let w = width(c);
        self.last = c;
        if w == 0 {
            self.marks.push((self.at.saturating_sub(1), c));
            return;
        }
        if !self.marks.is_empty() {
            self.marks.retain(|(at, _)| *at != self.at);
        }
        if self.line.len() < self.at {
            self.line.resize(self.at, ' ');
        }
        for k in [c, '\0'].into_iter().take(w) {
            if self.at < self.line.len() {
                self.line[self.at] = k;
            } else {
                self.line.push(k);
            }
            self.at += 1;
        }
        self.new = true;
        if self.line.len() >= LONGEST {
            self.done();
        }
    }

    /// Give out the line, if there is text on it that was not given out.
    fn done(&mut self) {
        let mut marks = std::mem::take(&mut self.marks);
        let line = std::mem::take(&mut self.line);
        if self.new && !self.other {
            let mut s = String::with_capacity(line.len());
            marks.sort_by_key(|(at, _)| *at);
            let mut marks = marks.into_iter().peekable();
            for (i, c) in line.into_iter().enumerate() {
                if c != '\0' {
                    s.push(c);
                }
                while let Some((_, m)) = marks.next_if(|(at, _)| *at == i) {
                    s.push(m);
                }
            }
            s.truncate(s.trim_end().len());
            if !s.is_empty() {
                self.out.push(s);
            }
        }
        (self.at, self.new) = (0, false);
    }

    fn down(&mut self, n: usize) {
        if self.other {
            return;
        }
        if self.below == 0 && self.line.iter().all(|c| *c == ' ') {
            // an empty line is a line too
            self.out.push(String::new());
            self.new = false;
        }
        self.done();
        self.below = self.below.saturating_sub(n);
        self.row = self.row.map(|r| r + n);
    }

    fn up(&mut self, n: usize) {
        if self.at >= n * self.cols && self.row_start() >= n * self.cols {
            // a long line has more than one row
            self.at -= n * self.cols;
            return;
        }
        self.done();
        self.below += n;
        self.row = self.row.map(|r| r.saturating_sub(n));
    }

    fn code(&mut self, c: char, numbers: &str) {
        if self.other && !numbers.starts_with('?') {
            return;
        }
        if let Some(modes) = numbers.strip_prefix('?') {
            let other = modes.split(';').any(|m| matches!(m, "47" | "1047" | "1049"));
            if other && c == 'h' {
                self.done();
                self.other = true;
            } else if other && c == 'l' {
                self.other = false;
            }
            return;
        }
        let mut n = numbers.split(';').map(|n| n.parse::<usize>().ok().filter(|n| *n > 0).map(|n| n.min(FAR)));
        let (first, second) = (n.next().flatten(), n.next().flatten());
        let count = first.unwrap_or(1);
        let end = self.line.len();
        match c {
            'K' => match numbers {
                "1" => self.line.iter_mut().take(self.at + 1).for_each(|c| *c = ' '),
                "2" => self.line.clear(),
                _ => self.line.truncate(self.at),
            },
            'J' if numbers.is_empty() || numbers == "0" => {
                self.line.truncate(self.at);
                self.below = 0;
            }
            'J' if numbers != "3" => {
                self.done();
                self.below = 0;
            }
            'C' | 'a' => self.go(self.at + count),
            'D' => self.at = self.at.saturating_sub(count).max(self.row_start()),
            'G' | '`' => self.go(self.row_start() + count - 1),
            'A' | 'F' => self.up(count),
            'B' | 'e' if self.at + count * self.cols <= end => self.at += count * self.cols,
            'B' | 'e' => {
                let at = self.at;
                self.done();
                self.below = self.below.saturating_sub(count);
                self.row = self.row.map(|r| r + count);
                self.go(at);
            }
            'E' => self.down(count),
            'd' | 'H' | 'f' => {
                let row = first.unwrap_or(1);
                if self.row != Some(row) {
                    self.done();
                    // what is below is not known until it is erased
                    (self.row, self.below) = (Some(row), FAR);
                }
                let col = if c == 'd' { self.at } else { second.unwrap_or(1) - 1 };
                self.go(col);
            }
            // letters taken out, room made, letters blanked, a letter again
            'P' if self.at < end => drop(self.line.drain(self.at..(self.at + count).min(end))),
            '@' if self.at < end => drop(self.line.splice(self.at..self.at, std::iter::repeat_n(' ', count))),
            'X' => self.line.iter_mut().skip(self.at).take(count).for_each(|c| *c = ' '),
            'b' => {
                let c = self.last;
                (0..count).for_each(|_| self.put(c));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        let mut m = LineMaker::new(80, "");
        let mut out = m.feed(s.as_bytes());
        out.extend(m.rest());
        out
    }

    #[test]
    fn plain_text_edits_and_colours() {
        assert_eq!(lines("one\r\n\r\ntwo\nlogin: "), ["one", "", "two", "login:"]);
        assert_eq!(lines("\x1b[1;31mred\x1b[0m\tx\r\n\x1b]0;title\x07y\x1b]8;;http://a\x1b\\z\r\n"), ["red     x", "yz"]);
        assert_eq!(lines("$ rebooz\x08 \x08t\r\n"), ["$ reboot"]);
        assert_eq!(lines("10%\r20%\r100% done\r\n"), ["100% done"]);
        assert_eq!(lines("long text\rok\x1b[K\r\n"), ["ok"]);
        // readline: a letter put in, two taken out
        assert_eq!(lines("$ lss\x08\x1b[1@ \r\n$ abcd\x1b[3D\x1b[2P\r\n"), ["$ ls s", "$ ad"]);
        assert_eq!(lines("a\x1b[5Cb\x1b[3Gc\r\n=\x1b[4b\r\n"), ["a c   b", "====="]);
        assert_eq!(lines("\x1bktitle\x1b\\x\r\nnoise\x1b_y\r\nnext\r\n"), ["x", "noise", "next"]);
        assert_eq!(lines("\x1b(0q\x1b(B\x1b=\x1b>x\x07\0y\r\n"), ["qxy"]);
        assert_eq!(lines("中文\x08\x08字\r\nmo\u{301}n\r\n"), ["中字", "mo\u{301}n"]);
        assert_eq!(lines("bad \r\n"), ["bad"]);
        assert_eq!(LineMaker::new(80, "").feed(b"\xff\xfeok \xe4\xb8\r\n"), ["\u{fffd}\u{fffd}ok \u{fffd}"]);
    }

    #[test]
    fn a_line_longer_than_the_terminal_is_one() {
        // bash writes on, and edits it on both its rows
        let mut m = LineMaker::new(10, "$ ");
        assert_eq!(m.feed(b"12345678 \r90123\x1b[A\x1b[2D\x1b[1@X\x1b[B\r\n"), ["$ 1X234567890123"].map(|s| s.to_string()));
        assert_eq!(m.feed(b"0123456789\rab\r\n"), ["ab23456789"]);
        let big = "x".repeat(LONGEST + 5);
        let got = LineMaker::new(80, "").feed(format!("{big}\n").as_bytes());
        assert_eq!(got.iter().map(String::len).collect::<Vec<_>>(), [LONGEST, 5]);
    }

    #[test]
    fn full_screen_programs_leave_nothing() {
        let vi = "\x1b[?1049h\x1b[1;24r\x1b[H\x1b[2Jtext\r\n~\r\n\x1b[24;1H:q\r\x1b[?1049l";
        assert_eq!(lines(&format!("$ vi x\r\n{vi}$ ls\r\nx\r\n$ ")), ["$ vi x", "$ ls", "x", "$"]);
        let mut m = LineMaker::new(80, "").on_other_screen();
        assert_eq!(m.feed(b"~\r\n~\x1b[?1049l$ ls\r\n"), ["$ ls"]);
    }

    #[test]
    fn a_page_drawn_in_place() {
        // a boot menu: the rows that are drawn again are there again
        assert_eq!(lines("menu\r\n> a\r\n  b\r\n\x1b[2A  a\r\n> b\r\n"), ["menu", "> a", "  b", "  a", "> b"]);
        // over rows that are there, moving down makes no empty lines
        assert_eq!(lines("a\r\nb\r\n\x1b[2A\r\n\r\n\r\nc\r\n"), ["a", "b", "", "c"]);
        // each clear, and the same answer again after it
        for clear in ["\x1b[H\x1b[2J\x1b[3J", "\x1b[H\x1b[2J", "\x1b[H\x1b[J"] {
            let page = format!("{clear}$ ls\r\n\r\nsame\r\n");
            assert_eq!(lines(&page.repeat(3)), ["$ ls", "", "same"].repeat(3), "{clear:?}");
        }
        assert_eq!(lines("\x1b[5;1Hname\x1b[5;10Hvalue\x1b[6;1Hnext"), ["name     value", "next"]);
    }

    /// Output, edits, clears and pagers in any order, cut anywhere: each
    /// line once, and in order.
    #[test]
    fn any_order_of_things_cut_anywhere() {
        for seed in 1..=400u64 {
            let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut dice = |n: usize| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 20) as usize % n
            };
            let (mut sent, mut want) = (String::new(), Vec::new());
            for n in 0..120 {
                let text = format!("line {n} {}", "w中\u{1f600}".repeat(dice(60))).trim_end().to_string();
                match dice(8) {
                    0 => sent.push_str(["\x1b[H\x1b[2J\x1b[3J", "\x1b[H\x1b[2J", "\x1b[H\x1b[J"][dice(3)]),
                    1 => {
                        sent.push_str(&format!("\x1b[?1049h\x1b[H\x1b[2J{}\x1b[{};1H:q\x1b[?1049l", "page\r\n".repeat(dice(40)), dice(30)));
                    }
                    2 => sent.push_str(&(0..dice(9)).map(|i| format!("\rload {i}0%")).chain(["\r\x1b[K".to_string()]).collect::<String>()),
                    _ => {}
                }
                match dice(4) {
                    0 => sent.push_str(&format!("\x1b[32m{text}\x1b[0m\r\n")),
                    1 => sent.push_str(&format!("lixx\x08\x08{}\x1b[K\r\n", &text[2..])),
                    2 => sent.push_str(&format!("\x1b]0;a title\x07{text}\n")),
                    _ => sent.push_str(&format!("{text}\r\n")),
                }
                want.push(text);
            }
            let mut m = LineMaker::new(40 + dice(200), "");
            let (mut got, mut rest) = (Vec::new(), sent.as_bytes());
            while !rest.is_empty() {
                let (part, more) = rest.split_at((1 + dice(300)).min(rest.len()));
                got.extend(m.feed(part));
                rest = more;
            }
            let first = got.iter().zip(&want).position(|(g, w)| g != w);
            assert!(got == want, "seed {seed}: {} of {}, first at {first:?}: {:?}", got.len(), want.len(), first.map(|i| (&got[i], &want[i])));
        }
    }
}
