//! "tabit Desktop": the desktop view's eyes and hands on a Mac. A program of
//! its own, for two reasons. macOS ties a permission to the exact program, so
//! tabit would lose Screen Recording and Accessibility at each update; this
//! one stays as it is until `VERSION` changes. And what tabit itself may do,
//! every program in its tabs may do too, AI agents as well.
//!
//! tabit starts it with the path of a socket, and it connects there twice:
//! "eyes" for the picture, "hands" for the rest, so that a long text does not
//! hold up the picture. Each question is one line of JSON, each answer too; a
//! picture's bytes follow its line. It ends when tabit hangs up.

/// Raise it with every change to this program: the installer leaves a "tabit
/// Desktop" of the same version alone, and only a new version reaches the user.
const VERSION: &str = "4";

#[cfg(target_os = "macos")]
mod hands;
#[cfg(target_os = "macos")]
mod talk;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("{VERSION}");
        return;
    }
    #[cfg(target_os = "macos")]
    talk::run();
    #[cfg(not(target_os = "macos"))]
    eprintln!("tabit Desktop is for a Mac");
}
