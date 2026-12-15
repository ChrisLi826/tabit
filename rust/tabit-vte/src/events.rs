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

/// Run one callback that GLib called. A panic must not unwind into C (Rust
/// aborts the whole app then), so it is caught here, logged to stderr, and
/// `default` goes back to GLib instead.
pub fn guarded<R>(what: &str, default: R, f: impl FnOnce() -> R) -> R {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(e) => {
            let why = e
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| e.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".into());
            eprintln!("tabit: a {what} callback panicked ({why}); tabit goes on");
            // a payload whose own drop panics would abort: keep it
            std::mem::forget(e);
            default
        }
    }
}

unsafe extern "C" fn drop_box<T>(ptr: *mut c_void) {
    if !ptr.is_null() {
        guarded("free", (), || drop(Box::from_raw(ptr as *mut T)));
    }
}

extern "C" fn drop_idle_box<F: FnOnce()>(ptr: *mut c_void) {
    unsafe { drop_box::<Option<F>>(ptr) };
}

extern "C" fn idle_trampoline<F: FnOnce()>(ptr: *mut c_void) -> c_int {
    let slot = unsafe { &mut *(ptr as *mut Option<F>) };
    if let Some(f) = slot.take() {
        guarded("idle", (), f);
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
    // a timer that panicked stops: it would panic again at every tick
    i32::from(guarded("timeout", false, cb))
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
    guarded("signal", (), cb);
}

extern "C" fn widget_arg_trampoline<F: FnMut(*mut c_void)>(
    _sender: *mut c_void,
    arg: *mut c_void,
    data: *mut c_void,
) {
    let cb = unsafe { &mut *(data as *mut F) };
    guarded("signal", (), || cb(arg));
}

extern "C" fn bool_event_trampoline<F: FnMut(*mut c_void) -> bool>(
    _sender: *mut c_void,
    event: *mut c_void,
    data: *mut c_void,
) -> c_int {
    let cb = unsafe { &mut *(data as *mut F) };
    // FALSE: GTK's own handling goes on
    i32::from(guarded("event", false, || cb(event)))
}

extern "C" fn int_arg_trampoline<F: FnMut(c_int)>(
    _sender: *mut c_void,
    arg: c_int,
    data: *mut c_void,
) {
    let cb = unsafe { &mut *(data as *mut F) };
    guarded("signal", (), || cb(arg));
}

extern "C" fn size_alloc_trampoline<F: FnMut(GtkAllocation)>(
    _sender: *mut c_void,
    alloc: *const GtkAllocation,
    data: *mut c_void,
) {
    if !alloc.is_null() {
        let cb = unsafe { &mut *(data as *mut F) };
        let a = unsafe { *alloc };
        guarded("size-allocate", (), || cb(a));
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

#[allow(clippy::too_many_arguments)] // the exact C signal signature
extern "C" fn drag_data_trampoline<F: FnMut(*mut c_void, *mut c_void, c_uint)>(
    _widget: *mut c_void,
    context: *mut c_void,
    _x: c_int,
    _y: c_int,
    selection: *mut c_void,
    _info: c_uint,
    time: c_uint,
    data: *mut c_void,
) {
    let cb = unsafe { &mut *(data as *mut F) };
    guarded("drag-data", (), || cb(context, selection, time));
}

/// Connect `drag-data-received`: the callback gets
/// (GdkDragContext, GtkSelectionData, time).
pub fn connect_drag_data_received<F: FnMut(*mut c_void, *mut c_void, c_uint) + 'static>(
    instance: *mut c_void,
    func: F,
) -> c_ulong {
    connect_raw(
        instance,
        "drag-data-received",
        drag_data_trampoline::<F> as *const c_void,
        func,
    )
}

extern "C" fn ptr_int_bool_trampoline<F: FnMut(*mut c_void, c_int) -> bool>(
    _sender: *mut c_void,
    arg: *mut c_void,
    kind: c_int,
    data: *mut c_void,
) -> c_int {
    let cb = unsafe { &mut *(data as *mut F) };
    i32::from(guarded("signal", false, || cb(arg, kind)))
}

/// Connect a (pointer, enum) -> gboolean signal, such as WebKit's
/// `decide-policy` (decision, decision type).
pub fn connect_ptr_int_bool<F: FnMut(*mut c_void, c_int) -> bool + 'static>(
    instance: *mut c_void,
    signal: &str,
    func: F,
) -> c_ulong {
    connect_raw(
        instance,
        signal,
        ptr_int_bool_trampoline::<F> as *const c_void,
        func,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    // The trampolines are called here as GLib calls them. Without the
    // guard a panic in an `extern "C"` fn aborts this whole test binary.

    fn run_idle<F: FnOnce()>(f: F) -> c_int {
        let data = Box::into_raw(Box::new(Some(f))) as *mut c_void;
        let r = idle_trampoline::<F>(data);
        drop_idle_box::<F>(data);
        r
    }

    fn run_timeout<F: FnMut() -> bool>(f: F) -> c_int {
        let data = Box::into_raw(Box::new(f)) as *mut c_void;
        let r = timeout_trampoline::<F>(data);
        drop_timeout_box::<F>(data);
        r
    }

    #[test]
    fn a_panicking_idle_or_timeout_callback_does_not_abort() {
        assert_eq!(run_idle(|| panic!("idle broke")), 0);
        let ran = Rc::new(Cell::new(false));
        let r2 = Rc::clone(&ran);
        assert_eq!(run_idle(move || r2.set(true)), 0);
        assert!(ran.get());
        // a timer that panicked is removed (FALSE), one that works goes on
        assert_eq!(run_timeout(|| -> bool { panic!("timer broke") }), 0);
        assert_eq!(run_timeout(|| true), 1);
    }

    fn run_void<F: FnMut()>(mut f: F) {
        void0_trampoline::<F>(std::ptr::null_mut(), &mut f as *mut F as *mut c_void);
    }

    fn run_event<F: FnMut(*mut c_void) -> bool>(mut f: F) -> c_int {
        bool_event_trampoline::<F>(std::ptr::null_mut(), std::ptr::null_mut(), &mut f as *mut F as *mut c_void)
    }

    #[test]
    fn a_panicking_signal_handler_does_not_abort() {
        run_void(|| panic!("click broke"));
        assert_eq!(run_event(|_| -> bool { panic!("key broke") }), 0, "GTK's own handling goes on");
        assert_eq!(run_event(|_| true), 1);
    }
}
