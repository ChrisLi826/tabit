//! Small modal helpers shared by the UI chrome modules.

use libc::c_void;
use tabit_core::lang::{tr, trf};
use tabit_vte::gtk::{
    cstr, gtk_box_pack_start, gtk_dialog_add_button, gtk_dialog_get_content_area, gtk_dialog_new, gtk_dialog_run,
    gtk_dialog_set_default_response, gtk_entry_get_text, gtk_entry_new, gtk_entry_set_activates_default,
    gtk_entry_set_text, gtk_label_new, gtk_widget_destroy, gtk_widget_show_all, gtk_window_set_modal,
    gtk_window_set_position, gtk_window_set_title, gtk_window_set_transient_for, ptr_to_string, GTK_RESPONSE_CANCEL,
    GTK_RESPONSE_OK, GTK_WIN_POS_CENTER_ON_PARENT,
};

/// The program that opens an address in the browser.
pub const OPEN: &str = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };

#[cfg(target_os = "macos")]
extern "C" {
    pub fn gtk_window_close(w: *mut c_void);
    pub fn gtk_window_iconify(w: *mut c_void);
}

/// Whether a widget is a one-line text box.
#[cfg(target_os = "macos")]
pub fn is_entry(w: *mut c_void) -> bool {
    extern "C" {
        fn g_type_check_instance_is_a(inst: *mut c_void, t: libc::size_t) -> libc::c_int;
        fn gtk_entry_get_type() -> libc::size_t;
    }
    !w.is_null() && unsafe { g_type_check_instance_is_a(w, gtk_entry_get_type()) } != 0
}

type Says = std::rc::Rc<dyn Fn()>;

thread_local! {
    static IN_LANG: std::cell::RefCell<Vec<(usize, Says)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The texts of a widget that stays while tabit runs: `say` puts them there,
/// now and whenever another language is picked in Settings.
pub fn in_lang(w: *mut c_void, say: impl Fn() + 'static) {
    say();
    IN_LANG.with(|l| l.borrow_mut().push((w as usize, std::rc::Rc::new(say))));
    tabit_vte::events::connect_void(w, "destroy", move || IN_LANG.with(|l| l.borrow_mut().retain(|(x, _)| *x != w as usize)));
}

/// Go by the language that was picked: the words of the dialogs below, and
/// the texts of `in_lang`.
pub fn say_again() {
    tabit_vte::gtk::set_words(tr("Cancel"), tabit_core::lang::is_chinese().then(|| tr("OK")));
    let all: Vec<Says> = IN_LANG.with(|l| l.borrow().iter().map(|(_, f)| f.clone()).collect());
    all.iter().for_each(|f| f());
}

/// A dialog's own refresh function, kept where its buttons can reach it.
pub type Refresh = std::rc::Rc<std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>>>;
pub type RefreshWeak = std::rc::Weak<std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>>>;

fn new_dialog(parent: *mut c_void, title: &str) -> *mut c_void {
    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr(title).as_ptr());
        gtk_window_set_transient_for(dlg, parent);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
    }
    dlg
}

/// Python `_note_msg`: a warning message dialog, `title` in bold and
/// `text` under it, with OK.
pub fn message(parent: *mut c_void, title: &str, text: &str) {
    let fmt = cstr("%s");
    unsafe {
        let d = tabit_vte::gtk::gtk_message_dialog_new(
            parent,
            tabit_vte::gtk::GTK_DIALOG_MODAL,
            tabit_vte::gtk::GTK_MESSAGE_WARNING,
            tabit_vte::gtk::GTK_BUTTONS_OK,
            fmt.as_ptr(),
            cstr(title).as_ptr(),
        );
        if d.is_null() {
            return;
        }
        if !text.is_empty() {
            tabit_vte::gtk::gtk_message_dialog_format_secondary_text(d, fmt.as_ptr(), cstr(text).as_ptr());
        }
        tabit_vte::gtk::say_ok(d);
        gtk_dialog_run(d);
        gtk_widget_destroy(d);
    }
}

/// Ask a question like Python's question dialogs: the first line of
/// `text` in bold, the rest under it; `ok` names the button that says
/// yes. Cancel is the default, so a stray Enter does not destroy anything.
/// `text` is English: it is put into the language of tabit's texts here.
pub fn confirm(parent: *mut c_void, title: &str, text: &str, ok: &str) -> bool {
    let text = trf(text);
    let (head, rest) = match text.split_once('\n') {
        Some((h, r)) => (h, r),
        None if text.is_empty() => (title, ""),
        None => (text.as_str(), ""),
    };
    let fmt = cstr("%s");
    unsafe {
        let d = tabit_vte::gtk::gtk_message_dialog_new(
            parent,
            tabit_vte::gtk::GTK_DIALOG_MODAL,
            tabit_vte::gtk::GTK_MESSAGE_QUESTION,
            tabit_vte::gtk::GTK_BUTTONS_NONE,
            fmt.as_ptr(),
            cstr(head).as_ptr(),
        );
        if d.is_null() {
            return false;
        }
        if !rest.is_empty() {
            tabit_vte::gtk::gtk_message_dialog_format_secondary_text(d, fmt.as_ptr(), cstr(rest).as_ptr());
        }
        gtk_dialog_add_button(d, cstr(tr("Cancel")).as_ptr(), GTK_RESPONSE_CANCEL);
        gtk_dialog_add_button(d, cstr(ok).as_ptr(), GTK_RESPONSE_OK);
        gtk_dialog_set_default_response(d, GTK_RESPONSE_CANCEL);
        let yes = gtk_dialog_run(d) == GTK_RESPONSE_OK;
        gtk_widget_destroy(d);
        yes
    }
}

/// One text field; `None` on Cancel. Enter presses `ok`.
pub fn prompt_text(parent: *mut c_void, title: &str, label: &str, value: &str, ok: &str) -> Option<String> {
    let dlg = new_dialog(parent, title);
    let e = unsafe { gtk_entry_new() };
    unsafe {
        gtk_dialog_add_button(dlg, cstr(tr("Cancel")).as_ptr(), GTK_RESPONSE_CANCEL);
        gtk_dialog_add_button(dlg, cstr(ok).as_ptr(), GTK_RESPONSE_OK);
        gtk_dialog_set_default_response(dlg, GTK_RESPONSE_OK);
        gtk_entry_set_activates_default(e, 1);
        gtk_entry_set_text(e, cstr(value).as_ptr());
        let area = gtk_dialog_get_content_area(dlg);
        if label.is_empty() {
            // Python's rename prompts: the entry alone, margin 12, 24 wide
            set_margin(e, 12);
            ffi::gtk_entry_set_width_chars(e, 24);
            gtk_box_pack_start(area, e, 0, 0, 0);
        } else {
            gtk_box_pack_start(area, gtk_label_new(cstr(label).as_ptr()), 0, 0, 4);
            gtk_box_pack_start(area, e, 0, 0, 4);
        }
        gtk_widget_show_all(dlg);
    }
    let out = (unsafe { gtk_dialog_run(dlg) } == GTK_RESPONSE_OK).then(|| unsafe { ptr_to_string(gtk_entry_get_text(e)) });
    unsafe { gtk_widget_destroy(dlg) };
    out
}

/// GTK calls the dialog helpers below need (not in `tabit_vte::gtk`).
pub mod ffi {
    use libc::{c_char, c_int, c_void};
    extern "C" {
        pub fn gtk_widget_set_margin_start(w: *mut c_void, m: c_int);
        pub fn gtk_widget_set_margin_end(w: *mut c_void, m: c_int);
        pub fn gtk_widget_set_margin_top(w: *mut c_void, m: c_int);
        pub fn gtk_widget_set_margin_bottom(w: *mut c_void, m: c_int);
        pub fn gtk_entry_set_width_chars(e: *mut c_void, n: c_int);
        pub fn gtk_button_new_from_icon_name(name: *const c_char, size: c_int) -> *mut c_void;
        pub fn gtk_button_set_relief(b: *mut c_void, relief: c_int);
        pub fn gtk_button_set_always_show_image(b: *mut c_void, on: c_int);
        pub fn gtk_button_set_label(b: *mut c_void, label: *const c_char);
        pub fn gtk_grid_new() -> *mut c_void;
        pub fn gtk_grid_set_row_spacing(g: *mut c_void, n: u32);
        pub fn gtk_grid_set_column_spacing(g: *mut c_void, n: u32);
        pub fn gtk_grid_attach(g: *mut c_void, w: *mut c_void, l: c_int, t: c_int, wd: c_int, h: c_int);
        pub fn gtk_label_set_markup(l: *mut c_void, s: *const c_char);
        pub fn gtk_label_set_line_wrap(l: *mut c_void, on: c_int);
        pub fn gtk_label_set_max_width_chars(l: *mut c_void, n: c_int);
        pub fn gtk_label_set_selectable(l: *mut c_void, on: c_int);
        pub fn gtk_separator_new(orientation: c_int) -> *mut c_void;
        pub fn gtk_widget_set_focus_on_click(w: *mut c_void, on: c_int);
        pub fn gtk_popover_new(relative_to: *mut c_void) -> *mut c_void;
        pub fn gtk_popover_popup(p: *mut c_void);
        pub fn gtk_popover_popdown(p: *mut c_void);
        pub fn gtk_popover_set_position(p: *mut c_void, pos: c_int);
        pub fn gtk_scrolled_window_set_max_content_height(sw: *mut c_void, h: c_int);
        pub fn gtk_scrolled_window_set_propagate_natural_height(sw: *mut c_void, on: c_int);
        pub fn gtk_radio_button_new_with_label_from_widget(group: *mut c_void, label: *const c_char) -> *mut c_void;
        pub fn gtk_box_set_spacing(b: *mut c_void, spacing: c_int);
        pub fn gtk_button_new() -> *mut c_void;
        pub fn gtk_button_set_image(b: *mut c_void, img: *mut c_void);
        pub fn gtk_scrolled_window_set_min_content_height(sw: *mut c_void, h: c_int);
    }
    pub const GTK_ICON_SIZE_MENU: c_int = 1;
    pub const GTK_ICON_SIZE_BUTTON: c_int = 4;
    pub const GTK_RELIEF_NONE: c_int = 2;
    pub const GTK_POS_RIGHT: c_int = 1;
    pub const GTK_POS_BOTTOM: c_int = 3;
}

/// Python's `margin=n`: the same margin on all four sides.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // a live widget, GTK thread
pub fn set_margin(w: *mut c_void, n: i32) {
    unsafe {
        ffi::gtk_widget_set_margin_start(w, n);
        ffi::gtk_widget_set_margin_end(w, n);
        ffi::gtk_widget_set_margin_top(w, n);
        ffi::gtk_widget_set_margin_bottom(w, n);
    }
}

/// A left-aligned label (Python `Gtk.Label(label=..., xalign=0)`).
pub fn label_left(text: &str) -> *mut c_void {
    let l = unsafe { gtk_label_new(cstr(text).as_ptr()) };
    unsafe { tabit_vte::gtk::gtk_label_set_xalign(l, 0.0) };
    l
}

/// `child` in a box that grows to `max` px, then scrolls: on a small screen
/// a long dialog keeps its buttons in sight.
pub fn scrolled(child: *mut c_void, max: i32) -> *mut c_void {
    use tabit_vte::gtk::{gtk_scrolled_window_new, gtk_scrolled_window_set_policy, GTK_POLICY_AUTOMATIC, GTK_POLICY_NEVER};
    unsafe {
        let sc = gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut());
        gtk_scrolled_window_set_policy(sc, GTK_POLICY_NEVER, GTK_POLICY_AUTOMATIC);
        ffi::gtk_scrolled_window_set_propagate_natural_height(sc, 1);
        ffi::gtk_scrolled_window_set_max_content_height(sc, max);
        tabit_vte::gtk::gtk_container_add(sc, child);
        // rows that come after the dialog opened: it grows with them (a
        // window follows only what its content needs at least)
        extern "C" {
            fn gtk_widget_get_preferred_height_for_width(w: *mut c_void, width: i32, min: *mut i32, nat: *mut i32);
        }
        let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let gone = std::sync::Arc::clone(&alive);
        tabit_vte::events::connect_void(sc, "destroy", move || gone.store(false, std::sync::atomic::Ordering::Release));
        let (mut asked, at) = (0, sc as usize);
        tabit_vte::events::connect_size_allocate(child, move |a| {
            let (mut min, mut nat) = (0, 0);
            gtk_widget_get_preferred_height_for_width(child, a.width, &mut min, &mut nat);
            let want = nat.min(max);
            if want > asked {
                asked = want;
                let alive = std::sync::Arc::clone(&alive);
                tabit_vte::events::idle_add(move || {
                    if alive.load(std::sync::atomic::Ordering::Acquire) {
                        ffi::gtk_scrolled_window_set_min_content_height(at as *mut c_void, want);
                    }
                });
            }
        });
        sc
    }
}

/// The small dim line Python styles with `session-sub`.
pub fn hint_label(text: &str) -> *mut c_void {
    let l = label_left(text);
    tabit_vte::gtk::add_class(l, "session-sub");
    l
}

/// A flat icon button (Python `Button.new_from_icon_name` + relief NONE),
/// kept out of the focus chain like Python's row buttons.
pub fn flat_icon_button(icon: &str, tip: &str) -> *mut c_void {
    unsafe {
        let b = ffi::gtk_button_new_from_icon_name(cstr(icon).as_ptr(), ffi::GTK_ICON_SIZE_MENU);
        ffi::gtk_button_set_relief(b, ffi::GTK_RELIEF_NONE);
        tabit_vte::gtk::gtk_widget_set_can_focus(b, 0);
        ffi::gtk_widget_set_focus_on_click(b, 0);
        tabit_vte::gtk::gtk_widget_set_tooltip_text(b, cstr(tip).as_ptr());
        b
    }
}

/// Python's +Command: one entry with the hint as its placeholder, 40
/// characters wide with a 12px margin; Enter presses `ok`.
pub fn prompt_placeholder(parent: *mut c_void, title: &str, placeholder: &str, ok: &str) -> Option<String> {
    let dlg = new_dialog(parent, title);
    let e = unsafe { gtk_entry_new() };
    unsafe {
        gtk_dialog_add_button(dlg, cstr(tr("Cancel")).as_ptr(), GTK_RESPONSE_CANCEL);
        gtk_dialog_add_button(dlg, cstr(ok).as_ptr(), GTK_RESPONSE_OK);
        gtk_dialog_set_default_response(dlg, GTK_RESPONSE_OK);
        gtk_entry_set_activates_default(e, 1);
        tabit_vte::gtk::gtk_entry_set_placeholder_text(e, cstr(placeholder).as_ptr());
        ffi::gtk_entry_set_width_chars(e, 40);
        set_margin(e, 12);
        gtk_box_pack_start(gtk_dialog_get_content_area(dlg), e, 0, 0, 0);
        gtk_widget_show_all(dlg);
    }
    enter_is_ok(dlg);
    let out = (unsafe { gtk_dialog_run(dlg) } == GTK_RESPONSE_OK).then(|| unsafe { ptr_to_string(gtk_entry_get_text(e)) });
    unsafe { gtk_widget_destroy(dlg) };
    out
}

extern "C" {
    fn gtk_widget_set_can_default(w: *mut c_void, on: libc::c_int);
    fn gtk_window_set_default(win: *mut c_void, w: *mut c_void);
}

/// Python `set_can_default` + `dialog.set_default(btn)`: Enter in a field
/// that activates the default presses `btn` (a button outside the action
/// area, so `set_default_response` cannot reach it).
pub fn make_default(dlg: *mut c_void, btn: *mut c_void) {
    unsafe {
        gtk_widget_set_can_default(btn, 1);
        gtk_window_set_default(dlg, btn);
    }
}

/// Python `_dialog_enter_is_ok`'s key handler: Enter on a combo or a
/// check box of a form dialog presses the default button. GTK keeps its
/// own Enter in three places: an entry (it goes through the input method
/// first, so Enter that ends a Chinese composition does not submit; the
/// entries activate the default themselves), a multi-line editor, and a
/// focused plain button (Enter on Cancel cancels, which beats Python's
/// "always OK").
pub fn enter_is_ok(dlg: *mut c_void) {
    extern "C" {
        fn gtk_window_get_focus(w: *mut c_void) -> *mut c_void;
        fn gtk_window_get_default_widget(w: *mut c_void) -> *mut c_void;
        fn gtk_widget_activate(w: *mut c_void) -> libc::c_int;
        fn g_type_check_instance_is_a(inst: *mut c_void, t: libc::size_t) -> libc::c_int;
        fn gtk_text_view_get_type() -> libc::size_t;
        fn gtk_entry_get_type() -> libc::size_t;
        fn gtk_button_get_type() -> libc::size_t;
        fn gtk_toggle_button_get_type() -> libc::size_t;
    }
    tabit_vte::events::connect_event(dlg, "key-press-event", move |ev| {
        let (kv, _) = tabit_vte::gtk::event_key(ev);
        if kv != 0xff0d && kv != 0xff8d {
            return false; // not Return / KP_Enter
        }
        unsafe {
            let focus = gtk_window_get_focus(dlg);
            if !focus.is_null() {
                let is = |t: libc::size_t| g_type_check_instance_is_a(focus, t) != 0;
                // a combo's arrow and a check box are toggle buttons: they submit
                if is(gtk_entry_get_type())
                    || is(gtk_text_view_get_type())
                    || (is(gtk_button_get_type()) && !is(gtk_toggle_button_get_type()))
                {
                    return false;
                }
            }
            let def = gtk_window_get_default_widget(dlg);
            if def.is_null() || gtk_widget_activate(def) == 0 {
                tabit_vte::gtk::gtk_dialog_response(dlg, GTK_RESPONSE_OK);
            }
        }
        true
    });
}

/// Python `_copy_name_button`: a flat copy icon that puts `name` on the
/// clipboard and shows a dim "copied" for 3 s.
pub fn copy_name_button(name: &str) -> *mut c_void {
    use std::cell::Cell;
    use std::rc::Rc;

    let wrap = unsafe { tabit_vte::gtk::gtk_box_new(tabit_vte::gtk::GTK_ORIENTATION_HORIZONTAL, 0) };
    let btn = flat_icon_button("edit-copy-symbolic", tr("Copy session name"));
    let lab = hint_label(tr("copied"));
    unsafe {
        tabit_vte::gtk::gtk_widget_set_no_show_all(lab, 1);
        gtk_box_pack_start(wrap, btn, 0, 0, 0);
        gtk_box_pack_start(wrap, lab, 0, 0, 0);
    }
    let alive = Rc::new(Cell::new(true));
    let timer_id = Rc::new(Cell::new(0u32));
    {
        let alive = Rc::clone(&alive);
        let timer_id = Rc::clone(&timer_id);
        tabit_vte::events::connect_void(wrap, "destroy", move || {
            alive.set(false);
            let old = timer_id.replace(0);
            if old != 0 {
                tabit_vte::events::source_remove(old);
            }
        });
    }
    let name = name.to_string();
    tabit_vte::events::connect_void(btn, "clicked", move || {
        if !alive.get() {
            return;
        }
        crate::settings_extra::copy_text(&name);
        unsafe {
            tabit_vte::gtk::gtk_widget_hide(btn);
            tabit_vte::gtk::gtk_widget_show(lab);
        }
        let prev = timer_id.replace(0);
        if prev != 0 {
            tabit_vte::events::source_remove(prev);
        }
        let alive_t = Rc::clone(&alive);
        let timer_t = Rc::clone(&timer_id);
        let id = tabit_vte::events::timeout_add(3000, move || {
            timer_t.set(0);
            if !alive_t.get() {
                return false;
            }
            unsafe {
                tabit_vte::gtk::gtk_widget_hide(lab);
                tabit_vte::gtk::gtk_widget_show(btn);
            }
            false
        });
        timer_id.set(id);
    });
    wrap
}

/// A question dialog like Python's `Gtk.MessageDialog(QUESTION)`: `text`
/// in bold, `secondary` under it, the given buttons; returns the response.
pub fn question(parent: *mut c_void, text: &str, secondary: &str, buttons: &[(&str, libc::c_int)], default: libc::c_int) -> libc::c_int {
    let fmt = cstr("%s");
    unsafe {
        let d = tabit_vte::gtk::gtk_message_dialog_new(
            parent,
            tabit_vte::gtk::GTK_DIALOG_MODAL,
            tabit_vte::gtk::GTK_MESSAGE_QUESTION,
            tabit_vte::gtk::GTK_BUTTONS_NONE,
            fmt.as_ptr(),
            cstr(text).as_ptr(),
        );
        if d.is_null() {
            return GTK_RESPONSE_CANCEL;
        }
        if !secondary.is_empty() {
            tabit_vte::gtk::gtk_message_dialog_format_secondary_text(d, fmt.as_ptr(), cstr(secondary).as_ptr());
        }
        for (label, resp) in buttons {
            gtk_dialog_add_button(d, cstr(label).as_ptr(), *resp);
        }
        gtk_dialog_set_default_response(d, default);
        let r = gtk_dialog_run(d);
        gtk_widget_destroy(d);
        r
    }
}
