//! The programs that run now, in the shape of Linux's `/proc`. A Mac has no
//! `/proc`: there the same few facts come from its own calls. A `root` other
//! than `/proc` is a folder of files on both (the tests make such folders).

use std::fs;
use std::path::Path;

/// One open file of a program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fd {
    /// its number
    pub name: String,
    /// the path, or `socket:[id]`
    pub target: String,
}

/// A small text file below `/proc`: `PID/stat`, `PID/comm`,
/// `PID/fdinfo/N`, `PID/task/PID/children`, `net/tcp`.
pub fn text(path: &Path) -> Option<String> {
    #[cfg(target_os = "macos")]
    if let Ok(rest) = path.strip_prefix("/proc") {
        return mac::text(rest.to_str()?);
    }
    fs::read_to_string(path).ok()
}

pub fn pids(root: &Path) -> Vec<i32> {
    #[cfg(target_os = "macos")]
    if root == Path::new("/proc") {
        return mac::pids(mac::ALL, 0);
    }
    let Ok(rd) = fs::read_dir(root) else {
        return Vec::new();
    };
    rd.flatten().filter_map(|e| e.file_name().to_str().and_then(|n| n.parse().ok())).collect()
}

pub fn fds(root: &Path, pid: i32) -> Vec<Fd> {
    #[cfg(target_os = "macos")]
    if root == Path::new("/proc") {
        return mac::fds(pid);
    }
    let Ok(rd) = fs::read_dir(root.join(pid.to_string()).join("fd")) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| {
            let target = fs::read_link(e.path()).ok()?.to_string_lossy().into_owned();
            Some(Fd { name: e.file_name().to_string_lossy().into_owned(), target })
        })
        .collect()
}

/// The folder a program is in now.
pub fn cwd(pid: i32) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    #[cfg(target_os = "macos")]
    return mac::cwd(pid);
    #[cfg(not(target_os = "macos"))]
    fs::read_link(format!("/proc/{pid}/cwd")).ok().map(|p| p.to_string_lossy().into_owned())
}

/// Its command, each word ended by a zero byte.
pub fn cmdline(pid: i32) -> Vec<u8> {
    #[cfg(target_os = "macos")]
    return mac::cmdline(pid).unwrap_or_default();
    #[cfg(not(target_os = "macos"))]
    fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default()
}

/// The clock the start in `PID/stat` is given in, in seconds: since the
/// computer was started, on a Mac since 1970.
pub fn clock() -> f64 {
    #[cfg(target_os = "macos")]
    return std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    #[cfg(not(target_os = "macos"))]
    fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse().ok()))
        .unwrap_or(0.0)
}

#[cfg(target_os = "macos")]
mod mac {
    use super::Fd;
    use libc::{c_int, c_void};
    use std::mem::{size_of, MaybeUninit};
    use std::process::{Command, Stdio};

    // <sys/proc_info.h>
    pub const ALL: u32 = 1;
    const CHILDREN_OF: u32 = 6;
    const FD_PATH: c_int = 2;

    #[repr(C)]
    struct FdPath {
        openflags: u32,
        _status: u32,
        _offset: i64,
        _kind: i32,
        _guard: u32,
        file: libc::vnode_info_path,
    }

    pub fn pids(which: u32, of: u32) -> Vec<i32> {
        let room = unsafe { libc::proc_listpids(which, of, std::ptr::null_mut(), 0) };
        if room <= 0 {
            return Vec::new();
        }
        // some more may start in between
        let mut buf = vec![0i32; room as usize / 4 + 32];
        let got = unsafe { libc::proc_listpids(which, of, buf.as_mut_ptr().cast(), (buf.len() * 4) as c_int) };
        buf.truncate(got.max(0) as usize / 4);
        buf.retain(|&p| p > 0);
        buf
    }

    /// `T` must be the struct the system fills in for `flavor`.
    unsafe fn info<T>(pid: i32, flavor: c_int, arg: u64) -> Option<T> {
        let mut v = MaybeUninit::<T>::zeroed();
        let size = size_of::<T>() as c_int;
        (libc::proc_pidinfo(pid, flavor, arg, v.as_mut_ptr().cast(), size) == size).then(|| v.assume_init())
    }

    /// The letters up to the first zero.
    fn word<T>(raw: &T) -> String {
        let b = unsafe { std::slice::from_raw_parts((raw as *const T).cast::<u8>(), size_of::<T>()) };
        String::from_utf8_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]).into_owned()
    }

    fn about(pid: i32) -> Option<(String, libc::proc_bsdinfo)> {
        // 1: also one that has ended and nobody waited for
        let i: libc::proc_bsdinfo = unsafe { info(pid, libc::PROC_PIDTBSDINFO, 1) }?;
        let long = word(&i.pbi_name);
        Some((if long.is_empty() { word(&i.pbi_comm) } else { long }, i))
    }

    pub fn text(path: &str) -> Option<String> {
        if path == "net/tcp" {
            return listening();
        }
        let (pid, what) = path.split_once('/')?;
        let pid: i32 = pid.parse().ok()?;
        if let Some(fd) = what.strip_prefix("fdinfo/") {
            let f = fd_path(pid, fd.parse().ok()?)?;
            // FREAD 1 and FWRITE 2, not O_RDONLY 0 and O_WRONLY 1
            return Some(format!("flags:\t0{}\n", if f.openflags & 2 != 0 { 1 } else { 0 }));
        }
        match what {
            "comm" => about(pid).map(|(name, _)| name + "\n"),
            "stat" => {
                let (name, i) = about(pid)?;
                let state = ['?', 'I', 'R', 'S', 'T', 'Z'].get(i.pbi_status as usize).unwrap_or(&'?');
                let start = i.pbi_start_tvsec * 100 + i.pbi_start_tvusec / 10_000;
                Some(format!("{pid} ({name}) {state} {} {}{} {start}\n", i.pbi_ppid, i.pbi_pgid, " 0".repeat(16)))
            }
            _ if what == format!("task/{pid}/children") => {
                Some(pids(CHILDREN_OF, pid as u32).iter().map(|p| format!("{p} ")).collect())
            }
            _ => None,
        }
    }

    fn fd_path(pid: i32, fd: i32) -> Option<FdPath> {
        let mut v = MaybeUninit::<FdPath>::zeroed();
        let size = size_of::<FdPath>() as c_int;
        let got = unsafe { libc::proc_pidfdinfo(pid, fd, FD_PATH, v.as_mut_ptr().cast::<c_void>(), size) };
        (got == size).then(|| unsafe { v.assume_init() })
    }

    /// A name for a socket: digits only, as the ones of Linux.
    fn socket(pid: i32, fd: i32) -> String {
        format!("{pid}{fd:06}")
    }

    pub fn fds(pid: i32) -> Vec<Fd> {
        let one = size_of::<libc::proc_fdinfo>();
        let room = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        if room <= 0 {
            return Vec::new();
        }
        let mut buf: Vec<libc::proc_fdinfo> = Vec::with_capacity(room as usize / one + 16);
        let size = (buf.capacity() * one) as c_int;
        let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, buf.as_mut_ptr().cast(), size) };
        unsafe { buf.set_len(got.max(0) as usize / one) };
        buf.iter()
            .filter_map(|f| {
                let target = match f.proc_fdtype as c_int {
                    libc::PROX_FDTYPE_VNODE => word(&fd_path(pid, f.proc_fd)?.file.vip_path),
                    libc::PROX_FDTYPE_SOCKET => format!("socket:[{}]", socket(pid, f.proc_fd)),
                    _ => return None,
                };
                Some(Fd { name: f.proc_fd.to_string(), target })
            })
            .collect()
    }

    /// The ports programs of this user listen on, as lines of `net/tcp`.
    fn listening() -> Option<String> {
        let out = Command::new("/usr/sbin/lsof")
            .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpfn"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        Some(tcp_lines(&String::from_utf8_lossy(&out.stdout)))
    }

    /// `p123`, then for each socket `f12` and `n127.0.0.1:8080`.
    pub fn tcp_lines(lsof: &str) -> String {
        let (mut pid, mut fd, mut out) = (0, 0, String::new());
        for l in lsof.lines() {
            match (l.get(..1), l.get(1..)) {
                (Some("p"), Some(v)) => pid = v.parse().unwrap_or(0),
                (Some("f"), Some(v)) => fd = v.parse().unwrap_or(0),
                (Some("n"), Some(v)) => {
                    if let Some(port) = v.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()) {
                        out.push_str(&format!("0: 0:{port:04X} 0:0 0A 0 0 0 0 0 {}\n", socket(pid, fd)));
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub fn cwd(pid: i32) -> Option<String> {
        let i: libc::proc_vnodepathinfo = unsafe { info(pid, libc::PROC_PIDVNODEPATHINFO, 0) }?;
        Some(word(&i.pvi_cdir.vip_path)).filter(|p| !p.is_empty())
    }

    pub fn cmdline(pid: i32) -> Option<Vec<u8>> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut size = 0usize;
        let mut ask = |buf: *mut c_void, size: &mut usize| unsafe {
            libc::sysctl(mib.as_mut_ptr(), 3, buf, size, std::ptr::null_mut(), 0) == 0
        };
        if !ask(std::ptr::null_mut(), &mut size) {
            return None;
        }
        let mut buf = vec![0u8; size];
        if !ask(buf.as_mut_ptr().cast(), &mut size) {
            return None;
        }
        buf.truncate(size);
        // how many words, the program's path, zeros, the words, the environment
        let n = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?).max(0) as usize;
        let rest = &buf[4..];
        let path = rest.iter().position(|&c| c == 0)?;
        let first = path + rest[path..].iter().position(|&c| c != 0)?;
        let mut out = Vec::new();
        for w in rest[first..].split(|&c| c == 0).take(n) {
            out.extend_from_slice(w);
            out.push(0);
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    fn proc(rest: &str) -> Option<String> {
        text(&Path::new("/proc").join(rest))
    }

    /// The real system, the same facts on Linux and on a Mac.
    #[test]
    fn a_program_of_ours_is_seen() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("tabit-procs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let before = clock();
        let out = fs::File::create(dir.join("out")).unwrap();
        let mut kid = Command::new("sleep").arg("7").current_dir(&dir).stdin(Stdio::null()).stdout(out).spawn().unwrap();
        let (me, pid) = (std::process::id() as i32, kid.id() as i32);
        let root = Path::new("/proc");
        // spawn() returns a moment too early: its words are still ours, then
        // none, then its own
        for _ in 0..500 {
            if cmdline(pid) == b"sleep\x007\0" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(pids(root).contains(&pid) && pids(root).contains(&me));
        assert_eq!(cwd(pid).as_deref(), dir.to_str());
        assert_eq!(cmdline(pid), b"sleep\x007\0");
        assert_eq!(proc(&format!("{pid}/comm")).as_deref(), Some("sleep\n"));
        let stat = proc(&format!("{pid}/stat")).unwrap();
        let f: Vec<&str> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
        assert_eq!(f[1], me.to_string(), "its parent");
        let start = f[19].parse::<f64>().unwrap() / 100.0;
        assert!((start - before).abs() < 2.0, "{start} {before}");
        let files = fds(root, pid);
        let to = files.iter().find(|f| f.name == "1").unwrap();
        assert_eq!(Path::new(&to.target), dir.join("out"));
        let writes = |n: &str| u32::from_str_radix(proc(&format!("{pid}/fdinfo/{n}")).unwrap().lines().find_map(|l| l.strip_prefix("flags:")).unwrap().trim(), 8).unwrap() & 3 != 0;
        assert!(writes("1") && !writes("0"));
        kid.kill().unwrap();
        // ended, and still there for its parent
        for _ in 0..100 {
            if proc(&format!("{pid}/stat")).is_some_and(|s| s.contains(") Z ")) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(proc(&format!("{pid}/stat")).unwrap().contains(") Z "));
        kid.wait().unwrap();
        assert_eq!((cwd(pid), cmdline(pid), proc(&format!("{pid}/stat"))), (None, Vec::new(), None));
        assert_eq!((cwd(0), cwd(i32::MAX)), (None, None));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_port_is_found_by_its_socket() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let ports = crate::bg_tasks::tcp_listen_ports(Path::new("/proc"));
        let me = fds(Path::new("/proc"), std::process::id() as i32);
        let ours = me.iter().filter_map(|f| ports.get(f.target.strip_prefix("socket:[")?.strip_suffix(']')?));
        assert!(ours.copied().collect::<Vec<u16>>().contains(&port));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn lsof_is_read() {
        let mut got = std::collections::HashMap::new();
        crate::bg_tasks::parse_tcp_listen(&mac::tcp_lines("p12\nf3\nn127.0.0.1:8080\nf4\nn*:443\np77\nf9\nn[::1]:65535\n"), &mut got);
        assert_eq!(got, [("12000003", 8080), ("12000004", 443), ("77000009", 65535)].map(|(a, b)| (a.to_string(), b)).into());
    }
}
