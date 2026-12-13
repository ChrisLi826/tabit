//! Native Rust GLib / GObject event & signal trampolines (zero RWX `libffi` leak).

use crate::gtk::GtkAllocation;
use libc::{c_char, c_int, c_uint, c_ulong, c_void};
use std::ffi::CString;

extern "C" {
    fn g_idle_add_full(
        priority: c_int,
        func: extern "C" fn(*mut c_void) -> c_int,
        data: *mut c_void,
        notify: Option<extern "C" fn(*mut c_void)>,
    ) -> c_uint;
    fn g_timeout_add_full(
        priority: c_int,
        interval_ms: c_uint,
        func: extern "C" fn(*mut c_void) -> c_int,
        data: *mut c_void,
        notify: Option<extern "C" fn(*mut c_void)>,
    ) -> c_uint;
    fn g_source_remove(tag: c_uint) -> c_int;
    fn g_signal_connect_data(
        instance: *mut c_void,
        detailed_signal: *const c_char,
        c_handler: *const c_void,
        data: *mut c_void,
        destroy_data: Option<extern "C" fn(*mut c_void, *mut c_void)>,
        connect_flags: c_int,
    ) -> c_ulong;
}

const G_PRIORITY_DEFAULT_IDLE: c_int = 200;
const G_PRIORITY_DEFAULT: c_int = 0;

unsafe extern "C" fn drop_box<T>(ptr: *mut c_void) {
    if !ptr.is_null() {
        drop(Box::from_raw(ptr as *mut T));
    }
}

extern "C" fn drop_idle_box<F: FnOnce()>(ptr: *mut c_void) {
    unsafe { drop_box::<Option<F>>(ptr) };
}

extern "C" fn idle_trampoline<F: FnOnce()>(ptr: *mut c_void) -> c_int {
    let slot = unsafe { &mut *(ptr as *mut Option<F>) };
    if let Some(f) = slot.take() {
        f();
    }
    0 // G_SOURCE_REMOVE
}

/// Schedule a one-shot closure on the GTK/GLib main loop thread with zero RWX memory allocation.
pub fn idle_add<F: FnOnce() + Send + 'static>(func: F) -> c_uint {
    let data = Box::into_raw(Box::new(Some(func))) as *mut c_void;
    unsafe {
        g_idle_add_full(
            G_PRIORITY_DEFAULT_IDLE,
            idle_trampoline::<F>,
            data,
            Some(drop_idle_box::<F>),
        )
    }
}

extern "C" fn drop_timeout_box<F: FnMut() -> bool>(ptr: *mut c_void) {
    unsafe { drop_box::<F>(ptr) };
}

extern "C" fn timeout_trampoline<F: FnMut() -> bool>(ptr: *mut c_void) -> c_int {
    let cb = unsafe { &mut *(ptr as *mut F) };
    i32::from(cb())
}

/// Schedule a repeating timer (`true` = keep running, `false` = stop & free).
pub fn timeout_add<F: FnMut() -> bool + 'static>(interval_ms: u32, func: F) -> c_uint {
    let data = Box::into_raw(Box::new(func)) as *mut c_void;
    unsafe {
        g_timeout_add_full(
            G_PRIORITY_DEFAULT,
            interval_ms,
            timeout_trampoline::<F>,
            data,
            Some(drop_timeout_box::<F>),
        )
    }
}

pub fn source_remove(id: c_uint) -> bool {
    if id == 0 {
        return false;
    }
    unsafe { g_source_remove(id) != 0 }
}

extern "C" fn destroy_signal_box<T>(data: *mut c_void, _closure: *mut c_void) {
    unsafe { drop_box::<T>(data) };
}

extern "C" fn void0_trampoline<F: FnMut()>(widget: *mut c_void, data: *mut c_void) {
    let _ = widget;
    let cb = unsafe { &mut *(data as *mut F) };
    cb();
}

extern "C" fn widget_arg_trampoline<F: FnMut(*mut c_void)>(
    _sender: *mut c_void,
    arg: *mut c_void,
    data: *mut c_void,
) {
    let cb = unsafe { &mut *(data as *mut F) };
    cb(arg);
}

extern "C" fn bool_event_trampoline<F: FnMut(*mut c_void) -> bool>(
    _sender: *mut c_void,
    event: *mut c_void,
    data: *mut c_void,
) -> c_int {
    let cb = unsafe { &mut *(data as *mut F) };
    i32::from(cb(event))
}

extern "C" fn int_arg_trampoline<F: FnMut(c_int)>(
    _sender: *mut c_void,
    arg: c_int,
    data: *mut c_void,
) {
    let cb = unsafe { &mut *(data as *mut F) };
    cb(arg);
}

extern "C" fn size_alloc_trampoline<F: FnMut(GtkAllocation)>(
    _sender: *mut c_void,
    alloc: *const GtkAllocation,
    data: *mut c_void,
) {
    if !alloc.is_null() {
        let cb = unsafe { &mut *(data as *mut F) };
        cb(unsafe { *alloc });
    }
}

fn connect_raw<T>(
    instance: *mut c_void,
    signal: &str,
    handler: *const c_void,
    boxed: T,
) -> c_ulong {
    let Ok(cs) = CString::new(signal) else {
        return 0;
    };
    let data = Box::into_raw(Box::new(boxed)) as *mut c_void;
    unsafe {
        g_signal_connect_data(
            instance,
            cs.as_ptr(),
            handler,
            data,
            Some(destroy_signal_box::<T>),
            0,
        )
    }
}

/// Connect zero-arg UI signal (`clicked`, `activate`, `destroy`, `changed`, `toggled`, etc.).
pub fn connect_void<F: FnMut() + 'static>(instance: *mut c_void, signal: &str, func: F) -> c_ulong {
    connect_raw(
        instance,
        signal,
        void0_trampoline::<F> as *const c_void,
        func,
    )
}

/// Connect one-pointer-arg signal (`row-selected`, etc.).
pub fn connect_ptr<F: FnMut(*mut c_void) + 'static>(
    instance: *mut c_void,
    signal: &str,
    func: F,
) -> c_ulong {
    connect_raw(
        instance,
        signal,
        widget_arg_trampoline::<F> as *const c_void,
        func,
    )
}

/// Connect GDK event signal returning bool (`key-press-event`, `button-press-event`, `delete-event`).
pub fn connect_event<F: FnMut(*mut c_void) -> bool + 'static>(
    instance: *mut c_void,
    signal: &str,
    func: F,
) -> c_ulong {
    connect_raw(
        instance,
        signal,
        bool_event_trampoline::<F> as *const c_void,
        func,
    )
}

/// Connect `child-exited` (`status: c_int`) signal on `VteTerminal`.
pub fn connect_int<F: FnMut(c_int) + 'static>(
    instance: *mut c_void,
    signal: &str,
    func: F,
) -> c_ulong {
    connect_raw(
        instance,
        signal,
        int_arg_trampoline::<F> as *const c_void,
        func,
    )
}

/// Connect `size-allocate` signal receiving `GtkAllocation`.
pub fn connect_size_allocate<F: FnMut(GtkAllocation) + 'static>(
    instance: *mut c_void,
    func: F,
) -> c_ulong {
    connect_raw(
        instance,
        "size-allocate",
        size_alloc_trampoline::<F> as *const c_void,
        func,
    )
}
