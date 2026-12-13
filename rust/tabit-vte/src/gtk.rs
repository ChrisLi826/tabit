//! Direct GTK3 / GDK3 / GdkPixbuf / Pango C-FFI wrappers.
//!
//! Uses C accessors (`gdk_event_get_keyval`, `gdk_event_get_state`,
//! `gdk_event_get_button`, etc.) rather than hand-rolled event union layouts so
//! ABI compatibility holds across Ubuntu 22.04 and 24.04.

use libc::{c_char, c_double, c_int, c_uint, c_void};
use std::ffi::{CStr, CString};
use std::ptr;

pub const GTK_ORIENTATION_HORIZONTAL: c_int = 0;
pub const GTK_ORIENTATION_VERTICAL: c_int = 1;
pub const GTK_POLICY_AUTOMATIC: c_int = 1;
pub const GTK_POLICY_NEVER: c_int = 2;
pub const GTK_SHADOW_NONE: c_int = 0;
pub const GTK_STYLE_PROVIDER_PRIORITY_APPLICATION: c_uint = 600;
pub const GTK_WIN_POS_CENTER_ON_PARENT: c_int = 4;
pub const GTK_DIALOG_MODAL: c_int = 1;
pub const GTK_RESPONSE_CANCEL: c_int = -6;
pub const GTK_RESPONSE_OK: c_int = -5;
pub const GTK_WRAP_WORD_CHAR: c_int = 3;
pub const GTK_WRAP_NONE: c_int = 0;

pub const GDK_CONTROL_MASK: c_uint = 1 << 2;
pub const GDK_SHIFT_MASK: c_uint = 1 << 0;
pub const GDK_MOD1_MASK: c_uint = 1 << 3;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GtkAllocation {
    pub x: c_int,
    pub y: c_int,
    pub width: c_int,
    pub height: c_int,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GtkTextIter {
    dummy: [usize; 10],
}

impl Default for GtkTextIter {
    fn default() -> Self {
        Self { dummy: [0; 10] }
    }
}

extern "C" {
    pub fn gtk_main();
    pub fn gtk_main_quit();

    // Windows & Dialogs
    pub fn gtk_window_new(kind: c_int) -> *mut c_void;
    pub fn gtk_window_set_title(window: *mut c_void, title: *const c_char);
    pub fn gtk_window_set_default_size(window: *mut c_void, width: c_int, height: c_int);
    pub fn gtk_window_set_icon(window: *mut c_void, icon: *mut c_void);
    pub fn gtk_window_set_transient_for(window: *mut c_void, parent: *mut c_void);
    pub fn gtk_window_set_modal(window: *mut c_void, modal: c_int);
    pub fn gtk_window_set_position(window: *mut c_void, position: c_int);
    pub fn gtk_window_present(window: *mut c_void);
    pub fn gtk_dialog_new() -> *mut c_void;
    pub fn gtk_dialog_add_button(dialog: *mut c_void, text: *const c_char, response: c_int) -> *mut c_void;
    pub fn gtk_dialog_get_content_area(dialog: *mut c_void) -> *mut c_void;
    pub fn gtk_dialog_run(dialog: *mut c_void) -> c_int;
    pub fn gtk_dialog_response(dialog: *mut c_void, response: c_int);

    // Containers
    pub fn gtk_container_add(container: *mut c_void, widget: *mut c_void);
    pub fn gtk_container_remove(container: *mut c_void, widget: *mut c_void);
    pub fn gtk_container_get_children(container: *mut c_void) -> *mut GList;
    pub fn gtk_bin_get_child(bin: *mut c_void) -> *mut c_void;
    pub fn gtk_frame_new(label: *const c_char) -> *mut c_void;
    pub fn gtk_frame_set_shadow_type(frame: *mut c_void, kind: c_int);

    pub fn gtk_box_new(orientation: c_int, spacing: c_int) -> *mut c_void;
    pub fn gtk_box_pack_start(box_w: *mut c_void, child: *mut c_void, expand: c_int, fill: c_int, pad: c_uint);
    pub fn gtk_box_pack_end(box_w: *mut c_void, child: *mut c_void, expand: c_int, fill: c_int, pad: c_uint);

    pub fn gtk_paned_new(orientation: c_int) -> *mut c_void;
    pub fn gtk_paned_pack1(paned: *mut c_void, child: *mut c_void, resize: c_int, shrink: c_int);
    pub fn gtk_paned_pack2(paned: *mut c_void, child: *mut c_void, resize: c_int, shrink: c_int);
    pub fn gtk_paned_set_position(paned: *mut c_void, pos: c_int);
    pub fn gtk_paned_get_position(paned: *mut c_void) -> c_int;

    pub fn gtk_scrolled_window_new(hadj: *mut c_void, vadj: *mut c_void) -> *mut c_void;
    pub fn gtk_scrolled_window_set_policy(sw: *mut c_void, hpol: c_int, vpol: c_int);
    pub fn gtk_scrolled_window_get_vadjustment(sw: *mut c_void) -> *mut c_void;
    pub fn gtk_scrollbar_new(orientation: c_int, adj: *mut c_void) -> *mut c_void;
    pub fn gtk_scrollable_get_vadjustment(scrollable: *mut c_void) -> *mut c_void;

    pub fn gtk_overlay_new() -> *mut c_void;
    pub fn gtk_overlay_add_overlay(overlay: *mut c_void, widget: *mut c_void);
    pub fn gtk_notebook_new() -> *mut c_void;
    pub fn gtk_notebook_append_page(nb: *mut c_void, child: *mut c_void, tab_label: *mut c_void) -> c_int;
    pub fn gtk_notebook_get_current_page(nb: *mut c_void) -> c_int;

    // ListBox & Rows
    pub fn gtk_list_box_new() -> *mut c_void;
    pub fn gtk_list_box_set_selection_mode(lb: *mut c_void, mode: c_int);
    pub fn gtk_list_box_select_row(lb: *mut c_void, row: *mut c_void);
    pub fn gtk_list_box_get_selected_row(lb: *mut c_void) -> *mut c_void;
    pub fn gtk_list_box_invalidate_sort(lb: *mut c_void);
    pub fn gtk_list_box_row_new() -> *mut c_void;
    pub fn gtk_list_box_row_set_selectable(row: *mut c_void, selectable: c_int);
    pub fn gtk_list_box_row_get_index(row: *mut c_void) -> c_int;

    // Basic Widgets
    pub fn gtk_label_new(text: *const c_char) -> *mut c_void;
    pub fn gtk_label_set_text(label: *mut c_void, text: *const c_char);
    pub fn gtk_label_get_text(label: *mut c_void) -> *const c_char;
    pub fn gtk_label_set_xalign(label: *mut c_void, xalign: libc::c_float);
    pub fn gtk_label_set_ellipsize(label: *mut c_void, mode: c_int);
    pub fn gtk_label_set_max_width_chars(label: *mut c_void, n: c_int);

    pub fn gtk_button_new_with_label(label: *const c_char) -> *mut c_void;
    pub fn gtk_button_set_label(btn: *mut c_void, label: *const c_char);
    pub fn gtk_toggle_button_new_with_label(label: *const c_char) -> *mut c_void;
    pub fn gtk_toggle_button_get_active(btn: *mut c_void) -> c_int;
    pub fn gtk_toggle_button_set_active(btn: *mut c_void, active: c_int);

    pub fn gtk_check_button_new_with_label(label: *const c_char) -> *mut c_void;
    pub fn gtk_entry_new() -> *mut c_void;
    pub fn gtk_entry_set_text(entry: *mut c_void, text: *const c_char);
    pub fn gtk_entry_get_text(entry: *mut c_void) -> *const c_char;
    pub fn gtk_entry_set_placeholder_text(entry: *mut c_void, text: *const c_char);
    pub fn gtk_combo_box_text_new() -> *mut c_void;
    pub fn gtk_combo_box_text_append(combo: *mut c_void, id: *const c_char, text: *const c_char);
    pub fn gtk_combo_box_set_active_id(combo: *mut c_void, id: *const c_char) -> c_int;
    pub fn gtk_combo_box_get_active_id(combo: *mut c_void) -> *const c_char;
    pub fn gtk_spin_button_new_with_range(min: c_double, max: c_double, step: c_double) -> *mut c_void;
    pub fn gtk_spin_button_set_value(spin: *mut c_void, val: c_double);
    pub fn gtk_spin_button_get_value(spin: *mut c_void) -> c_double;

    pub fn gtk_event_box_new() -> *mut c_void;
    pub fn gtk_image_new_from_icon_name(icon_name: *const c_char, size: c_int) -> *mut c_void;
    pub fn gtk_image_set_from_icon_name(image: *mut c_void, icon_name: *const c_char, size: c_int);

    // Menus
    pub fn gtk_menu_new() -> *mut c_void;
    pub fn gtk_menu_item_new_with_label(label: *const c_char) -> *mut c_void;
    pub fn gtk_separator_menu_item_new() -> *mut c_void;
    pub fn gtk_menu_shell_append(shell: *mut c_void, child: *mut c_void);
    pub fn gtk_menu_popup_at_pointer(menu: *mut c_void, event: *const c_void);

    // TextView / Buffer
    pub fn gtk_text_view_new() -> *mut c_void;
    pub fn gtk_text_view_get_buffer(tv: *mut c_void) -> *mut c_void;
    pub fn gtk_text_view_set_wrap_mode(tv: *mut c_void, mode: c_int);
    pub fn gtk_text_view_set_monospace(tv: *mut c_void, mono: c_int);
    pub fn gtk_text_view_scroll_to_iter(
        tv: *mut c_void,
        iter: *mut GtkTextIter,
        within_margin: c_double,
        use_align: c_int,
        xalign: c_double,
        yalign: c_double,
    ) -> c_int;
    pub fn gtk_text_buffer_set_text(buf: *mut c_void, text: *const c_char, len: c_int);
    pub fn gtk_text_buffer_get_bounds(buf: *mut c_void, start: *mut GtkTextIter, end: *mut GtkTextIter);
    pub fn gtk_text_buffer_get_text(
        buf: *mut c_void,
        start: *const GtkTextIter,
        end: *const GtkTextIter,
        include_hidden: c_int,
    ) -> *mut c_char;
    pub fn gtk_text_buffer_get_modified(buf: *mut c_void) -> c_int;
    pub fn gtk_text_buffer_set_modified(buf: *mut c_void, setting: c_int);
    pub fn gtk_text_buffer_get_start_iter(buf: *mut c_void, iter: *mut GtkTextIter);
    pub fn gtk_text_buffer_get_insert(buf: *mut c_void) -> *mut c_void;
    pub fn gtk_text_buffer_get_iter_at_mark(buf: *mut c_void, iter: *mut GtkTextIter, mark: *mut c_void);
    pub fn gtk_text_buffer_select_range(buf: *mut c_void, ins: *const GtkTextIter, bound: *const GtkTextIter);
    pub fn gtk_text_iter_forward_search(
        iter: *const GtkTextIter,
        str_: *const c_char,
        flags: c_int,
        match_start: *mut GtkTextIter,
        match_end: *mut GtkTextIter,
        limit: *const GtkTextIter,
    ) -> c_int;

    // Widget Lifecycle, Geometry, Visibility & Focus
    pub fn gtk_widget_show(widget: *mut c_void);
    pub fn gtk_widget_show_all(widget: *mut c_void);
    pub fn gtk_widget_hide(widget: *mut c_void);
    pub fn gtk_widget_destroy(widget: *mut c_void);
    pub fn gtk_widget_grab_focus(widget: *mut c_void);
    pub fn gtk_widget_set_size_request(widget: *mut c_void, w: c_int, h: c_int);
    pub fn gtk_widget_set_hexpand(widget: *mut c_void, expand: c_int);
    pub fn gtk_widget_set_vexpand(widget: *mut c_void, expand: c_int);
    pub fn gtk_widget_set_can_focus(widget: *mut c_void, can_focus: c_int);
    pub fn gtk_widget_set_no_show_all(widget: *mut c_void, no_show: c_int);
    pub fn gtk_widget_set_visible(widget: *mut c_void, visible: c_int);
    pub fn gtk_widget_get_visible(widget: *mut c_void) -> c_int;
    pub fn gtk_widget_get_parent(widget: *mut c_void) -> *mut c_void;
    pub fn gtk_widget_get_allocated_width(widget: *mut c_void) -> c_int;
    pub fn gtk_widget_get_allocated_height(widget: *mut c_void) -> c_int;
    pub fn gtk_widget_get_style_context(widget: *mut c_void) -> *mut c_void;
    pub fn gtk_widget_set_valign(widget: *mut c_void, align: c_int);
    pub fn gtk_widget_set_halign(widget: *mut c_void, align: c_int);
    pub fn gtk_widget_set_tooltip_text(widget: *mut c_void, text: *const c_char);
    pub fn gtk_widget_get_window(widget: *mut c_void) -> *mut c_void;

    // Style & CSS
    pub fn gtk_css_provider_new() -> *mut c_void;
    pub fn gtk_css_provider_load_from_data(
        provider: *mut c_void,
        data: *const c_char,
        length: isize,
        error: *mut *mut c_void,
    ) -> c_int;
    pub fn gtk_style_context_add_provider_for_screen(
        screen: *mut c_void,
        provider: *mut c_void,
        priority: c_uint,
    );
    pub fn gtk_style_context_add_class(ctx: *mut c_void, class_name: *const c_char);
    pub fn gtk_style_context_remove_class(ctx: *mut c_void, class_name: *const c_char);

    // GDK / Screen / Events / Pixbuf / GLib
    pub fn gdk_screen_get_default() -> *mut c_void;
    pub fn gdk_event_get_keyval(event: *const c_void, keyval: *mut c_uint) -> c_int;
    pub fn gdk_event_get_state(event: *const c_void, state: *mut c_uint) -> c_int;
    pub fn gdk_event_get_button(event: *const c_void, button: *mut c_uint) -> c_int;
    pub fn gdk_keyval_name(keyval: c_uint) -> *const c_char;
    pub fn gtk_get_current_event() -> *mut c_void;
    pub fn gdk_event_free(event: *mut c_void);

    pub fn gdk_pixbuf_loader_new() -> *mut c_void;
    pub fn gdk_pixbuf_loader_set_size(loader: *mut c_void, width: c_int, height: c_int);
    pub fn gdk_pixbuf_loader_write(
        loader: *mut c_void,
        buf: *const u8,
        count: usize,
        error: *mut *mut c_void,
    ) -> c_int;
    pub fn gdk_pixbuf_loader_close(loader: *mut c_void, error: *mut *mut c_void) -> c_int;
    pub fn gdk_pixbuf_loader_get_pixbuf(loader: *mut c_void) -> *mut c_void;
    pub fn gdk_pixbuf_save_to_buffer(
        pixbuf: *mut c_void,
        buffer: *mut *mut u8,
        buffer_size: *mut usize,
        kind: *const c_char,
        error: *mut *mut c_void,
        ...
    ) -> c_int;

    pub fn g_object_ref(object: *mut c_void) -> *mut c_void;
    pub fn g_object_ref_sink(object: *mut c_void) -> *mut c_void;
    pub fn g_object_unref(object: *mut c_void);
    pub fn g_free(mem: *mut c_void);
    pub fn g_list_free(list: *mut GList);
    pub fn g_error_free(err: *mut c_void);
}

#[repr(C)]
pub struct GList {
    pub data: *mut c_void,
    pub next: *mut GList,
    pub prev: *mut GList,
}

/// Safe helper converting `&str` to `CString` for C API calls (replaces NULs cleanly).
pub fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', " ")).unwrap_or_else(|_| CString::new("").unwrap())
}

pub unsafe fn ptr_to_string(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

pub fn add_class(widget: *mut c_void, class_name: &str) {
    if widget.is_null() {
        return;
    }
    let cs = cstr(class_name);
    unsafe {
        let ctx = gtk_widget_get_style_context(widget);
        if !ctx.is_null() {
            gtk_style_context_add_class(ctx, cs.as_ptr());
        }
    }
}

pub fn remove_class(widget: *mut c_void, class_name: &str) {
    if widget.is_null() {
        return;
    }
    let cs = cstr(class_name);
    unsafe {
        let ctx = gtk_widget_get_style_context(widget);
        if !ctx.is_null() {
            gtk_style_context_remove_class(ctx, cs.as_ptr());
        }
    }
}

pub fn load_css(provider: *mut c_void, css: &str) {
    if provider.is_null() {
        return;
    }
    let mut err: *mut c_void = ptr::null_mut();
    let cs = cstr(css);
    unsafe {
        gtk_css_provider_load_from_data(provider, cs.as_ptr(), -1, &mut err);
        if !err.is_null() {
            g_error_free(err);
        }
    }
}

pub fn install_app_css_provider() -> *mut c_void {
    unsafe {
        let provider = gtk_css_provider_new();
        let screen = gdk_screen_get_default();
        if !screen.is_null() && !provider.is_null() {
            gtk_style_context_add_provider_for_screen(
                screen,
                provider,
                GTK_STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
        provider
    }
}

/// Remove all children from a GTK container (used when swapping single-child panes cleanly).
pub fn container_clear(container: *mut c_void) {
    if container.is_null() {
        return;
    }
    unsafe {
        let list = gtk_container_get_children(container);
        let mut cur = list;
        while !cur.is_null() {
            let child = (*cur).data;
            if !child.is_null() {
                gtk_container_remove(container, child);
            }
            cur = (*cur).next;
        }
        if !list.is_null() {
            g_list_free(list);
        }
    }
}

/// Rasterize an SVG byte buffer to PNG at `(size, size)` using `GdkPixbufLoader`.
pub fn render_svg_to_png(svg: &[u8], size: i32) -> Option<Vec<u8>> {
    unsafe {
        let loader = gdk_pixbuf_loader_new();
        if loader.is_null() {
            return None;
        }
        gdk_pixbuf_loader_set_size(loader, size, size);
        let mut err: *mut c_void = ptr::null_mut();
        let ok_w = gdk_pixbuf_loader_write(loader, svg.as_ptr(), svg.len(), &mut err);
        if !err.is_null() {
            g_error_free(err);
            err = ptr::null_mut();
        }
        let ok_c = gdk_pixbuf_loader_close(loader, &mut err);
        if !err.is_null() {
            g_error_free(err);
            err = ptr::null_mut();
        }
        if ok_w == 0 || ok_c == 0 {
            g_object_unref(loader);
            return None;
        }
        let pb = gdk_pixbuf_loader_get_pixbuf(loader);
        if pb.is_null() {
            g_object_unref(loader);
            return None;
        }
        let mut buf: *mut u8 = ptr::null_mut();
        let mut buf_sz: usize = 0;
        let kind = cstr("png");
        let ok_s = gdk_pixbuf_save_to_buffer(
            pb,
            &mut buf,
            &mut buf_sz,
            kind.as_ptr(),
            &mut err,
            ptr::null::<c_char>(),
        );
        if !err.is_null() {
            g_error_free(err);
        }
        let out = if ok_s != 0 && !buf.is_null() && buf_sz > 0 {
            let slice = std::slice::from_raw_parts(buf, buf_sz).to_vec();
            g_free(buf as *mut c_void);
            Some(slice)
        } else {
            None
        };
        g_object_unref(loader);
        out
    }
}

/// Load SVG bytes into a `GdkPixbuf` for `gtk_window_set_icon`.
pub fn pixbuf_from_svg(svg: &[u8], size: i32) -> *mut c_void {
    unsafe {
        let loader = gdk_pixbuf_loader_new();
        if loader.is_null() {
            return ptr::null_mut();
        }
        gdk_pixbuf_loader_set_size(loader, size, size);
        let mut err: *mut c_void = ptr::null_mut();
        let ok_w = gdk_pixbuf_loader_write(loader, svg.as_ptr(), svg.len(), &mut err);
        if !err.is_null() {
            g_error_free(err);
            err = ptr::null_mut();
        }
        let ok_c = gdk_pixbuf_loader_close(loader, &mut err);
        if !err.is_null() {
            g_error_free(err);
        }
        let mut pb = ptr::null_mut();
        if ok_w != 0 && ok_c != 0 {
            let borrowed = gdk_pixbuf_loader_get_pixbuf(loader);
            if !borrowed.is_null() {
                pb = g_object_ref(borrowed);
            }
        }
        g_object_unref(loader);
        pb
    }
}

pub fn event_key(event: *const c_void) -> (u32, u32) {
    let mut kv = 0u32;
    let mut st = 0u32;
    unsafe {
        gdk_event_get_keyval(event, &mut kv);
        gdk_event_get_state(event, &mut st);
    }
    (kv, st)
}

pub fn event_button(event: *const c_void) -> (u32, u32) {
    let mut btn = 0u32;
    let mut st = 0u32;
    unsafe {
        gdk_event_get_button(event, &mut btn);
        gdk_event_get_state(event, &mut st);
    }
    (btn, st)
}
