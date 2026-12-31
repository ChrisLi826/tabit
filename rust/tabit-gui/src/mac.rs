//! What only a Mac has: the menu bar at the top of the screen. An app that
//! gives none leaves the last app's name there. GTK keeps the keys, so the
//! keys the menus show are handled in `TabitApp::command_key`.

use libc::{c_char, c_void};
use std::ffi::CStr;
use tabit_core::lang::tr;
use tabit_vte::gtk::cstr;

type Id = *mut c_void;

#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_msgSend();
}

/// `[to what]`. The method must take nothing.
unsafe fn send(to: Id, what: &CStr) -> Id {
    let f: extern "C" fn(Id, Id) -> Id = std::mem::transmute(objc_msgSend as *const ());
    f(to, sel_registerName(what.as_ptr()))
}

/// `[to what: arg]`. The method must take one object.
unsafe fn send1(to: Id, what: &CStr, arg: Id) -> Id {
    let f: extern "C" fn(Id, Id, Id) -> Id = std::mem::transmute(objc_msgSend as *const ());
    f(to, sel_registerName(what.as_ptr()), arg)
}

unsafe fn text(s: &CStr) -> Id {
    let f: extern "C" fn(Id, Id, *const c_char) -> Id = std::mem::transmute(objc_msgSend as *const ());
    f(objc_getClass(c"NSString".as_ptr()), sel_registerName(c"stringWithUTF8String:".as_ptr()), s.as_ptr())
}

unsafe fn new(class: &CStr) -> Id {
    send(send(objc_getClass(class.as_ptr()), c"alloc"), c"init")
}

/// Add a line that sends `action` to the window in front, or to the app.
unsafe fn line(menu: Id, title: &CStr, action: &CStr, key: &CStr) {
    let f: extern "C" fn(Id, Id, Id, Id, Id) -> Id = std::mem::transmute(objc_msgSend as *const ());
    f(menu, sel_registerName(c"addItemWithTitle:action:keyEquivalent:".as_ptr()), text(title), sel_registerName(action.as_ptr()), text(key));
}

unsafe fn app() -> Id {
    send(objc_getClass(c"NSApplication".as_ptr()), c"sharedApplication")
}

/// GTK's own windows (open a file, pick a folder) go by the locale, not by the
/// language picked in tabit. Set it for this thread's messages only: the
/// environment, and so the programs in the tabs, stay as they are.
fn gtk_words() {
    const ALL: libc::locale_t = -1isize as libc::locale_t; // LC_GLOBAL_LOCALE
    let name = if tabit_core::lang::is_chinese() { c"zh_TW.UTF-8" } else { c"en_US.UTF-8" };
    unsafe {
        let base = libc::duplocale(ALL);
        let new = libc::newlocale(libc::LC_MESSAGES_MASK, name.as_ptr(), base);
        if new.is_null() {
            libc::freelocale(base);
            return;
        }
        let old = libc::uselocale(new);
        if old != ALL {
            libc::freelocale(old);
        }
    }
}

/// Call it in the first thread, after GTK has started, and once more when
/// another language was picked.
pub fn menu_bar() {
    gtk_words();
    unsafe {
        let bar = new(c"NSMenu");
        let add = |title: &CStr| {
            let menu = new(c"NSMenu");
            send1(menu, c"setTitle:", text(title));
            let item = new(c"NSMenuItem");
            send1(item, c"setSubmenu:", menu);
            send1(bar, c"addItem:", item);
            menu
        };
        let own = add(c"tabit");
        line(own, &cstr(tr("Hide tabit")), c"hide:", c"h");
        line(own, &cstr(tr("Hide Others")), c"hideOtherApplications:", c"");
        line(own, &cstr(tr("Show All")), c"unhideAllApplications:", c"");
        send1(own, c"addItem:", send(objc_getClass(c"NSMenuItem".as_ptr()), c"separatorItem"));
        // closing the window asks about unsaved notes, then ends tabit
        line(own, &cstr(tr("Quit tabit")), c"performClose:", c"q");
        let window = add(&cstr(tr("Window")));
        line(window, &cstr(tr("Minimize")), c"performMiniaturize:", c"m");
        line(window, &cstr(tr("Zoom")), c"performZoom:", c"");
        send1(app(), c"setMainMenu:", bar);
        send1(app(), c"setWindowsMenu:", window);
    }
}

#[link(name = "ServiceManagement", kind = "framework")]
extern "C" {}

/// The app's own entry in System Settings > General > Login Items, where the
/// user can switch it off too.
unsafe fn login_item() -> Id {
    send(objc_getClass(c"SMAppService".as_ptr()), c"mainAppService")
}

/// SMAppServiceStatus: 1 is on, 2 is asked for but not allowed there.
unsafe fn login_status() -> isize {
    let f: extern "C" fn(Id, Id) -> isize = std::mem::transmute(objc_msgSend as *const ());
    f(login_item(), sel_registerName(c"status".as_ptr()))
}

pub fn starts_at_login() -> bool {
    unsafe { login_status() == 1 }
}

pub fn set_start_at_login(on: bool) -> Result<(), String> {
    if !std::env::current_exe().and_then(std::fs::canonicalize).is_ok_and(|e| e.to_string_lossy().contains(".app/Contents/MacOS/")) {
        return Err("only tabit.app can do this".into());
    }
    unsafe {
        let mut err: Id = std::ptr::null_mut();
        let f: extern "C" fn(Id, Id, *mut Id) -> i8 = std::mem::transmute(objc_msgSend as *const ());
        let what = if on { c"registerAndReturnError:" } else { c"unregisterAndReturnError:" };
        let ok = f(login_item(), sel_registerName(what.as_ptr()), &mut err) != 0;
        // switched off there by the user: only the user can switch it on again
        if on && login_status() == 2 {
            return Err("macOS keeps it off. Turn tabit on in System Settings > General > Login Items.".into());
        }
        if ok {
            return Ok(());
        }
        let words = if err.is_null() { err } else { send(send(err, c"localizedDescription"), c"UTF8String") };
        Err(if words.is_null() { "macOS refused it".into() } else { CStr::from_ptr(words.cast()).to_string_lossy().into_owned() })
    }
}

/// Command+H.
pub fn hide() {
    unsafe { send1(app(), c"hide:", std::ptr::null_mut()) };
}

#[cfg(test)]
mod tests {
    /// By hand: this test program as the main program of a throwaway app.
    #[test]
    #[ignore = "it changes this Mac's Login Items"]
    fn real_login_item() {
        super::set_start_at_login(true).unwrap();
        assert!(super::starts_at_login());
        super::set_start_at_login(false).unwrap();
        assert!(!super::starts_at_login());
    }

    #[test]
    fn a_program_that_is_no_app_is_told() {
        assert!(super::set_start_at_login(true).unwrap_err().contains("tabit.app"));
    }
}
