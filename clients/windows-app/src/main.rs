//! Freefall for Windows: a tray icon and a floating bar around the Windows
//! client. Type or say a request; Freefall answers in the bar and out loud.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod audio;
mod brain;
mod engine;
mod icon;
mod settings;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
fn main() {
    ui::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("freefall-app runs on Windows only");
    std::process::exit(2);
}
