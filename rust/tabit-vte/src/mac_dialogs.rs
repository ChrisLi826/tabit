//! A Mac's small windows get a solid title bar. GTK gives every new GtkDialog
//! a title bar of its own and with it a see-through "visual". It then takes
//! the bar away again and leaves the visual (gtk_dialog_constructed, GTK
//! 3.24). On a Mac such a window has no background, so macOS draws its title
//! right over the text of the window behind. Menus and tooltips are no
//! dialogs: they stay see-through. `sudo_askpass` uses this file too.

use libc::{c_char, c_void};

#[link(name = "gdk-3")]
extern "C" {
    fn gtk_dialog_get_type() -> usize;
    fn gtk_window_get_titlebar(window: *mut c_void) -> *mut c_void;
    fn gtk_widget_get_screen(widget: *mut c_void) -> *mut c_void;
    fn gtk_widget_set_visual(widget: *mut c_void, visual: *mut c_void);
    fn gdk_screen_get_system_visual(screen: *mut c_void) -> *mut c_void;
    fn g_type_class_ref(gtype: usize) -> *mut c_void;
    fn g_signal_override_class_handler(name: *const c_char, gtype: usize, handler: *const c_void);
    fn g_signal_chain_from_overridden_handler(widget: *mut c_void, ...);
}

/// Every dialog, just before macOS gets a window for it.
unsafe extern "C" fn realize(dialog: *mut c_void) {
    if gtk_window_get_titlebar(dialog).is_null() {
        gtk_widget_set_visual(dialog, gdk_screen_get_system_visual(gtk_widget_get_screen(dialog)));
    }
    g_signal_chain_from_overridden_handler(dialog);
}

/// Call it once, after GTK has started: it holds for all dialogs, also those
/// GTK makes itself (messages, the file chooser).
pub fn solid_title_bars() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let dialog = gtk_dialog_get_type();
        g_type_class_ref(dialog); // the signal is known once the class is there
        let f: unsafe extern "C" fn(*mut c_void) = realize;
        g_signal_override_class_handler(c"realize".as_ptr(), dialog, f as *const c_void);
    });
}
