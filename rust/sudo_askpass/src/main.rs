//! Native GTK3 SUDO_ASKPASS dialog replacing `sudo_askpass.py`.
//!
//! Prints the entered password to stdout (exit 0) or nothing on cancel (exit 1).
//!
//! In an AI tab (`TABIT_ASKPASS_PORT` set, see `askpass_env` in tabit-gui)
//! it is also the tab's `SSH_ASKPASS`: the question goes to Tabit Chat as a
//! card, and the desktop dialog shows too; the first answer wins.

mod chat;
#[cfg(target_os = "macos")]
#[path = "../../tabit-vte/src/mac_dialogs.rs"]
mod mac_dialogs;

use libc::{c_char, c_int, c_void};
use std::env;
use std::ffi::{CStr, CString};
use std::io::{self, Write};
use std::process::ExitCode;
use std::ptr;
use tabit_core::lang::{tr, trf};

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
    fn g_signal_connect_data(
        instance: *mut c_void,
        signal: *const c_char,
        handler: *const c_void,
        data: *mut c_void,
        destroy: *const c_void,
        flags: c_int,
    ) -> std::os::raw::c_ulong;
}

/// What the dialog asks for.
#[derive(Clone, Copy, PartialEq)]
pub enum Ask {
    /// tabit's own sudo (install, Tailscale): the text it always had
    Sudo,
    /// a command in an AI tab: a hidden field
    Secret,
    /// a question to type an answer to (ssh's yes/no)
    Text,
    /// only yes or no (`SSH_ASKPASS_PROMPT=confirm`)
    Confirm,
}

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new("").unwrap())
}

fn run_dialog(prompt: &str, ask: Ask) -> Option<String> {
    let (dialog, entry) = build_dialog(prompt, ask)?;
    unsafe {
        let resp = gtk_dialog_run(dialog);
        let password = if resp == GTK_RESPONSE_OK { Some(entry_text(entry)) } else { None };
        close_dialog(dialog);
        password
    }
}

unsafe fn entry_text(entry: *mut c_void) -> String {
    if entry.is_null() {
        return String::new();
    }
    let ptr = gtk_entry_get_text(entry);
    if ptr.is_null() {
        String::new()
    } else {
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

unsafe fn close_dialog(dialog: *mut c_void) {
    gtk_widget_destroy(dialog);
    while gtk_events_pending() != 0 {
        gtk_main_iteration_do(0);
    }
}

/// The dialog, shown, and its field (null for `Ask::Confirm`); None with
/// no display.
fn build_dialog(prompt: &str, ask: Ask) -> Option<(*mut c_void, *mut c_void)> {
    if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == 0 {
        return None;
    }
    // Not an app with an icon in the Dock: one started in a tab would share
    // the tab's group, and Force Quit on its icon would end every AI tab
    #[cfg(target_os = "macos")]
    {
        #[link(name = "ApplicationServices", kind = "framework")]
        extern "C" {
            fn TransformProcessType(psn: *const [u32; 2], to: u32) -> i32;
        }
        const THIS_PROCESS: [u32; 2] = [0, 2];
        const WINDOWS_ONLY: u32 = 4;
        unsafe { TransformProcessType(&THIS_PROCESS, WINDOWS_ONLY) };
        mac_dialogs::solid_title_bars();
    }

    let user = env::var("USER")
        .or_else(|_| env::var("LOGNAME"))
        .unwrap_or_else(|_| "user".to_string());

    let title = cstr(tr("tabit — Authentication required"));
    let cancel_lbl = cstr(tr("_Cancel"));
    let ok_lbl = cstr(tr("_OK"));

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
        let (what, more) = if ask == Ask::Sudo {
            (tr("Administrator privileges are required"), tr("System packages (GTK/VTE/…) may need updating via apt."))
        } else {
            (
                tr("A command in an AI tab asks you"),
                tr("You can also answer in Tabit Chat. The answer goes only to that command."),
            )
        };
        let head_markup = cstr(&format!("<b>{what}</b>\n{more}"));
        gtk_label_set_markup(head, head_markup.as_ptr());
        gtk_label_set_xalign(head, 0.0);
        gtk_label_set_line_wrap(head, 1);
        gtk_box_pack_start(content, head, 0, 0, 0);

        if ask == Ask::Sudo {
            let who_txt = cstr(&trf(format!("Password for {user}:")));
            let who = gtk_label_new(who_txt.as_ptr());
            gtk_label_set_xalign(who, 0.0);
            gtk_box_pack_start(content, who, 0, 0, 0);
        }

        let entry = if ask == Ask::Confirm { ptr::null_mut() } else { gtk_entry_new() };
        if !entry.is_null() {
            gtk_entry_set_visibility(entry, (ask == Ask::Text) as c_int);
            if ask != Ask::Text {
                gtk_entry_set_input_purpose(entry, GTK_INPUT_PURPOSE_PASSWORD);
            }
            gtk_entry_set_activates_default(entry, 1);
            gtk_widget_set_hexpand(entry, 1);
            gtk_box_pack_start(content, entry, 0, 0, 0);
        }

        if !prompt.is_empty() && (ask != Ask::Sudo || (prompt != "Password:" && prompt != "password:")) {
            let p_c = cstr(&trf(prompt));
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
        if !entry.is_null() {
            gtk_widget_grab_focus(entry);
        }
        Some((dialog, entry))
    }
}

static RESPONSE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn on_response(_dialog: *mut c_void, resp: c_int, _data: *mut c_void) {
    RESPONSE.store(if resp == GTK_RESPONSE_OK { 1 } else { 2 }, std::sync::atomic::Ordering::SeqCst);
}

/// Esc or the window's close button: a cancel. TRUE keeps GTK from
/// destroying the window itself; `close_dialog` does that once.
extern "C" fn on_delete(_w: *mut c_void, _ev: *mut c_void, _data: *mut c_void) -> c_int {
    RESPONSE.store(2, std::sync::atomic::Ordering::SeqCst);
    1
}

/// The desktop dialog without blocking: `poll` is called between events and
/// ends the wait with its answer. Returns (answer, came from the dialog).
/// With no display only `poll` answers.
pub fn dialog_or(prompt: &str, ask: Ask, mut poll: impl FnMut() -> Option<Option<String>>) -> (Option<String>, bool) {
    let shown = build_dialog(prompt, ask);
    if let Some((dialog, _)) = shown {
        let (sig, del) = (cstr("response"), cstr("delete-event"));
        unsafe {
            g_signal_connect_data(dialog, sig.as_ptr(), on_response as *const c_void, ptr::null_mut(), ptr::null(), 0);
            g_signal_connect_data(dialog, del.as_ptr(), on_delete as *const c_void, ptr::null_mut(), ptr::null(), 0);
        }
    }
    loop {
        if let Some((dialog, entry)) = shown {
            unsafe {
                while gtk_events_pending() != 0 {
                    gtk_main_iteration_do(0);
                }
                match RESPONSE.load(std::sync::atomic::Ordering::SeqCst) {
                    0 => {}
                    r => {
                        let got = (r == 1).then(|| entry_text(entry));
                        close_dialog(dialog);
                        return (got, true);
                    }
                }
            }
        }
        if let Some(got) = poll() {
            if let Some((dialog, _)) = shown {
                unsafe { close_dialog(dialog) };
            }
            return (got, false);
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
}

fn main() -> ExitCode {
    // sudo runs this with the environment it was started in: the language is
    // the one of Settings, else that of the command that asks
    tabit_core::lang::follow_settings();
    let prompt = env::args().nth(1).unwrap_or_else(|| "Password:".to_string());
    let answer = match chat::ask(&prompt) {
        Some(got) => got,
        // in an AI tab that Tabit Chat could not take: the same question,
        // on the desktop only
        None if chat::in_ai_tab() => {
            let ask = chat::ask_kind(&prompt);
            run_dialog(&prompt, ask).map(|v| if ask == Ask::Confirm { String::new() } else { v })
        }
        None => run_dialog(&prompt, Ask::Sudo),
    };
    let Some(mut password) = answer else {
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
