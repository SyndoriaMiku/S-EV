#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backend;
mod evkey;
mod picker;
mod settings;
mod single_instance;
mod startup;
mod support;
mod tsf_admin;
mod update;

fn main() {
    if let Some(action) = std::env::args()
        .nth(1)
        .and_then(|arg| tsf_admin::TsfAdminAction::parse_arg(&arg))
    {
        if let Err(error) = tsf_admin::run_tsf_helper(action) {
            report_error(&error);
            std::process::exit(1);
        }
        return;
    }
    if let Err(error) = app::run() {
        report_error(&error);
    }
}

fn report_error(error: &str) {
    eprintln!("S-EV tray: {error}");
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::{PCWSTR, w};
    let text: Vec<u16> = error.encode_utf16().chain(Some(0)).collect();
    // SAFETY: the message and caption are valid NUL-terminated UTF-16 for the duration of the call.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            w!("S-EV tray"),
            MB_OK | MB_ICONERROR,
        );
    }
}
