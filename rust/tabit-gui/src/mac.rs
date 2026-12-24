//! What only a Mac has: the menu bar at the top of the screen. An app that
//! gives none leaves the last app's name there. GTK keeps the keys, so the
//! keys the menus show are handled in `TabitApp::command_key`.

use libc::{c_char, c_void};
use std::ffi::CStr;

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

/// Call it in the first thread, after GTK has started.
pub fn menu_bar() {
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
        line(own, c"Hide tabit", c"hide:", c"h");
        line(own, c"Hide Others", c"hideOtherApplications:", c"");
        line(own, c"Show All", c"unhideAllApplications:", c"");
        send1(own, c"addItem:", send(objc_getClass(c"NSMenuItem".as_ptr()), c"separatorItem"));
        // closing the window asks about unsaved notes, then ends tabit
        line(own, c"Quit tabit", c"performClose:", c"q");
        let window = add(c"Window");
        line(window, c"Minimize", c"performMiniaturize:", c"m");
        line(window, c"Zoom", c"performZoom:", c"");
        send1(app(), c"setMainMenu:", bar);
        send1(app(), c"setWindowsMenu:", window);
    }
}

/// Command+H.
pub fn hide() {
    unsafe { send1(app(), c"hide:", std::ptr::null_mut()) };
}
