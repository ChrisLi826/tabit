fn main() {
    // Homebrew's folder is not one the Mac's linker looks in
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-env-changed=HOMEBREW_PREFIX");
        let arm = std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64");
        let brew = std::env::var("HOMEBREW_PREFIX").unwrap_or_else(|_| if arm { "/opt/homebrew" } else { "/usr/local" }.into());
        println!("cargo:rustc-link-search=native={brew}/lib");
    }
    for lib in ["gtk-3", "glib-2.0", "gobject-2.0"] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
