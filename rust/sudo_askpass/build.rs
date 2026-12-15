fn main() {
    for lib in ["gtk-3", "glib-2.0", "gobject-2.0"] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
