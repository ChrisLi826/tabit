//! What the program in a terminal sends, as bytes, while it runs.
//!
//! VTE reads its program's pty itself and does not hand the bytes on. A `Tap`
//! puts a second pty between the two: VTE goes on with the same file
//! descriptor, which is the new pty now, and a thread passes everything on in
//! both directions. The program notices nothing: it keeps its own pty, and
//! gets the window's size as before.
//!
//! The relay stays until the program or the terminal ends. Only who listens
//! can be changed, so nothing has to be put back while bytes are on their way.

use crate::{events, VteTerminal};
use libc::{c_int, c_ulong, c_void};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex, Weak};

/// Gets each part of the output, on the relay's own thread.
pub type Listener = Box<dyn FnMut(&[u8]) + Send>;

#[cfg(target_os = "macos")]
const TIOCPKT: c_ulong = 0x8004_7470;
#[cfg(not(target_os = "macos"))]
const TIOCPKT: c_ulong = 0x5420;

extern "C" {
    fn vte_terminal_get_pty(terminal: *mut c_void) -> *mut c_void;
    fn vte_pty_get_fd(pty: *mut c_void) -> c_int;
}

#[derive(Clone)]
pub struct Tap {
    listener: Arc<Mutex<Option<Listener>>>,
    /// The program's own pty; gone once the relay has ended.
    program: Weak<OwnedFd>,
    /// The name of the pty VTE has: a number can be another fd by now.
    name: CString,
}

thread_local! {
    /// The taps there are, by the terminal's fd (GTK thread only).
    static TAPS: RefCell<HashMap<RawFd, Tap>> = RefCell::new(HashMap::new());
}

fn vte_fd(term: &VteTerminal) -> Option<RawFd> {
    let pty = unsafe { vte_terminal_get_pty(term.as_ptr()) };
    let fd = if pty.is_null() { -1 } else { unsafe { vte_pty_get_fd(pty) } };
    (fd >= 0).then_some(fd)
}

fn pty_name(fd: RawFd) -> CString {
    // called on the GTK thread only, as every pty tabit opens
    let name = unsafe { libc::ptsname(fd) };
    if name.is_null() { CString::default() } else { unsafe { CStr::from_ptr(name) }.to_owned() }
}

fn tap_on(fd: RawFd) -> Option<Tap> {
    let tap = TAPS.with(|t| t.borrow().get(&fd).filter(|t| t.is_on()).cloned())?;
    (tap.name == pty_name(fd)).then_some(tap)
}

/// The fd of the pty that the terminal's program has: not VTE's once there
/// is a tap.
pub fn program_fd(term: &VteTerminal) -> Option<RawFd> {
    let fd = vte_fd(term)?;
    let real = tap_on(fd).and_then(|t| t.program.upgrade());
    Some(real.map_or(fd, |r| r.as_raw_fd()))
}

/// The terminal has another size: its program is told.
pub(crate) fn pass_size(term: &VteTerminal) {
    if let Some((fd, p)) = vte_fd(term).and_then(|fd| Some((fd, tap_on(fd)?.program.upgrade()?))) {
        copy_size(fd, p.as_raw_fd());
    }
}

fn ok(r: c_int) -> io::Result<c_int> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

fn close_on_exec(fd: RawFd) -> io::Result<()> {
    ok(unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) }).map(drop)
}

fn no_wait(fd: RawFd) -> io::Result<()> {
    let flags = ok(unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
    ok(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) }).map(drop)
}

/// The window's size, from one pty to the other when it differs.
fn copy_size(from: RawFd, to: RawFd) {
    let mut a: libc::winsize = unsafe { std::mem::zeroed() };
    let mut b: libc::winsize = unsafe { std::mem::zeroed() };
    unsafe {
        if libc::ioctl(from, libc::TIOCGWINSZ, &mut a) == 0
            && libc::ioctl(to, libc::TIOCGWINSZ, &mut b) == 0
            && (a.ws_row, a.ws_col, a.ws_xpixel, a.ws_ypixel) != (b.ws_row, b.ws_col, b.ws_xpixel, b.ws_ypixel)
            && a.ws_col > 0
        {
            libc::ioctl(to, libc::TIOCSWINSZ, &a);
        }
    }
}

/// A new pty: VTE's end, and the relay's, which changes no byte.
fn new_pty() -> io::Result<(OwnedFd, OwnedFd)> {
    unsafe {
        let ours = OwnedFd::from_raw_fd(ok(libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY))?);
        let fd = ours.as_raw_fd();
        close_on_exec(fd)?;
        ok(libc::grantpt(fd))?;
        ok(libc::unlockpt(fd))?;
        let name = pty_name(fd);
        let far = OwnedFd::from_raw_fd(ok(libc::open(name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC))?);
        let mut t: libc::termios = std::mem::zeroed();
        ok(libc::tcgetattr(far.as_raw_fd(), &mut t))?;
        libc::cfmakeraw(&mut t);
        ok(libc::tcsetattr(far.as_raw_fd(), libc::TCSANOW, &t))?;
        // VTE reads its pty in packet mode
        let one: c_int = 1;
        ok(libc::ioctl(fd, TIOCPKT, &one))?;
        no_wait(fd)?;
        no_wait(far.as_raw_fd())?;
        Ok((ours, far))
    }
}

impl Tap {
    /// The tap of this terminal, made now if it has none. Its program must
    /// be running.
    pub fn of(term: &VteTerminal) -> io::Result<Tap> {
        let fd = vte_fd(term).ok_or_else(|| io::Error::other("nothing runs in this terminal"))?;
        if let Some(t) = tap_on(fd) {
            return Ok(t);
        }
        let (ours, far) = new_pty()?;
        copy_size(fd, ours.as_raw_fd());
        let real = unsafe { OwnedFd::from_raw_fd(ok(libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3))?) };
        no_wait(real.as_raw_fd())?;
        // from here on VTE's fd is the new pty; both are complete, so
        // nothing can fail halfway
        ok(unsafe { libc::dup2(ours.as_raw_fd(), fd) })?;
        let _ = close_on_exec(fd);
        drop(ours);
        let real = Arc::new(real);
        let tap = Tap { listener: Arc::new(Mutex::new(None)), program: Arc::downgrade(&real), name: pty_name(fd) };
        TAPS.with(|t| {
            let mut t = t.borrow_mut();
            t.retain(|_, t| t.is_on());
            t.insert(fd, tap.clone());
        });
        let program = Weak::clone(&tap.program);
        events::connect_size_allocate(term.as_ptr(), move |_| {
            // the fd may be another terminal's by now: only while this one lives
            if let Some(p) = program.upgrade() {
                copy_size(fd, p.as_raw_fd());
            }
        });
        let listener = Arc::clone(&tap.listener);
        std::thread::Builder::new().name("tap".into()).spawn(move || {
            relay(&real, &far, &listener);
        })?;
        Ok(tap)
    }

    /// Who gets the output from now on; None: nobody.
    pub fn listen(&self, who: Option<Listener>) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = who;
    }

    /// How wide the terminal is.
    pub fn cols(&self) -> Option<usize> {
        let p = self.program.upgrade()?;
        let mut w: libc::winsize = unsafe { std::mem::zeroed() };
        let got = unsafe { libc::ioctl(p.as_raw_fd(), libc::TIOCGWINSZ, &mut w) };
        (got == 0 && w.ws_col > 0).then_some(w.ws_col as usize)
    }

    /// The program still runs in its terminal.
    pub fn is_on(&self) -> bool {
        self.program.strong_count() > 0
    }
}

/// Bytes on their way to `to`.
#[derive(Default)]
struct Way {
    bytes: Vec<u8>,
    sent: usize,
}

impl Way {
    fn is_empty(&self) -> bool {
        self.sent == self.bytes.len()
    }

    fn put(&mut self, b: &[u8]) {
        self.bytes.clear();
        self.sent = 0;
        self.bytes.extend_from_slice(b);
    }

    /// False: the other end is gone.
    fn send(&mut self, to: RawFd) -> bool {
        while !self.is_empty() {
            let rest = &self.bytes[self.sent..];
            let n = unsafe { libc::write(to, rest.as_ptr().cast(), rest.len()) };
            if n < 0 {
                match io::Error::last_os_error().kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => return true,
                    _ => return false,
                }
            }
            self.sent += n as usize;
        }
        true
    }
}

enum Got {
    Some(usize),
    Nothing,
    End,
}

fn read(fd: RawFd, buf: &mut [u8]) -> Got {
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    match n {
        1.. => Got::Some(n as usize),
        0 => Got::End,
        _ => match io::Error::last_os_error().kind() {
            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock => Got::Nothing,
            _ => Got::End,
        },
    }
}

/// Pass bytes on until the program or VTE has gone.
fn relay(program: &OwnedFd, vte: &OwnedFd, listener: &Mutex<Option<Listener>>) {
    let (program, vte) = (program.as_raw_fd(), vte.as_raw_fd());
    let (mut out, mut typed) = (Way::default(), Way::default());
    let mut buf = vec![0u8; 65536];
    let mut ended = false;
    loop {
        if ended && out.is_empty() {
            // a Mac drops what a pty still holds when its last user closes it
            if cfg!(target_os = "macos") {
                unsafe { libc::tcdrain(vte) };
            }
            return;
        }
        let want = |read: bool, write: bool| if read { libc::POLLIN } else { 0 } | if write { libc::POLLOUT } else { 0 };
        let on = |fd: RawFd, events: i16| libc::pollfd { fd: if events == 0 { -1 } else { fd }, events, revents: 0 };
        let mut fds = [
            on(program, if ended { 0 } else { want(out.is_empty(), !typed.is_empty()) }),
            on(vte, want(typed.is_empty() && !ended, !out.is_empty())),
        ];
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if fds[0].revents != 0 && out.is_empty() {
            match read(program, &mut buf) {
                // packet mode: the first byte says what it is, 0 is output
                Got::Some(n) if buf[0] == 0 && n > 1 => {
                    copy_size(vte, program);
                    if let Some(tell) = listener.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                        tell(&buf[1..n]);
                    }
                    out.put(&buf[1..n]);
                }
                Got::Some(_) | Got::Nothing => {}
                Got::End => ended = true,
            }
        }
        if !out.send(vte) {
            return;
        }
        if fds[1].revents != 0 && typed.is_empty() && !ended {
            match read(vte, &mut buf) {
                Got::Some(n) => typed.put(&buf[..n]),
                Got::Nothing => {}
                Got::End => return,
            }
        }
        if !ended && !typed.send(program) {
            typed.put(&[]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    thread_local! {
        /// The screen when it was looked at last, for a failure's message.
        static LAST: RefCell<String> = const { RefCell::new(String::new()) };
    }

    struct Run {
        term: VteTerminal,
        ended: Rc<Cell<bool>>,
        got: Arc<Mutex<Vec<u8>>>,
    }

    fn pump(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while !ok() {
            assert!(Instant::now() < end, "waited for {what}{}", LAST.with_borrow(|l| format!(": {l:?}")));
            crate::pump_events();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    impl Run {
        fn new(argv: &[&str]) -> Self {
            let term = VteTerminal::new();
            term.set_scrollback_lines(10000);
            term.set_size(80, 24);
            let pid = Rc::new(Cell::new(0));
            let (p2, ended) = (Rc::clone(&pid), Rc::new(Cell::new(false)));
            let e2 = Rc::clone(&ended);
            events::connect_int(term.as_ptr(), "child-exited", move |_| e2.set(true));
            let argv: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
            let envv = ["PATH=/usr/bin:/bin:/opt/homebrew/bin", "PS1=$ ", "TERM=xterm-256color", "LANG=C.UTF-8"].map(String::from);
            term.spawn_async(Some("/"), &argv, &envv, move |r| p2.set(r.unwrap()));
            pump("the start", 5, || pid.get() != 0);
            Run { term, ended, got: Arc::default() }
        }

        fn listen(&self) -> Tap {
            let tap = Tap::of(&self.term).unwrap();
            let got = Arc::clone(&self.got);
            tap.listen(Some(Box::new(move |b| got.lock().unwrap().extend_from_slice(b))));
            tap
        }

        fn text(&self) -> String {
            String::from_utf8_lossy(&self.got.lock().unwrap()).into_owned()
        }

        fn shown(&self) -> String {
            let row = self.term.cursor_position().1;
            let t = self.term.text_range((row - 200).max(0), 0, row, self.term.column_count()).unwrap_or_default();
            let t = t.trim_start().to_string();
            LAST.set(t.clone());
            t
        }
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "GTK works in the first thread only there")]
    fn a_tap_changes_nothing_and_hears_all() {
        let _guard = crate::tests::GTK_TEST_LOCK.lock().unwrap();
        if !crate::init_gtk_for_test() {
            return;
        }
        a_shell_goes_on();
        a_flood_is_all_there();
        the_last_words_are_shown();
        a_closed_terminal_ends_its_program();
    }

    fn a_shell_goes_on() {
        assert!(Tap::of(&VteTerminal::new()).is_err());
        let run = Run::new(&["/bin/bash", "--norc", "--noprofile", "-i"]);
        pump("the prompt", 5, || run.shown().contains('$'));
        run.term.feed_child(b"stty size; tty\n");
        pump("the size", 5, || run.shown().contains("24 80"));
        let tap = run.listen();
        run.term.feed_child(b"echo a$((1+1))b; tty; stty size\n");
        pump("the answer", 5, || run.text().matches("24 80").count() == 1);
        assert!(run.text().contains("a2b"));
        pump("the same on the screen", 5, || run.shown().contains("a2b"));
        // the same pty as before
        let ttys: Vec<String> = run.shown().lines().filter(|l| l.starts_with("/dev/")).map(str::to_string).collect();
        assert!(ttys.len() == 2 && ttys[0] == ttys[1], "{ttys:?}");
        // Ctrl+C reaches the program, and who is in front is known
        let shell = unsafe { libc::tcgetpgrp(program_fd(&run.term).unwrap()) };
        run.term.feed_child(b"sh -c 'echo now$((2+7)); read x'\n");
        pump("a program in front", 5, || run.text().contains("now9"));
        assert_ne!(unsafe { libc::tcgetpgrp(program_fd(&run.term).unwrap()) }, shell);
        run.term.feed_child(b"\x03");
        pump("the shell in front", 5, || unsafe { libc::tcgetpgrp(program_fd(&run.term).unwrap()) } == shell);
        // a new size
        run.term.set_size(101, 31);
        run.term.feed_child(b"stty size\n");
        pump("the new size", 5, || run.text().contains("31 101"));
        // nobody listens, then somebody again: the same relay
        tap.listen(None);
        run.term.feed_child(b"echo not$((3+4))heard\n");
        pump("it on the screen", 5, || run.shown().contains("not7heard"));
        let again = run.listen();
        assert!(Arc::ptr_eq(&again.listener, &tap.listener));
        run.term.feed_child(b"echo again$((4+4))\n");
        pump("again", 5, || run.text().contains("again8"));
        assert!(!run.text().contains("not7heard"));
        // a long paste goes in whole
        let long = "x".repeat(60_000);
        run.term.feed_child(format!("cat > /dev/null <<'E'\n{}\nE\necho got$((5+5))\n", long.as_bytes().chunks(500).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("\n")).as_bytes());
        pump("the paste", 10, || run.text().contains("got10"));
        run.term.feed_child(b"exit\n");
        pump("the end", 5, || run.ended.get());
        pump("the relay's end", 5, || !tap.is_on());
    }

    fn a_flood_is_all_there() {
        // begun in the middle of it: no line is lost from there on
        let run = Run::new(&["/bin/sh", "-c", "seq -f 'line %07g of a flood' 1 200000; echo done; sleep 60"]);
        pump("the flood", 5, || run.shown().contains("of a flood"));
        run.listen();
        pump("its end", 20, || run.text().contains("done"));
        let text = run.text();
        let nums: Vec<u32> = text.lines().filter_map(|l| l.strip_prefix("line ")?.split(' ').next()?.parse().ok()).collect();
        let first = nums[1];
        assert!(first < 190_000, "{first}");
        assert!(nums[1..].iter().copied().eq(first..=200_000));
        pump("the end on the screen", 10, || run.shown().contains("0200000 of a flood\ndone"));
    }

    fn the_last_words_are_shown() {
        for i in 0..20 {
            let run = Run::new(&["/bin/sh", "-c", "read x; seq 1 3000; echo last words"]);
            run.listen();
            run.term.feed_child(b"\n");
            pump("the end", 5, || run.ended.get());
            pump("the last words", 2, || run.shown().contains("3000\nlast words"));
            assert!(run.text().ends_with("3000\r\nlast words\r\n"), "{i}");
        }
    }

    fn a_closed_terminal_ends_its_program() {
        let run = Run::new(&["/bin/sh", "-c", "echo pid $$; exec sleep 300"]);
        pump("its pid", 5, || run.shown().contains("pid "));
        let pid: i32 = run.shown().split("pid ").nth(1).and_then(|s| s.split_whitespace().next()?.parse().ok()).unwrap();
        let tap = run.listen();
        drop(run);
        pump("the program's end", 5, || unsafe { libc::kill(pid, 0) } != 0);
        pump("the relay's end", 5, || !tap.is_on());
    }
}
