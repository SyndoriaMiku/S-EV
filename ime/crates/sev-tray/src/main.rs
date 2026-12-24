#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backend;
mod settings;
mod single_instance;

fn main() {
    if let Err(error) = app::run() {
        eprintln!("S-EV tray: {error}");
    }
}
