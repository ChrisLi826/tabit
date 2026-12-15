fn main() {
    for lib in [
        "vte-2.91",
        "gtk-3",
        "gdk-3",
        "gdk_pixbuf-2.0",
        "pango-1.0",
        "gobject-2.0",
        "gio-2.0",
        "glib-2.0",
    ] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
