//! Native GTK3 SUDO_ASKPASS dialog replacing `sudo_askpass.py`.
//!
//! Prints the entered password to stdout (exit 0) or nothing on cancel (exit 1).

use libc::{c_char, c_int, c_void};
use std::env;
use std::ffi::{CStr, CString};
use std::io::{self, Write};
use std::process::ExitCode;
use std::ptr;

const GTK_RESPONSE_OK: c_int = -5;
const GTK_RESPONSE_CANCEL: c_int = -6;
const GTK_INPUT_PURPOSE_PASSWORD: c_int = 7;

extern "C" {
    fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> c_int;
    fn gtk_events_pending() -> c_int;
    fn gtk_main_iteration_do(blocking: c_int) -> c_int;
    fn gtk_dialog_new_with_buttons(
        title: *const c_char,
        parent: *mut c_void,
        flags: c_int,
        first_button_text: *const c_char,
        ...
    ) -> *mut c_void;
    fn gtk_dialog_set_default_response(dialog: *mut c_void, response_id: c_int);
    fn gtk_dialog_get_content_area(dialog: *mut c_void) -> *mut c_void;
    fn gtk_dialog_run(dialog: *mut c_void) -> c_int;

    fn gtk_window_set_default_size(window: *mut c_void, width: c_int, height: c_int);
    fn gtk_window_set_resizable(window: *mut c_void, resizable: c_int);
    fn gtk_window_set_modal(window: *mut c_void, modal: c_int);
    fn gtk_window_set_keep_above(window: *mut c_void, setting: c_int);

    fn gtk_box_set_spacing(box_w: *mut c_void, spacing: c_int);
    fn gtk_box_pack_start(
        box_w: *mut c_void,
        child: *mut c_void,
        expand: c_int,
        fill: c_int,
        padding: u32,
    );

    fn gtk_widget_set_margin_top(widget: *mut c_void, margin: c_int);
    fn gtk_widget_set_margin_bottom(widget: *mut c_void, margin: c_int);
    fn gtk_widget_set_margin_start(widget: *mut c_void, margin: c_int);
    fn gtk_widget_set_margin_end(widget: *mut c_void, margin: c_int);
    fn gtk_widget_set_hexpand(widget: *mut c_void, expand: c_int);
    fn gtk_widget_show_all(widget: *mut c_void);
    fn gtk_widget_grab_focus(widget: *mut c_void);
    fn gtk_widget_destroy(widget: *mut c_void);

    fn gtk_label_new(str: *const c_char) -> *mut c_void;
    fn gtk_label_set_markup(label: *mut c_void, str: *const c_char);
    fn gtk_label_set_xalign(label: *mut c_void, xalign: f32);
    fn gtk_label_set_line_wrap(label: *mut c_void, wrap: c_int);

    fn gtk_entry_new() -> *mut c_void;
    fn gtk_entry_set_visibility(entry: *mut c_void, visible: c_int);
    fn gtk_entry_set_input_purpose(entry: *mut c_void, purpose: c_int);
    fn gtk_entry_set_activates_default(entry: *mut c_void, setting: c_int);
    fn gtk_entry_get_text(entry: *mut c_void) -> *const c_char;

    fn g_markup_escape_text(text: *const c_char, length: isize) -> *mut c_char;
    fn g_free(mem: *mut c_void);
}

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new("").unwrap())
}

fn run_dialog(prompt: &str) -> Option<String> {
    if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == 0 {
        return None;
    }

    let user = env::var("USER")
        .or_else(|_| env::var("LOGNAME"))
        .unwrap_or_else(|_| "user".to_string());

    let title = cstr("tabit — Authentication required");
    let cancel_lbl = cstr("_Cancel");
    let ok_lbl = cstr("_OK");

    unsafe {
        let dialog = gtk_dialog_new_with_buttons(
            title.as_ptr(),
            ptr::null_mut(),
            0,
            cancel_lbl.as_ptr(),
            GTK_RESPONSE_CANCEL,
            ok_lbl.as_ptr(),
            GTK_RESPONSE_OK,
            ptr::null::<c_char>(),
        );
        if dialog.is_null() {
            return None;
        }
        gtk_window_set_modal(dialog, 1);
        gtk_window_set_default_size(dialog, 420, 0);
        gtk_window_set_resizable(dialog, 0);
        gtk_window_set_keep_above(dialog, 1);
        gtk_dialog_set_default_response(dialog, GTK_RESPONSE_OK);

        let content = gtk_dialog_get_content_area(dialog);
        gtk_box_set_spacing(content, 10);
        gtk_widget_set_margin_top(content, 14);
        gtk_widget_set_margin_bottom(content, 14);
        gtk_widget_set_margin_start(content, 14);
        gtk_widget_set_margin_end(content, 14);

        let head = gtk_label_new(ptr::null());
        let head_markup = cstr(
            "<b>Administrator privileges are required</b>\n\
             System packages (GTK/VTE/…) may need updating via apt.",
        );
        gtk_label_set_markup(head, head_markup.as_ptr());
        gtk_label_set_xalign(head, 0.0);
        gtk_label_set_line_wrap(head, 1);
        gtk_box_pack_start(content, head, 0, 0, 0);

        let who_txt = cstr(&format!("Password for {user}:"));
        let who = gtk_label_new(who_txt.as_ptr());
        gtk_label_set_xalign(who, 0.0);
        gtk_box_pack_start(content, who, 0, 0, 0);

        let entry = gtk_entry_new();
        gtk_entry_set_visibility(entry, 0);
        gtk_entry_set_input_purpose(entry, GTK_INPUT_PURPOSE_PASSWORD);
        gtk_entry_set_activates_default(entry, 1);
        gtk_widget_set_hexpand(entry, 1);
        gtk_box_pack_start(content, entry, 0, 0, 0);

        if !prompt.is_empty() && prompt != "Password:" && prompt != "password:" {
            let p_c = cstr(prompt);
            let esc_ptr = g_markup_escape_text(p_c.as_ptr(), -1);
            if !esc_ptr.is_null() {
                let esc = CStr::from_ptr(esc_ptr).to_string_lossy().into_owned();
                g_free(esc_ptr as *mut c_void);
                let hint_markup = cstr(&format!("<span size='small' color='#888'>{esc}</span>"));
                let hint = gtk_label_new(ptr::null());
                gtk_label_set_markup(hint, hint_markup.as_ptr());
                gtk_label_set_xalign(hint, 0.0);
                gtk_label_set_line_wrap(hint, 1);
                gtk_box_pack_start(content, hint, 0, 0, 0);
            }
        }

        gtk_widget_show_all(dialog);
        gtk_widget_grab_focus(entry);
        let resp = gtk_dialog_run(dialog);
        let password = if resp == GTK_RESPONSE_OK {
            let ptr = gtk_entry_get_text(entry);
            if ptr.is_null() {
                Some(String::new())
            } else {
                Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
            }
        } else {
            None
        };
        gtk_widget_destroy(dialog);
        while gtk_events_pending() != 0 {
            gtk_main_iteration_do(0);
        }
        password
    }
}

fn main() -> ExitCode {
    let prompt = env::args().nth(1).unwrap_or_else(|| "Password:".to_string());
    let Some(mut password) = run_dialog(&prompt) else {
        return ExitCode::FAILURE;
    };
    if !password.ends_with('\n') {
        password.push('\n');
    }
    let mut out = io::stdout();
    if out.write_all(password.as_bytes()).is_err() || out.flush().is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
