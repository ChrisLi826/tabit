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
pub const GTK_MESSAGE_WARNING: c_int = 1;
pub const GTK_BUTTONS_OK: c_int = 1;
pub const GTK_BUTTONS_NONE: c_int = 0;
pub const GTK_MESSAGE_INFO: c_int = 0;
pub const GTK_MESSAGE_QUESTION: c_int = 2;
pub const GTK_MESSAGE_ERROR: c_int = 3;
pub const GTK_RESPONSE_YES: c_int = -8;
pub const GTK_RESPONSE_REJECT: c_int = -2;
pub const GTK_RESPONSE_ACCEPT: c_int = -3;
pub const GTK_FILE_CHOOSER_ACTION_OPEN: c_int = 0;
pub const GTK_FILE_CHOOSER_ACTION_SAVE: c_int = 1;
pub const GTK_DEST_DEFAULT_ALL: c_int = 7;
pub const GDK_ACTION_COPY: c_int = 2;
pub const GDK_BUTTON_PRESS: c_int = 4;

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
#[derive(Debug, Clone, Copy, Default)]
pub struct GtkTextIter {
    dummy: [usize; 10],
}

/// `GtkTargetEntry` for `gtk_drag_dest_set`.
#[repr(C)]
pub struct GtkTargetEntry {
    pub target: *const c_char,
    pub flags: c_uint,
    pub info: c_uint,
}

extern "C" {
    // Drag and drop, clipboard, URIs
    pub fn gtk_drag_dest_set(
        widget: *mut c_void,
        flags: c_int,
        targets: *const GtkTargetEntry,
        n_targets: c_int,
        actions: c_int,
    );
    pub fn gtk_drag_finish(context: *mut c_void, success: c_int, del: c_int, time: u32);
    pub fn gtk_selection_data_get_uris(selection_data: *const c_void) -> *mut *mut c_char;
    pub fn g_strfreev(str_array: *mut *mut c_char);
    pub fn g_filename_from_uri(
        uri: *const c_char,
        hostname: *mut *mut c_char,
        error: *mut *mut c_void,
    ) -> *mut c_char;
    pub fn g_filename_to_uri(
        filename: *const c_char,
        hostname: *const c_char,
        error: *mut *mut c_void,
    ) -> *mut c_char;
    pub fn gdk_atom_intern(atom_name: *const c_char, only_if_exists: c_int) -> *mut c_void;
    pub fn gtk_clipboard_get(selection: *mut c_void) -> *mut c_void;
    pub fn gtk_clipboard_set_text(clipboard: *mut c_void, text: *const c_char, len: c_int);
    pub fn gdk_event_get_event_type(event: *const c_void) -> c_int;

    // File chooser. Variadic: (button text, response id) pairs, then NULL.
    pub fn gtk_file_chooser_dialog_new(
        title: *const c_char,
        parent: *mut c_void,
        action: c_int,
        first_button_text: *const c_char,
        ...
    ) -> *mut c_void;
    pub fn gtk_file_chooser_get_filename(chooser: *mut c_void) -> *mut c_char;
    pub fn gtk_editable_select_region(editable: *mut c_void, start_pos: c_int, end_pos: c_int);
    pub fn gtk_file_chooser_set_current_folder(chooser: *mut c_void, filename: *const c_char) -> c_int;
    pub fn gtk_file_chooser_set_current_name(chooser: *mut c_void, name: *const c_char);
    pub fn gtk_file_chooser_set_do_overwrite_confirmation(chooser: *mut c_void, confirm: c_int);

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
    pub fn gtk_window_set_keep_above(window: *mut c_void, setting: c_int);
    pub fn gtk_window_get_title(window: *mut c_void) -> *const c_char;
    pub fn gtk_window_list_toplevels() -> *mut GList;
    /// Variadic: pass `"%s"` as `fmt` and the text as the one argument.
    pub fn gtk_message_dialog_new(
        parent: *mut c_void,
        flags: c_int,
        kind: c_int,
        buttons: c_int,
        fmt: *const c_char,
        ...
    ) -> *mut c_void;
    /// Variadic: pass `"%s"` as `fmt` and the text as the one argument.
    pub fn gtk_message_dialog_format_secondary_text(dialog: *mut c_void, fmt: *const c_char, ...);
    pub fn gtk_dialog_new() -> *mut c_void;
    pub fn gtk_dialog_add_button(dialog: *mut c_void, text: *const c_char, response: c_int) -> *mut c_void;
    pub fn gtk_dialog_get_content_area(dialog: *mut c_void) -> *mut c_void;
    pub fn gtk_dialog_run(dialog: *mut c_void) -> c_int;
    pub fn gtk_dialog_set_default_response(dialog: *mut c_void, response: c_int);
    pub fn gtk_entry_set_activates_default(entry: *mut c_void, setting: c_int);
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
    pub fn gtk_list_box_unselect_all(lb: *mut c_void);
    pub fn gtk_list_box_row_is_selected(row: *mut c_void) -> c_int;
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
    pub fn gtk_label_set_width_chars(label: *mut c_void, n: c_int);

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
    pub fn gtk_text_buffer_get_selection_bounds(
        buf: *mut c_void,
        start: *mut GtkTextIter,
        end: *mut GtkTextIter,
    ) -> c_int;
    pub fn gtk_text_buffer_get_iter_at_offset(buf: *mut c_void, iter: *mut GtkTextIter, char_offset: c_int);
    pub fn gtk_text_buffer_get_iter_at_line(buf: *mut c_void, iter: *mut GtkTextIter, line_number: c_int);
    pub fn gtk_text_buffer_delete(buf: *mut c_void, start: *mut GtkTextIter, end: *mut GtkTextIter);
    pub fn gtk_text_buffer_insert(buf: *mut c_void, iter: *mut GtkTextIter, text: *const c_char, len: c_int);
    pub fn gtk_text_buffer_begin_user_action(buf: *mut c_void);
    pub fn gtk_text_buffer_end_user_action(buf: *mut c_void);
    pub fn gtk_text_buffer_place_cursor(buf: *mut c_void, iter: *const GtkTextIter);
    pub fn gtk_text_iter_get_offset(iter: *const GtkTextIter) -> c_int;
    pub fn gtk_text_view_set_editable(tv: *mut c_void, setting: c_int);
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
    pub fn gtk_widget_set_sensitive(widget: *mut c_void, sensitive: c_int);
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
    pub fn gdk_event_get_keycode(event: *const c_void, keycode: *mut u16) -> c_int;
    pub fn gdk_keymap_get_default() -> *mut c_void;
    pub fn gdk_keymap_translate_keyboard_state(
        keymap: *mut c_void,
        hardware_keycode: c_uint,
        state: c_uint,
        group: c_int,
        keyval: *mut c_uint,
        effective_group: *mut c_int,
        level: *mut c_int,
        consumed: *mut c_uint,
    ) -> c_int;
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

/// Copy a C string into a `String` (lossy UTF-8); empty for NULL.
///
/// # Safety
///
/// `p` must be NULL or point to a NUL-terminated string that stays valid
/// for the duration of the call.
pub unsafe fn ptr_to_string(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

// The helpers below take GTK pointers but stay safe fns: tabit-gui calls
// them from many places. Invariant: the pointer is NULL (checked, nothing
// happens) or a live object of the named GTK type, handed out by GTK on
// the GTK main thread.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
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

/// A live widget's CSS padding: (left + right, top + bottom).
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn padding_of(widget: *mut c_void) -> (i32, i32) {
    extern "C" {
        fn gtk_style_context_get_state(ctx: *mut c_void) -> c_uint;
        fn gtk_style_context_get_padding(ctx: *mut c_void, state: c_uint, out: *mut [i16; 4]);
    }
    if widget.is_null() {
        return (0, 0);
    }
    let mut b = [0i16; 4]; // GtkBorder: left, right, top, bottom
    unsafe {
        let ctx = gtk_widget_get_style_context(widget);
        gtk_style_context_get_padding(ctx, gtk_style_context_get_state(ctx), &mut b);
    }
    (i32::from(b[0]) + i32::from(b[1]), i32::from(b[2]) + i32::from(b[3]))
}

#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or a live widget (see add_class)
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

#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or a live GtkCssProvider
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
                GTK_STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
            );
        }
        provider
    }
}

/// Remove all children from a GTK container (used when swapping single-child panes cleanly).
#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or a live GtkContainer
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

/// Take every row out of a GtkListBox and return the row that was
/// selected (NULL when none). GTK forgets the list's selected row when
/// that row is removed, but the row keeps its own selected flag. Put back,
/// it then looks selected while the list says nothing is, and
/// `gtk_list_box_select_row` skips it because it is "already selected".
/// So the selection is cleared first, while the rows are still in the list.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or a live GtkListBox
pub fn listbox_clear(listbox: *mut c_void) -> *mut c_void {
    if listbox.is_null() {
        return ptr::null_mut();
    }
    let sel = unsafe { gtk_list_box_get_selected_row(listbox) };
    unsafe { gtk_list_box_unselect_all(listbox) };
    container_clear(listbox);
    sel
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

/// Key value and modifier state of a key event; (0, 0) for NULL.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or the GdkEvent GTK passed to a handler
pub fn event_key(event: *const c_void) -> (u32, u32) {
    let mut kv = 0u32;
    let mut st = 0u32;
    if event.is_null() {
        return (0, 0);
    }
    unsafe {
        gdk_event_get_keyval(event, &mut kv);
        gdk_event_get_state(event, &mut st);
    }
    (kv, st)
}

/// The keyval of a key event's key in the first keyboard layout, so
/// Ctrl+C on a Cyrillic layout still reads as c; the event's own keyval
/// when GDK cannot tell; 0 for NULL.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or the GdkEvent GTK passed to a handler
pub fn event_key_first_layout(event: *const c_void) -> u32 {
    if event.is_null() {
        return 0;
    }
    unsafe {
        let mut code = 0u16;
        let mut kv = 0u32;
        let keymap = gdk_keymap_get_default();
        if gdk_event_get_keycode(event, &mut code) != 0
            && !keymap.is_null()
            && gdk_keymap_translate_keyboard_state(
                keymap,
                c_uint::from(code),
                0,
                0,
                &mut kv,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) != 0
        {
            return kv;
        }
        gdk_event_get_keyval(event, &mut kv);
        kv
    }
}

/// Button number and modifier state of a button event; (0, 0) for NULL.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or the GdkEvent GTK passed to a handler
pub fn event_button(event: *const c_void) -> (u32, u32) {
    let mut btn = 0u32;
    let mut st = 0u32;
    if event.is_null() {
        return (0, 0);
    }
    unsafe {
        gdk_event_get_button(event, &mut btn);
        gdk_event_get_state(event, &mut st);
    }
    (btn, st)
}

/// GdkEventType of an event; -1 for NULL.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or the GdkEvent GTK passed to a handler
pub fn event_type(event: *const c_void) -> c_int {
    if event.is_null() {
        return -1;
    }
    unsafe { gdk_event_get_event_type(event) }
}

/// Put `text` on the CLIPBOARD selection.
pub fn clipboard_set_text(text: &str) {
    let name = cstr("CLIPBOARD");
    let cs = cstr(text);
    unsafe {
        let cb = gtk_clipboard_get(gdk_atom_intern(name.as_ptr(), 0));
        if !cb.is_null() {
            gtk_clipboard_set_text(cb, cs.as_ptr(), -1);
        }
    }
}

/// Take ownership of a g_malloc'd C string.
fn take_gchar(raw: *mut c_char) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
    unsafe { g_free(raw as *mut c_void) };
    Some(s)
}

/// `file://` URI -> local path (GLib rules); None for other schemes.
pub fn filename_from_uri(uri: &str) -> Option<String> {
    let cs = cstr(uri);
    let mut err: *mut c_void = ptr::null_mut();
    let raw = unsafe { g_filename_from_uri(cs.as_ptr(), ptr::null_mut(), &mut err) };
    if !err.is_null() {
        unsafe { g_error_free(err) };
    }
    take_gchar(raw)
}

/// Absolute local path -> `file://` URI (GLib rules).
pub fn filename_to_uri(path: &str) -> Option<String> {
    let cs = cstr(path);
    let mut err: *mut c_void = ptr::null_mut();
    let raw = unsafe { g_filename_to_uri(cs.as_ptr(), ptr::null(), &mut err) };
    if !err.is_null() {
        unsafe { g_error_free(err) };
    }
    take_gchar(raw)
}

/// URIs of a `text/uri-list` drop.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or the GtkSelectionData of a drop
pub fn selection_uris(selection_data: *mut c_void) -> Vec<String> {
    if selection_data.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    unsafe {
        let arr = gtk_selection_data_get_uris(selection_data);
        if arr.is_null() {
            return out;
        }
        let mut i = 0;
        loop {
            let p = *arr.add(i);
            if p.is_null() {
                break;
            }
            out.push(CStr::from_ptr(p).to_string_lossy().into_owned());
            i += 1;
        }
        g_strfreev(arr);
    }
    out
}

/// Accept `text/uri-list` drops (copy action) on a widget.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or a live widget
pub fn drag_dest_set_uri_list(widget: *mut c_void) {
    if widget.is_null() {
        return;
    }
    let target = cstr("text/uri-list");
    let entry = GtkTargetEntry {
        target: target.as_ptr(),
        flags: 0,
        info: 0,
    };
    // GTK copies the target list, so the CString may go after the call
    unsafe { gtk_drag_dest_set(widget, GTK_DEST_DEFAULT_ALL, &entry, 1, GDK_ACTION_COPY) };
}

thread_local! {
    static WORDS: std::cell::Cell<(&'static str, Option<&'static str>)> = const { std::cell::Cell::new(("Cancel", None)) };
}

/// The words on the buttons that the dialogs here have. No `ok`: GTK's own.
pub fn set_words(cancel: &'static str, ok: Option<&'static str>) {
    WORDS.set((cancel, ok));
}

/// Put that word on the OK button GTK gave `dlg`.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // a live GtkDialog
pub fn say_ok(dlg: *mut c_void) {
    extern "C" {
        fn gtk_dialog_get_widget_for_response(dlg: *mut c_void, response: c_int) -> *mut c_void;
    }
    let Some(ok) = WORDS.get().1 else { return };
    unsafe {
        let b = gtk_dialog_get_widget_for_response(dlg, GTK_RESPONSE_OK);
        if !b.is_null() {
            gtk_button_set_label(b, cstr(ok).as_ptr());
        }
    }
}

/// A message dialog that does not block: it shows, and closes itself on any
/// response. No nested main loop, so it is safe to open while app state is
/// borrowed (Python `_note_msg`).
#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or a live GtkWindow
pub fn show_message(parent: *mut c_void, kind: c_int, text: &str, secondary: Option<&str>) {
    let fmt = cstr("%s");
    let t = cstr(text);
    unsafe {
        let dlg = gtk_message_dialog_new(parent, GTK_DIALOG_MODAL, kind, GTK_BUTTONS_OK, fmt.as_ptr(), t.as_ptr());
        if dlg.is_null() {
            return;
        }
        if let Some(sec) = secondary {
            let s2 = cstr(sec);
            gtk_message_dialog_format_secondary_text(dlg, fmt.as_ptr(), s2.as_ptr());
        }
        say_ok(dlg);
        crate::events::connect_int(dlg, "response", move |_r| {
            gtk_widget_destroy(dlg);
        });
        gtk_widget_show_all(dlg);
    }
}

extern "C" {
    fn g_app_info_launch_default_for_uri(uri: *const c_char, context: *mut c_void, error: *mut *mut c_void) -> c_int;
    fn g_app_info_get_default_for_uri_scheme(uri_scheme: *const c_char) -> *mut c_void;
    fn g_app_info_launch_uris(
        appinfo: *mut c_void,
        uris: *mut GList,
        context: *mut c_void,
        error: *mut *mut c_void,
    ) -> c_int;
}

/// Hand a URI to the desktop's default handler (Python `_open_uri`).
/// Deliberately with no launch context: a context sets
/// DESKTOP_STARTUP_ID, and a browser that is already running then leaves a
/// busy cursor over tabit until the startup sequence times out.
pub fn open_uri(uri: &str) -> bool {
    let cs = cstr(uri);
    let mut err: *mut c_void = ptr::null_mut();
    let ok = unsafe { g_app_info_launch_default_for_uri(cs.as_ptr(), ptr::null_mut(), &mut err) };
    if !err.is_null() {
        unsafe { g_error_free(err) };
    }
    ok != 0
}

/// Show a URI in the app that handles `http`, not in whatever claims its
/// own type (Python `_open_in_browser`). Falls back to `open_uri`.
pub fn open_uri_in_browser(uri: &str) -> bool {
    let scheme = cstr("http");
    let app = unsafe { g_app_info_get_default_for_uri_scheme(scheme.as_ptr()) };
    if app.is_null() {
        return open_uri(uri);
    }
    let cs = cstr(uri);
    let mut node = GList {
        data: cs.as_ptr() as *mut c_void,
        next: ptr::null_mut(),
        prev: ptr::null_mut(),
    };
    let mut err: *mut c_void = ptr::null_mut();
    let ok = unsafe { g_app_info_launch_uris(app, &mut node, ptr::null_mut(), &mut err) };
    unsafe {
        if !err.is_null() {
            g_error_free(err);
        }
        g_object_unref(app);
    }
    ok != 0 || open_uri(uri)
}

/// A file chooser with Cancel and `accept` buttons (accept answers
/// GTK_RESPONSE_OK). Show it and handle "response"; never run it.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or a live GtkWindow
pub fn new_file_chooser(parent: *mut c_void, title: &str, action: c_int, accept: &str) -> *mut c_void {
    let t = cstr(title);
    let cancel = cstr(WORDS.get().0);
    let ok = cstr(accept);
    unsafe {
        gtk_file_chooser_dialog_new(
            t.as_ptr(),
            parent,
            action,
            cancel.as_ptr(),
            GTK_RESPONSE_CANCEL,
            ok.as_ptr(),
            GTK_RESPONSE_OK,
            ptr::null::<c_char>(),
        )
    }
}

/// Selected file of a chooser, if any.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or a live GtkFileChooser
pub fn file_chooser_filename(chooser: *mut c_void) -> Option<String> {
    if chooser.is_null() {
        return None;
    }
    take_gchar(unsafe { gtk_file_chooser_get_filename(chooser) })
}
