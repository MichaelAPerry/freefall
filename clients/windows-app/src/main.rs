//! Freefall for Windows: a tray icon and a floating bar around the Windows
//! client. Type or say a request; Freefall answers in the bar and out loud.
#![cfg_attr(windows, windows_subsystem = "windows")]
// Elsewhere only the platform-neutral parts build, for their unit tests.
#![cfg_attr(not(windows), allow(dead_code))]

mod audio;
mod brain;
#[cfg(windows)]
mod engine;
mod icon;
mod mark;
mod settings;
mod setup;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
fn main() {
    match setup::self_install() {
        Ok(true) => return, // the installed copy is starting
        Ok(false) => {}
        Err(e) => ui::error_box(&format!("Freefall could not install itself: {e}")),
    }
    ui::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("freefall-app runs on Windows only");
    std::process::exit(2);
}
