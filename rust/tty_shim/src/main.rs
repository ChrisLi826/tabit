//! Keep tmux's "what terminal is this?" question off the pane.
//!
//! Mirrors tty_shim.py with zero runtime dependencies so each tmux tab does
//! not pay ~9.5 MB RSS (~3.5 MB PSS) for a Python interpreter.

use std::env;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_ulong, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

// Longer strings first: ESC [ > 0 c / ESC [ > 0 q before shorter forms.
// ESC [ > 4 ; 2 m (modifyOtherKeys) must pass through untouched.
const QUERIES: [&[u8]; 4] = [b"\x1b[>0c", b"\x1b[>0q", b"\x1b[>c", b"\x1b[>q"];

/// The numbers that differ from system to system.
#[cfg(not(target_os = "macos"))]
mod sys {
    use super::{c_int, c_ulong};
    pub const O_NOCTTY: c_int = 0o400;
    pub const O_NONBLOCK: c_int = 0o4000;
    pub const TIOCSCTTY: c_ulong = 0x540e;
    pub const TIOCGWINSZ: c_ulong = 0x5413;
    pub const TIOCSWINSZ: c_ulong = 0x5414;
    pub const SIGCHLD: c_int = 17;
}
#[cfg(target_os = "macos")]
mod sys {
    use super::{c_int, c_ulong};
    pub const O_NOCTTY: c_int = 0x20000;
    pub const O_NONBLOCK: c_int = 4;
    pub const TIOCSCTTY: c_ulong = 0x2000_7461;
    pub const TIOCGWINSZ: c_ulong = 0x4008_7468;
    pub const TIOCSWINSZ: c_ulong = 0x8008_7467;
    pub const SIGCHLD: c_int = 20;
}
use sys::*;

/// A Mac throws away what a terminal still holds a moment after the last
/// program has closed it. Linux keeps it until it is read.
const DROPS_LAST_WORDS: bool = cfg!(target_os = "macos");
const WNOHANG: c_int = 1;

const O_RDWR: c_int = 2;
const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
const TCSANOW: c_int = 0;

const SIGHUP: c_int = 1;
const SIGPIPE: c_int = 13;
const SIGTERM: c_int = 15;
const SIGWINCH: c_int = 28;
const SIG_IGN: usize = 1;

const POLLIN: i16 = 1;
const POLLERR: i16 = 8;
const POLLHUP: i16 = 16;
const EINTR: c_int = 4;

static WAKE_WRITE_FD: AtomicI32 = AtomicI32::new(-1);
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

#[repr(C)]
#[derive(Clone, Copy)]
struct WinSize {
    ws_row: u16,
    ws_col: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
}

/// Room for the system's own (60 bytes on Linux, 72 on a Mac), aligned for both.
#[repr(C, align(8))]
struct Termios([u32; 32]);

#[repr(C)]
#[derive(Clone, Copy)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

extern "C" {
    fn posix_openpt(flags: c_int) -> c_int;
    fn grantpt(fd: c_int) -> c_int;
    fn unlockpt(fd: c_int) -> c_int;
    fn ptsname_r(fd: c_int, buf: *mut c_char, buflen: usize) -> c_int;
    fn open(pathname: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    fn pipe(fds: *mut c_int) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    fn isatty(fd: c_int) -> c_int;
    fn tcgetattr(fd: c_int, termios_p: *mut Termios) -> c_int;
    fn tcdrain(fd: c_int) -> c_int;
    fn tcsetattr(fd: c_int, optional_actions: c_int, termios_p: *const Termios) -> c_int;
    fn cfmakeraw(termios_p: *mut Termios);
    fn fork() -> c_int;
    fn setsid() -> c_int;
    fn dup2(oldfd: c_int, newfd: c_int) -> c_int;
    fn execvp(file: *const c_char, argv: *const *const c_char) -> c_int;
    fn _exit(status: c_int) -> !;
    fn kill(pid: c_int, sig: c_int) -> c_int;
    fn waitpid(pid: c_int, wstatus: *mut c_int, options: c_int) -> c_int;
    fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
    fn signal(signum: c_int, handler: usize) -> usize;
    #[cfg_attr(target_os = "macos", link_name = "__error")]
    fn __errno_location() -> *mut c_int;
}

fn last_errno() -> c_int {
    unsafe { *__errno_location() }
}

/// Strip primary/secondary DA queries. Holds trailing partial query prefixes
/// across reads so split escape sequences are removed cleanly.
pub fn strip_queries(buf: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut out = Vec::with_capacity(buf.len());
    let mut i = 0;
    let n = buf.len();
    while i < n {
        if buf[i] != 0x1b {
            out.push(buf[i]);
            i += 1;
            continue;
        }
        let rest = &buf[i..];
        if let Some(q) = QUERIES.iter().find(|&&q| rest.starts_with(q)) {
            i += q.len();
            continue;
        }
        if QUERIES.iter().any(|&q| q.starts_with(rest)) {
            break;
        }
        out.push(buf[i]);
        i += 1;
    }
    (out, buf[i..].to_vec())
}

extern "C" fn on_winch(_sig: c_int) {
    let wfd = WAKE_WRITE_FD.load(Ordering::Relaxed);
    if wfd >= 0 {
        let byte: u8 = b'w';
        unsafe {
            write(wfd, (&byte as *const u8).cast(), 1);
        }
    }
}

extern "C" fn on_stop(_sig: c_int) {
    STOP_REQUESTED.store(true, Ordering::Relaxed);
    let wfd = WAKE_WRITE_FD.load(Ordering::Relaxed);
    if wfd >= 0 {
        let byte: u8 = b'q';
        unsafe {
            write(wfd, (&byte as *const u8).cast(), 1);
        }
    }
}

fn set_nonblocking(fd: c_int) {
    unsafe {
        let flags = fcntl(fd, F_GETFL);
        if flags >= 0 {
            fcntl(fd, F_SETFL, flags | O_NONBLOCK);
        }
    }
}

fn make_raw_stdin() {
    unsafe {
        if isatty(0) == 0 {
            return;
        }
        let mut t = Termios([0u32; 32]);
        if tcgetattr(0, &mut t) == 0 {
            cfmakeraw(&mut t);
            tcsetattr(0, TCSANOW, &t);
        }
    }
}

fn copy_winsize(src_fd: c_int, dst_fd: c_int) {
    unsafe {
        let mut ws = WinSize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        if ioctl(src_fd, TIOCGWINSZ, &mut ws) == 0 {
            ioctl(dst_fd, TIOCSWINSZ, &ws);
        }
    }
}

fn open_pty() -> Option<(c_int, c_int)> {
    unsafe {
        let master = posix_openpt(O_RDWR | O_NOCTTY);
        if master < 0 {
            return None;
        }
        if grantpt(master) != 0 || unlockpt(master) != 0 {
            close(master);
            return None;
        }
        let mut name_buf = [0 as c_char; 256];
        if ptsname_r(master, name_buf.as_mut_ptr(), name_buf.len()) != 0 {
            close(master);
            return None;
        }
        let slave = open(name_buf.as_ptr(), O_RDWR | O_NOCTTY);
        if slave < 0 {
            close(master);
            return None;
        }
        let _ = CStr::from_ptr(name_buf.as_ptr());
        Some((master, slave))
    }
}

fn write_all(fd: c_int, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        let n = unsafe { write(fd, data.as_ptr().cast(), data.len()) };
        if n < 0 {
            if last_errno() == EINTR {
                continue;
            }
            return false;
        }
        data = &data[n as usize..];
    }
    true
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: tty_shim CMD...");
        std::process::exit(2);
    }

    let c_args: Vec<CString> = args
        .iter()
        .map(|s| CString::new(s.as_str()).unwrap_or_else(|_| CString::new("").unwrap()))
        .collect();
    let mut ptrs: Vec<*const c_char> = c_args.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());

    unsafe {
        signal(SIGPIPE, SIG_IGN);
    }
    make_raw_stdin();

    let Some((master, slave)) = open_pty() else {
        eprintln!("tty_shim: failed to allocate pty");
        std::process::exit(1);
    };
    copy_winsize(0, master);

    let pid = unsafe { fork() };
    if pid < 0 {
        unsafe {
            close(master);
            close(slave);
        }
        eprintln!("tty_shim: fork failed");
        std::process::exit(1);
    }

    if pid == 0 {
        unsafe {
            setsid();
            ioctl(slave, TIOCSCTTY, 0);
            dup2(slave, 0);
            dup2(slave, 1);
            dup2(slave, 2);
            close(master);
            if slave > 2 {
                close(slave);
            }
            execvp(ptrs[0], ptrs.as_ptr());
            _exit(127);
        }
    }

    let mut pipe_fds = [-1 as c_int; 2];
    // held open until the child has ended and its last words are read
    let mut held = if DROPS_LAST_WORDS { slave } else { -1 };
    let mut ended: Option<c_int> = None;
    unsafe {
        if held < 0 {
            close(slave);
        }
        if pipe(pipe_fds.as_mut_ptr()) == 0 {
            set_nonblocking(pipe_fds[0]);
            set_nonblocking(pipe_fds[1]);
            WAKE_WRITE_FD.store(pipe_fds[1], Ordering::Relaxed);
        }
        signal(SIGWINCH, on_winch as *const () as usize);
        signal(SIGTERM, on_stop as *const () as usize);
        signal(SIGHUP, on_stop as *const () as usize);
        if held >= 0 {
            signal(SIGCHLD, on_winch as *const () as usize);
            on_winch(0); // it may have ended before this
        }
    }

    let wake_r = pipe_fds[0];
    let wake_w = pipe_fds[1];
    let mut hold: Vec<u8> = Vec::new();
    let mut buf = [0u8; 65536];

    loop {
        if held >= 0 && ended.is_none() {
            let mut st: c_int = 0;
            if unsafe { waitpid(pid, &mut st, WNOHANG) } == pid {
                ended = Some(st);
            }
        }
        if held >= 0 && ended.is_some() {
            let mut left = PollFd { fd: master, events: POLLIN, revents: 0 };
            if unsafe { poll(&mut left, 1, 0) } <= 0 {
                // all read: from here on as on Linux, until nobody has it open
                unsafe { close(held) };
                held = -1;
            }
        }
        let mut fds = [
            PollFd { fd: 0, events: POLLIN, revents: 0 },
            PollFd { fd: master, events: POLLIN, revents: 0 },
            PollFd { fd: wake_r, events: POLLIN, revents: 0 },
        ];
        let nfds = if wake_r >= 0 { 3 } else { 2 };
        let rc = unsafe { poll(fds.as_mut_ptr(), nfds, -1) };
        if rc < 0 {
            if last_errno() == EINTR {
                if STOP_REQUESTED.load(Ordering::Relaxed) {
                    break;
                }
                continue;
            }
            break;
        }

        if wake_r >= 0 && (fds[2].revents & POLLIN) != 0 {
            let mut drain = [0u8; 64];
            while unsafe { read(wake_r, drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
            if STOP_REQUESTED.load(Ordering::Relaxed) {
                break;
            }
            copy_winsize(0, master);
        }

        if (fds[1].revents & POLLIN) != 0 {
            let n = unsafe { read(master, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                if n < 0 && last_errno() == EINTR {
                    continue;
                }
                break;
            }
            let combined = if hold.is_empty() {
                buf[..n as usize].to_vec()
            } else {
                let mut tmp = Vec::with_capacity(hold.len() + n as usize);
                tmp.extend_from_slice(&hold);
                tmp.extend_from_slice(&buf[..n as usize]);
                tmp
            };
            let (out, next_hold) = strip_queries(&combined);
            hold = next_hold;
            if !out.is_empty() && !write_all(1, &out) {
                break;
            }
        } else if (fds[1].revents & (POLLHUP | POLLERR)) != 0 {
            break;
        }

        if (fds[0].revents & POLLIN) != 0 {
            let n = unsafe { read(0, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                if n < 0 && last_errno() == EINTR {
                    continue;
                }
                break;
            }
            if !write_all(master, &buf[..n as usize]) {
                break;
            }
        } else if (fds[0].revents & (POLLHUP | POLLERR)) != 0 {
            break;
        }
    }

    if !hold.is_empty() {
        let _ = write_all(1, &hold);
    }

    let mut status: c_int = ended.unwrap_or(0);
    unsafe {
        if DROPS_LAST_WORDS {
            if held >= 0 {
                close(held);
            }
            // a child that ends waits until its words are read, and nobody
            // reads them any more
            close(master);
        }
        if wake_r >= 0 {
            close(wake_r);
        }
        if wake_w >= 0 {
            WAKE_WRITE_FD.store(-1, Ordering::Relaxed);
            close(wake_w);
        }
        if ended.is_none() {
            kill(pid, SIGHUP);
            while waitpid(pid, &mut status, 0) < 0 {
                if last_errno() != EINTR {
                    status = 0;
                    break;
                }
            }
        }
        if !DROPS_LAST_WORDS {
            close(master);
        } else if !STOP_REQUESTED.load(Ordering::Relaxed) {
            tcdrain(1); // our own last words
        }
    }

    let sig = status & 0x7f;
    let code = if sig == 0 {
        (status >> 8) & 0xff
    } else if sig != 0x7f {
        128 + sig
    } else {
        0
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::strip_queries;

    #[test]
    fn drops_da_and_keeps_the_rest() {
        let (out, hold) = strip_queries(b"abc\x1b[>cdef");
        assert_eq!(out, b"abcdef");
        assert_eq!(hold, b"");
    }

    #[test]
    fn passes_modify_other_keys() {
        let raw = b"\x1b[>4;2mhello\x1b[>4m";
        let (out, hold) = strip_queries(raw);
        assert_eq!(out, raw);
        assert_eq!(hold, b"");
    }

    #[test]
    fn holds_a_cut_off_query() {
        let (out, hold) = strip_queries(b"xy\x1b[>");
        assert_eq!(out, b"xy");
        assert_eq!(hold, b"\x1b[>");
        let mut combined = hold;
        combined.extend_from_slice(b"cZ");
        let (out2, hold2) = strip_queries(&combined);
        assert_eq!(out2, b"Z");
        assert_eq!(hold2, b"");
    }

    #[test]
    fn drops_zero_form_and_name_query() {
        let (out, hold) = strip_queries(b"\x1b[>0c\x1b[>q\x1b[>0q.");
        assert_eq!(out, b".");
        assert_eq!(hold, b"");
    }
}
