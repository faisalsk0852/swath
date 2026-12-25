#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// The demo shows single screens and leaves out the shell.
#![cfg_attr(feature = "demo", allow(dead_code))]
mod copied;
#[cfg(feature = "demo")]
mod demo;
mod feedback;
mod kit;
mod main_window;
#[cfg(not(feature = "demo"))]
mod mark;
#[cfg(not(feature = "demo"))]
mod reader;
mod settings_pages;
mod shared;
#[cfg(not(feature = "demo"))]
mod shell;
mod small_windows;
mod update;
mod win;
mod words;

#[cfg(feature = "demo")]
fn main() -> eframe::Result {
    demo::run()
}

#[cfg(not(feature = "demo"))]
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        return println!("{}", update::VERSION);
    }
    if let Err(e) = shell::run() {
        win::say(&format!("Swath can't start.\n\n{e}"));
    }
}
