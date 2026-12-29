//! tabit.app as a Mac gets it: one app that is dragged to Applications, with
//! GTK, VTE, tmux, the page files and the small programs inside. Nothing runs
//! an installer, so tabit puts the files where they are looked for when it
//! starts. `install-mac.sh` has it do the same (`tabit --settle`).

use std::ffi::{c_int, c_void};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The app this program runs from, and the environment it had before.
pub struct Own {
    /// `tabit.app/Contents`; None for a program that cargo built
    contents: Option<PathBuf>,
    before: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

/// The small programs, and the folder of the user each one goes to.
const PROGRAMS: [(&str, &str); 3] = [
    ("tty_shim", ".local/bin"),
    ("tabit-tabs", ".local/bin"),
    ("grok_status_hook", ".local/share/tabit"),
];

impl Own {
    /// Point GTK at the parts inside the app, and add the app's tmux behind
    /// the user's own. Call it before any thread starts.
    pub fn start() -> Own {
        // ~/.local/bin/tabit is a link into the app
        let exe = std::env::current_exe().and_then(fs::canonicalize).unwrap_or_default();
        let contents = exe.ancestors().nth(2).filter(|c| c.join("Resources/share/chat.html").is_file()).map(Path::to_path_buf);
        let mut own = Own { contents, before: Vec::new() };
        let Some(c) = own.contents.clone() else { return own };
        let helpers = c.join("Helpers");
        if helpers.join("tmux").is_file() {
            let path = std::env::var("PATH").unwrap_or_default();
            if !path.split(':').any(|d| !d.contains("/tabit.app/") && Path::new(d).join("tmux").is_file()) {
                // the app's ncurses looks in Homebrew's folder, which this Mac
                // does not have; the empty word keeps the usual places
                std::env::set_var("TERMINFO_DIRS", ":/usr/share/terminfo");
            }
            if let Some(p) = path_with(&path, &helpers.to_string_lossy()) {
                std::env::set_var("PATH", p);
            }
        }
        let res = c.join("Resources");
        if res.join("gtk").is_dir() {
            let data = std::env::var("XDG_DATA_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or("/usr/local/share:/usr/share".into());
            own.set("XDG_DATA_DIRS", &format!("{}:{data}", res.join("gtk").display()));
            own.set("GSETTINGS_SCHEMA_DIR", &res.join("gtk/glib-2.0/schemas").to_string_lossy());
            own.set("GDK_PIXBUF_MODULE_FILE", &res.join("loaders.cache").to_string_lossy());
            own.set("GTK_IM_MODULE_FILE", &res.join("immodules.cache").to_string_lossy());
        }
        own
    }

    fn set(&mut self, name: &'static str, value: &str) {
        self.before.push((name, std::env::var_os(name)));
        std::env::set_var(name, value);
    }

    /// GTK has started: have it read those files now, then put the
    /// environment back. A GTK program started in a tab has its own files.
    pub fn loaded(&self) {
        if self.before.is_empty() {
            return;
        }
        extern "C" {
            fn gdk_pixbuf_get_formats() -> *mut c_void;
            fn g_slist_free(list: *mut c_void);
            fn g_settings_schema_source_get_default() -> *mut c_void;
            fn gtk_icon_theme_get_default() -> *mut c_void;
            fn gtk_icon_theme_has_icon(theme: *mut c_void, name: *const libc::c_char) -> c_int;
            fn gtk_im_multicontext_new() -> *mut c_void;
            fn gtk_im_context_reset(im: *mut c_void);
            fn g_object_unref(o: *mut c_void);
        }
        unsafe {
            g_slist_free(gdk_pixbuf_get_formats());
            g_settings_schema_source_get_default();
            gtk_icon_theme_has_icon(gtk_icon_theme_get_default(), c"window-close".as_ptr());
            let im = gtk_im_multicontext_new();
            gtk_im_context_reset(im);
            g_object_unref(im);
        }
        for (name, old) in &self.before {
            match old {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
    }

    /// Put the app's files where tabit and the AI tabs look for them.
    pub fn settle(&self) -> Result<(), String> {
        let Some(c) = &self.contents else { return Ok(()) };
        // opened inside the disk image, or (macOS does that to an app that was
        // not moved since its download) from a copy that goes away again
        if c.starts_with("/Volumes") || c.components().any(|p| p.as_os_str() == "AppTranslocation") {
            return Err("Drag tabit to the Applications folder first, then open it there.".into());
        }
        let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()).ok_or("there is no home folder")?;
        settle_in(c, &home).map_err(|e| format!("tabit could not put its files in {}: {e}", home.join(".local").display()))
    }
}

/// `path` with `dir` as its last folder; an older place of the app goes. None
/// when it is so already.
fn path_with(path: &str, dir: &str) -> Option<String> {
    let mut all: Vec<&str> = path.split(':').filter(|d| !d.is_empty() && !d.ends_with("/tabit.app/Contents/Helpers")).collect();
    all.push(dir);
    Some(all.join(":")).filter(|p| p != path)
}

fn settle_in(contents: &Path, home: &Path) -> io::Result<()> {
    let share = home.join(".local/share/tabit");
    let from = contents.join("Resources/share");
    for e in fs::read_dir(&from)? {
        let e = e?;
        let to = share.join(e.file_name());
        if e.file_type()?.is_dir() {
            put_folder(&e.path(), &to)?;
        } else {
            put(&e.path(), &to, 0o644)?;
        }
    }
    for (name, folder) in PROGRAMS {
        put(&contents.join("Helpers").join(name), &home.join(folder).join(name), 0o755)?;
    }
    // these two have windows, so they need the libraries beside them
    link(&contents.join("MacOS/tabit"), &home.join(".local/bin/tabit"))?;
    link(&contents.join("Helpers/sudo_askpass"), &share.join("sudo_askpass"))
}

/// Have `at` be a link to `to`, in one step.
fn link(to: &Path, at: &Path) -> io::Result<()> {
    if fs::read_link(at).ok().as_deref() == Some(to) {
        return Ok(());
    }
    let name = at.file_name().unwrap_or_default().to_string_lossy();
    let new = at.with_file_name(format!(".{name}.new.{}", std::process::id()));
    let _ = fs::remove_file(&new);
    std::os::unix::fs::symlink(to, &new)?;
    fs::rename(&new, at)
}

/// Copy a file unless it is there already. The new one takes the old one's
/// place in one step: a program that runs keeps the file it started from. It
/// is written, not cloned, so a browser's "downloaded" mark stays behind:
/// macOS would not start a marked helper.
fn put(from: &Path, to: &Path, mode: u32) -> io::Result<()> {
    let new = fs::read(from)?;
    if fs::read(to).is_ok_and(|old| old == new) && fs::metadata(to)?.permissions().mode() & 0o777 == mode {
        return Ok(());
    }
    let dir = to.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(dir)?;
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.new.{}", std::process::id()));
    let done = fs::write(&tmp, new)
        .and_then(|()| fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)))
        .and_then(|()| fs::rename(&tmp, to));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

/// `put` for a folder that is all ours: what the app no longer has goes.
fn put_folder(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    let mut names = Vec::new();
    for e in fs::read_dir(from)? {
        let e = e?;
        names.push(e.file_name());
        let there = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            put_folder(&e.path(), &there)?;
        } else {
            put(&e.path(), &there, 0o644)?;
        }
    }
    for e in fs::read_dir(to)? {
        let e = e?;
        if !names.contains(&e.file_name()) {
            if e.file_type()?.is_dir() {
                fs::remove_dir_all(e.path())?;
            } else {
                fs::remove_file(e.path())?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_s_tmux_comes_last_and_once() {
        let new = "/Applications/tabit.app/Contents/Helpers";
        assert_eq!(path_with("/usr/bin:/bin", new), Some(format!("/usr/bin:/bin:{new}")));
        assert_eq!(path_with(&format!("/usr/bin:{new}"), new), None);
        let moved = "/u/Applications/tabit.app/Contents/Helpers:/usr/bin";
        assert_eq!(path_with(moved, new), Some(format!("/usr/bin:{new}")));
    }

    #[test]
    fn the_app_puts_its_files_in_place_and_keeps_the_user_s() {
        let d = std::env::temp_dir().join(format!("settle-{}", std::process::id()));
        let (c, home) = (d.join("tabit.app/Contents"), d.join("home"));
        let share = home.join(".local/share/tabit");
        let write = |p: PathBuf, s: &str| {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, s).unwrap();
        };
        write(c.join("Resources/share/chat.html"), "new");
        write(c.join("Resources/share/vendor/a/x.js"), "x");
        write(c.join("MacOS/tabit"), "");
        for (name, _) in PROGRAMS {
            write(c.join("Helpers").join(name), name);
        }
        write(share.join("chat.html"), "old");
        write(share.join("vendor/gone.js"), "");
        write(share.join("chats/keep"), "mine");
        write(home.join(".local/bin/tabit"), "an older tabit");
        settle_in(&c, &home).unwrap();
        let read = |p: &str| fs::read_to_string(home.join(p)).unwrap();
        assert_eq!(read(".local/share/tabit/chat.html"), "new");
        assert_eq!(read(".local/share/tabit/vendor/a/x.js"), "x");
        assert_eq!(read(".local/share/tabit/chats/keep"), "mine");
        assert!(!share.join("vendor/gone.js").exists());
        assert_eq!(fs::read_link(home.join(".local/bin/tabit")).unwrap(), c.join("MacOS/tabit"));
        assert_eq!(fs::read_link(share.join("sudo_askpass")).unwrap(), c.join("Helpers/sudo_askpass"));
        let shim = home.join(".local/bin/tty_shim");
        assert_eq!(fs::metadata(&shim).unwrap().permissions().mode() & 0o777, 0o755);
        // a second start writes nothing
        let at = |p: &Path| fs::metadata(p).unwrap().modified().unwrap();
        let first = (at(&shim), at(&share.join("chat.html")));
        settle_in(&c, &home).unwrap();
        assert_eq!((at(&shim), at(&share.join("chat.html"))), first);
        fs::remove_dir_all(&d).unwrap();
    }
}
