//! The lines a terminal shows, each once and in order, for Record Log.
//!
//! VTE does not hand out what a program sends, only what is on the screen.
//! So the log is read from there: a line is finished once the cursor has left
//! it. Colours and escape codes are gone by then, an edited command line is
//! as it was sent, and a long line that wraps is one line again.
//!
//! Rows are VTE's own numbers, which only grow. They start over in three
//! cases: the size changed (long lines wrap anew), a full-screen program took
//! the other screen, or tabit was started again. The place in the log is then
//! found again by its last lines (`settle`).

use crate::{gtk_adjustment_get_upper, VteTerminal};
use std::collections::hash_map::DefaultHasher;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::os::raw::c_long;

/// So many last lines are kept to find the place again.
const TAIL: usize = 1000;
/// How far back `settle` looks for it, and for its last `FEW` lines.
const LOOK_BACK: c_long = 1500;
const FAR_BACK: c_long = 30_000;
const FEW: usize = 60;
/// The scrollback a terminal needs while it is recorded: a flood of output
/// must not push lines out before they are read.
pub const SCROLLBACK: c_long = 100_000;
/// So many lines in a row must be the same to be the same place.
const SAME: usize = 8;
/// The next same line is at most so far down.
const GAP: usize = 4;
/// More empty lines than this in a row are left out: `clear` makes a page of them.
const BLANKS: usize = 2;

/// Where the terminal is now.
struct View<'a> {
    term: &'a VteTerminal,
    size: (c_long, c_long),
    cursor: c_long,
    /// How many rows the scrollback holds. The other screen has none.
    back: c_long,
    /// A row at or a little above the first one a program can still write
    /// to. VTE does not say that row: only the cursor's is counted from the
    /// terminal's start, and rows that are gone read as empty.
    top: c_long,
}

impl<'a> View<'a> {
    fn of(term: &'a VteTerminal) -> Self {
        let size = (term.column_count(), term.row_count());
        let (_, cursor) = term.cursor_position();
        let upper = unsafe { gtk_adjustment_get_upper(term.vadjustment()) } as c_long;
        View { term, size, cursor, back: (upper - size.1).max(0), top: (cursor - size.1 + 1).max(0) }
    }

    /// A row at or a little above the oldest one there is.
    fn first(&self) -> c_long {
        (self.top - self.back).max(0)
    }

    /// One row, and whether its line goes on in the next one.
    fn row(&self, r: c_long) -> (String, bool) {
        let t = self.term.text_range(r, 0, r + 1, 0).unwrap_or_default();
        match t.split_once('\n') {
            Some((line, _)) => (line.trim_end().to_string(), false),
            None => (self.term.text_range(r, 0, r, self.size.0).unwrap_or(t).trim_end_matches('\n').to_string(), true),
        }
    }

    /// The row where the line that row `r` is part of begins.
    fn line_start(&self, mut r: c_long) -> c_long {
        while r > self.first() && self.row(r - 1).1 {
            r -= 1;
        }
        r
    }

    /// The whole lines of rows `from..to`, both the start of a line.
    fn lines(&self, from: c_long, to: c_long) -> Vec<String> {
        if from >= to {
            return Vec::new();
        }
        let t = self.term.text_range(from, 0, to - 1, self.size.0).unwrap_or_default();
        let t = t.strip_suffix('\n').unwrap_or(&t);
        t.split('\n').map(|l| l.trim_end().to_string()).collect()
    }
}

#[derive(Default)]
pub struct RowLog {
    size: (c_long, c_long),
    cursor: c_long,
    back: c_long,
    top: c_long,
    /// Rows `top..` as they are in the log; None: changed since.
    seen: Vec<Option<String>>,
    /// The last lines of the log that are not empty, as hashes.
    tail: VecDeque<u64>,
    blanks: usize,
    /// Lines that were gone before they could be read: how many, 0 for not
    /// known. See `missed`.
    missed: Option<c_long>,
    /// The row numbers mean nothing now: `settle` must run.
    lost: bool,
    /// tabit was started again: all of it is new when no place is found.
    fresh: bool,
    /// Another screen (vim, top): what it draws in place is not output.
    other: bool,
}

fn hash(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.trim().hash(&mut h);
    h.finish()
}

/// The end of the last part of `now` that is in `old` too: at least `SAME`
/// lines, or all of `old`, or all of `now` up to there. A few lines between
/// may differ: `screen` cuts long lines when its window gets smaller.
fn place(old: &[u64], now: &[u64]) -> Option<usize> {
    let mut rows: VecDeque<Vec<usize>> = VecDeque::new();
    let mut found = None;
    for (j, n) in now.iter().enumerate() {
        // how many lines in a row fit, when this one is old[e - 1]
        let mut row = vec![0; old.len() + 1];
        for e in (1..=old.len()).filter(|e| old[e - 1] == *n) {
            let before = rows.iter().map(|r| r[e.saturating_sub(GAP)..e].iter().max().copied().unwrap_or(0)).max();
            row[e] = before.unwrap_or(0) + 1;
        }
        let best = row.iter().max().copied().unwrap_or(0);
        if best > 0 && (best >= SAME.min(old.len()) || best == j + 1) {
            found = Some(j + 1);
        }
        rows.push_back(row);
        if rows.len() > GAP {
            rows.pop_front();
        }
    }
    found
}

impl RowLog {
    /// A log that starts now, and the lines the terminal holds already.
    pub fn start(term: &VteTerminal) -> (Self, Vec<String>) {
        let mut log = RowLog::default();
        let v = View::of(term);
        let start = v.line_start(v.cursor);
        let lines = v.lines(v.first(), start);
        log.anchor(&v, start);
        let lines = log.keep(lines);
        (log, lines)
    }

    /// A log that goes on in a new terminal; `last` are its last lines.
    pub fn resume(last: &[String]) -> Self {
        let mut log = RowLog { lost: true, fresh: true, ..Default::default() };
        log.keep(last.to_vec());
        log
    }

    /// The lines finished since the last call. None: the rows moved, call
    /// `settle` once the screen has been quiet for a moment.
    pub fn grab(&mut self, term: &VteTerminal) -> Option<Vec<String>> {
        let mut v = View::of(term);
        // more scrollback than the cursor can have made: back from vim
        let jump = v.back - self.back > (v.cursor - self.cursor).max(0) + v.size.1;
        if self.lost || v.size != self.size || v.cursor < self.top || jump || self.other && v.back > 0 {
            self.lost = true;
            return None;
        }
        if self.other {
            return Some(Vec::new());
        }
        v.top = v.top.max(self.top);
        (self.cursor, self.back) = (self.cursor.max(v.cursor), v.back);
        let start = v.line_start(v.cursor);
        let next = self.top + self.seen.len() as c_long;
        // below the cursor: erased or drawn over, so new once it is passed
        for r in start.max(self.top)..next {
            let old = &mut self.seen[(r - self.top) as usize];
            if old.as_ref().is_some_and(|s| *s != v.row(r).0) {
                *old = None;
            }
        }
        let mut out = Vec::new();
        let mut page: Vec<(c_long, String)> = Vec::new();
        if v.first() > next {
            self.missed = Some(v.first() - next);
        }
        let mut r = self.top;
        // rows that are in the log already: only the ones that changed
        while r < next.min(start) {
            let (mut line, mut changed, mut had) = (String::new(), false, false);
            loop {
                let (text, wraps) = v.row(r);
                let old = usize::try_from(r - self.top).ok().and_then(|i| self.seen.get(i));
                changed |= old.is_none_or(|o| o.as_ref() != Some(&text));
                had |= matches!(old, Some(Some(_)));
                line.push_str(&text);
                page.push((r, text));
                r += 1;
                if !wraps || r >= start {
                    break;
                }
            }
            if changed && !(had && line.trim().is_empty()) {
                out.push(line.trim_end().to_string());
            }
        }
        // new rows: the ones that left the page in one go, the rest by row
        if r < start {
            r = r.max(v.first()).min(start);
            let cut = if v.top > r { v.line_start(v.top.min(start)).max(r) } else { r };
            out.extend(v.lines(r, cut));
            r = cut;
        }
        while r < start {
            let mut line = String::new();
            loop {
                let (text, wraps) = v.row(r);
                line.push_str(&text);
                page.push((r, text));
                r += 1;
                if !wraps || r >= start {
                    break;
                }
            }
            out.push(line.trim_end().to_string());
        }
        let mut seen: Vec<Option<String>> = Vec::new();
        for (r, text) in page {
            if r >= v.top {
                seen.resize((r - v.top) as usize, None);
                seen.push(Some(text));
            }
        }
        for r in start.max(v.top)..next {
            seen.resize((r - v.top) as usize, None);
            seen.push(self.seen[(r - self.top) as usize].take());
        }
        (self.top, self.seen) = (v.top, seen);
        Some(self.keep(out))
    }

    /// Find the place again after `grab` gave None, and the lines after it.
    pub fn settle(&mut self, term: &VteTerminal) -> Vec<String> {
        if !self.lost {
            return self.grab(term).unwrap_or_default();
        }
        let v = View::of(term);
        let start = v.line_start(v.cursor);
        let old = self.tail.make_contiguous();
        let look = |far: c_long, old: &[u64]| {
            let lines = v.lines(v.line_start(v.first().max(start - far)), start);
            let (at, now): (Vec<usize>, Vec<u64>) =
                lines.iter().enumerate().filter(|(_, l)| !l.trim().is_empty()).map(|(i, l)| (i, hash(l))).unzip();
            (place(old, &now).map(|n| at[n - 1] + 1), lines)
        };
        let (mut found, mut lines) = look(LOOK_BACK, old);
        if found.is_none() && !self.fresh && v.back > LOOK_BACK {
            // a lot came meanwhile
            (found, lines) = look(FAR_BACK, &old[old.len().saturating_sub(FEW)..]);
        }
        let next = self.top + self.seen.len() as c_long;
        let new = match found {
            Some(n) => lines[n..].to_vec(),
            None if self.fresh || self.tail.is_empty() => lines,
            // it was no other screen after all: that has no scrollback
            None if self.other && v.back > 0 => v.lines(v.line_start(next.min(start)), start),
            // nothing of the log is here
            None => {
                self.missed = (v.back > 0).then_some(0);
                Vec::new()
            }
        };
        self.other = found.is_none() && !self.fresh && v.back == 0 && !self.tail.is_empty();
        (self.lost, self.fresh) = (false, false);
        self.anchor(&v, start);
        self.keep(new)
    }

    /// Whether lines are missing before the ones just given: how many, 0 for
    /// not known.
    pub fn missed(&mut self) -> Option<c_long> {
        self.missed.take()
    }

    /// The unfinished line the cursor is on, for the end of the log.
    pub fn unfinished(&self, term: &VteTerminal) -> Option<String> {
        let v = View::of(term);
        let line = v.lines(v.line_start(v.cursor), v.cursor + 1).concat();
        (!self.other && !line.trim().is_empty()).then_some(line)
    }

    /// All rows above `start` are in the log as they are now.
    fn anchor(&mut self, v: &View, start: c_long) {
        (self.size, self.cursor, self.back, self.top) = (v.size, v.cursor, v.back, v.top);
        self.seen = (v.top..start).map(|r| Some(v.row(r).0)).collect();
    }

    /// The lines that go into the log: long runs of empty ones cut short.
    fn keep(&mut self, lines: Vec<String>) -> Vec<String> {
        lines
            .into_iter()
            .filter(|l| {
                if l.trim().is_empty() {
                    self.blanks += 1;
                    return self.blanks <= BLANKS;
                }
                self.blanks = 0;
                if self.tail.len() == TAIL {
                    self.tail.pop_front();
                }
                self.tail.push_back(hash(l));
                true
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A terminal and its log, as the app runs them.
    struct Rig {
        term: VteTerminal,
        log: RowLog,
        out: Vec<String>,
    }

    impl Rig {
        fn new(cols: c_long, rows: c_long) -> Self {
            let term = VteTerminal::new();
            term.set_scrollback_lines(10000);
            term.set_rewrap_on_resize(true);
            term.set_size(cols, rows);
            let (log, out) = RowLog::start(&term);
            Rig { term, log, out }
        }

        fn feed(&mut self, s: &str) {
            self.term.feed(s.as_bytes());
            crate::settle_vte();
            self.step();
        }

        fn step(&mut self) {
            match self.log.grab(&self.term) {
                Some(l) => self.out.extend(l),
                None => {
                    crate::settle_vte();
                    self.out.extend(self.log.settle(&self.term));
                }
            }
        }

        fn take(&mut self) -> Vec<String> {
            std::mem::take(&mut self.out)
        }
    }

    fn numbered(from: usize, to: usize) -> Vec<String> {
        (from..to).map(|i| format!("[{i:5}] {}end", "ab 中文 ".repeat(i % 9))).collect()
    }

    fn sent(lines: &[String]) -> String {
        lines.iter().map(|l| format!("{l}\r\n")).collect()
    }

    #[test]
    fn the_place_is_the_last_part_that_is_in_the_log() {
        let v = |r: std::ops::Range<u64>| r.collect::<Vec<_>>();
        assert_eq!(place(&v(0..100), &v(80..105)), Some(20));
        // drawn twice: after the second one
        let twice: Vec<u64> = (50..100).chain(85..100).chain(200..203).collect();
        assert_eq!(place(&v(0..100), &twice), Some(65));
        assert_eq!(place(&v(0..100), &v(200..230)), None);
        // two lines that happen to be the same are no place
        assert_eq!(place(&v(0..100), &[300, 5, 6, 301]), None);
        assert_eq!(place(&[1, 2], &[9, 1, 2, 3]), Some(3));
        // some lines of the page came out broken
        let cut: Vec<u64> = (80..100).flat_map(|n| if n % 4 == 0 { vec![500 + n, 600 + n] } else { vec![n] }).chain(200..203).collect();
        assert_eq!(place(&v(0..100), &cut), Some(cut.len() - 3));
        assert_eq!(place(&[], &[1, 2]), None);
    }

    /// GTK runs on one thread at a time, so these go one after the other.
    #[test]
    fn the_log_holds_each_line_once() {
        let _guard = crate::tests::GTK_TEST_LOCK.lock().unwrap();
        if !crate::init_gtk_for_test() {
            return;
        }
        every_line_once_however_it_comes();
        what_was_there_comes_first();
        cleared_screens();
        a_new_size();
        other_screens();
        lines_drawn_again();
        a_new_start();
        edited_and_unfinished_lines();
    }

    fn every_line_once_however_it_comes() {
        let lines = numbered(0, 900);
        let all = sent(&lines).into_bytes();
        // in one go, and in pieces that cut lines and letters
        for step in [all.len(), 1777, 211] {
            let mut rig = Rig::new(40, 12);
            let end = if step == 211 { all.len() / 6 } else { all.len() };
            for part in all[..end].chunks(step) {
                rig.term.feed(part);
                crate::settle_vte();
                rig.step();
            }
            let want = if step == 211 { &lines[..rig.out.len()] } else { &lines[..] };
            assert!(rig.out.len() > 100, "{}", rig.out.len());
            assert_eq!(rig.out, want, "in pieces of {step}");
        }
    }

    fn what_was_there_comes_first() {
        let lines = numbered(0, 100);
        let term = VteTerminal::new();
        term.set_scrollback_lines(10000);
        term.set_size(40, 12);
        term.feed(sent(&lines).as_bytes());
        crate::settle_vte();
        let (log, first) = RowLog::start(&term);
        assert_eq!(first, lines);
        let mut rig = Rig { term, log, out: Vec::new() };
        rig.feed("next\r\n");
        assert_eq!(rig.take(), ["next"]);
    }

    fn cleared_screens() {
        // xterm's clear, clear without the history, a small box's clear
        for clear in ["\x1b[H\x1b[2J\x1b[3J", "\x1b[H\x1b[2J", "\x1b[H\x1b[J"] {
            for before in [3, 40] {
                let mut rig = Rig::new(60, 12);
                let old = numbered(0, before);
                rig.feed(&sent(&old));
                assert_eq!(rig.take(), old);
                rig.feed(clear);
                rig.feed("$ ls\r\nsame 1\r\nsame 2\r\n");
                rig.feed(clear);
                // the same answer again is output again
                rig.feed("$ ls\r\nsame 1\r\nsame 2\r\n");
                let got: Vec<String> = rig.take().into_iter().filter(|l| !l.is_empty()).collect();
                assert_eq!(got, ["$ ls", "same 1", "same 2", "$ ls", "same 1", "same 2"], "{clear:?} after {before}");
            }
        }
    }

    fn a_new_size() {
        let lines = numbered(0, 120);
        let mut rig = Rig::new(40, 12);
        for (i, part) in lines.chunks(20).enumerate() {
            rig.feed(&sent(part));
            let (c, r) = [(25, 12), (90, 12), (90, 30), (33, 7), (40, 12), (41, 13)][i];
            rig.term.set_size(c, r);
            crate::settle_vte();
            rig.step();
        }
        assert_eq!(rig.take(), lines);
        // a program that draws its page again after it, a few rows off
        rig.term.set_size(80, 20);
        let mut again = String::from("\x1b[H\x1b[J");
        again.push_str(&sent(&lines[103..]));
        rig.feed(&again);
        rig.feed("new\r\n");
        assert_eq!(rig.take(), ["new"]);
        // a flood that comes while the size changes is all there
        rig.term.set_scrollback_lines(SCROLLBACK);
        rig.term.set_size(50, 20);
        let flood = numbered(1000, 7000);
        rig.feed(&sent(&flood));
        assert_eq!(rig.take(), flood);
        assert_eq!(rig.log.missed(), None);
        // more than the terminal keeps: it says how many are gone
        rig.term.set_scrollback_lines(100);
        rig.feed(&"x\r\n".repeat(500));
        let got = rig.take().iter().filter(|l| *l == "x").count();
        assert_eq!(rig.log.missed(), Some(500 - got as c_long));
        assert!(got >= 90, "{got}");
        // the slowest case, all lines the same, does not hold up the window
        let same = vec![7; TAIL];
        let t = std::time::Instant::now();
        assert_eq!(place(&same, &vec![7; LOOK_BACK as usize]), Some(LOOK_BACK as usize));
        assert!(t.elapsed().as_secs() < 5);
    }

    fn other_screens() {
        let mut rig = Rig::new(60, 12);
        let old = numbered(0, 50);
        rig.feed(&sent(&old));
        assert_eq!(rig.take(), old);
        rig.feed("\x1b[?1049h\x1b[H\x1b[2Jvim line 1\r\nvim line 2\r\n~\r\n~\r\n");
        rig.feed("\x1b[Hvim line 1 changed\r\nvim line 2\r\n");
        assert_eq!(rig.take(), [""; 0]);
        rig.feed("\x1b[?1049l");
        rig.feed("back\r\n");
        assert_eq!(rig.take(), ["back"]);
        // both in one go
        rig.feed("\x1b[?1049h\x1b[H\x1b[2Jtop\r\n\x1b[?1049lafter\r\n");
        assert_eq!(rig.take(), ["after"]);
        // the other screen has counted more rows than this one
        let mut rig = Rig::new(60, 12);
        rig.feed("\x1b[?1049h\x1b[H\x1b[2J");
        rig.feed(&"x\r\n".repeat(200));
        rig.feed("\x1b[?1049l");
        rig.take();
        rig.feed(&sent(&old));
        assert!(rig.take().ends_with(&old[..]));
        rig.feed("\x1b[?1049h\x1b[H\x1b[2Jvim\r\n~\r\n~\r\n");
        rig.take();
        rig.feed("\x1b[?1049l");
        rig.feed("back\r\n");
        assert_eq!(rig.take(), ["back"]);
        // the same line over and over is all there
        rig.feed(&"alive\r\n".repeat(40));
        rig.feed(&"alive\r\n".repeat(3));
        assert_eq!(rig.take(), vec!["alive"; 43]);
        // before anything has scrolled nothing may be lost
        let mut rig = Rig::new(60, 12);
        rig.feed("one\r\ntwo\r\n\x1b[?1049h\x1b[H\x1b[2J");
        rig.feed(&"x\r\n".repeat(30));
        rig.feed("\x1b[?1049l");
        rig.feed("three\r\n");
        rig.feed(&sent(&numbered(0, 30)));
        let got = rig.take();
        assert_eq!(got.iter().filter(|l| *l == "three").count(), 1, "{got:?}");
        assert!(got.ends_with(&numbered(0, 30)), "{got:?}");
    }

    fn lines_drawn_again() {
        let mut rig = Rig::new(60, 12);
        rig.feed("boot menu\r\n> one\r\n  two\r\n");
        assert_eq!(rig.take(), ["boot menu", "> one", "  two"]);
        // the mark moves: the two lines that changed
        rig.feed("\x1b[2A\r  one\r\n> two\r\n");
        assert_eq!(rig.take(), ["  one", "> two"]);
        // drawn the same again: nothing new
        rig.feed("\x1b[2A\r  one\r\n> two\r\n");
        assert_eq!(rig.take(), [""; 0]);
        // a counter in one line is one line
        for i in 0..5 {
            rig.feed(&format!("\rload {i}0%"));
        }
        rig.feed("\r\ndone\r\n");
        assert_eq!(rig.take(), ["load 40%", "done"]);
    }

    fn a_new_start() {
        let lines = numbered(0, 60);
        // the same console joined again: its last page, then what is new
        let mut rig = Rig::new(100, 20);
        rig.log = RowLog::resume(&lines[..55]);
        rig.feed(&format!("already held, joining\r\n{}", sent(&lines[40..])));
        assert_eq!(rig.take(), lines[55..]);
        rig.feed("more\r\n");
        assert_eq!(rig.take(), ["more"]);
        // a new shell shows nothing of the old one
        let mut rig = Rig::new(100, 20);
        rig.log = RowLog::resume(&lines);
        rig.feed("welcome\r\n$ ls\r\n");
        assert_eq!(rig.take(), ["welcome", "$ ls"]);
    }

    fn edited_and_unfinished_lines() {
        let mut rig = Rig::new(20, 12);
        rig.feed("$ rebooz\x08 \x08t\r\n\x1b[1;31mred\x1b[0m\tx\r\nlogin: a long line that wraps");
        assert_eq!(rig.take(), ["$ reboot", "red\tx"]);
        assert_eq!(rig.log.unfinished(&rig.term).as_deref(), Some("login: a long line that wraps"));
        rig.term.reset(true, true);
        rig.feed("after\r\n");
        rig.out.retain(|l| !l.is_empty());
        assert_eq!(rig.take(), ["after"]);
        rig.feed(&"\r\n".repeat(9));
        rig.feed("end\r\n");
        assert_eq!(rig.take(), ["", "", "end"]);
    }
}
