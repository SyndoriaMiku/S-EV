//! Windows integration checks for the Hook backend. Hooks are installed and torn down in this
//! test process only; no keystrokes are sent to other applications and nothing is logged.

use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use sev_config::Config;
use sev_hook::edit_diff::edit_diff;
use sev_hook::hook_thread::{edit_inputs, is_supported_layout, process_basename};
use sev_hook::input::{Origin, SEV_EXTRA_INFO, origin_of};
use sev_hook::{
    ElevationError, ElevationRequest, HookController, RUNAS_VERB, TRAY_EXE_NAME, elevation_request,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY,
    VK_BACK,
};

fn key_input(input: &INPUT) -> &windows::Win32::UI::Input::KeyboardAndMouse::KEYBDINPUT {
    // SAFETY: the tests only build keyboard INPUTs via `edit_inputs`.
    unsafe { &input.Anonymous.ki }
}

#[test]
fn hook_controller_installs_and_stops_within_bounded_time() {
    // Disabled config: hooks stay installed but never inject into the user's apps.
    let config = Arc::new(RwLock::new(Config {
        enabled: false,
        ..Config::default()
    }));
    let started = Instant::now();
    let mut controller = HookController::start(Arc::clone(&config)).expect("hooks install");
    controller.stop();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "stop must join the hook thread promptly"
    );

    let mut second =
        HookController::start(Arc::clone(&config)).expect("hooks reinstall after stop");
    second.stop();
    let third = HookController::start(config).expect("hooks reinstall again");
    drop(third);
}

#[test]
fn synthetic_tag_is_recognized_on_the_hook_path() {
    assert_eq!(origin_of(true, SEV_EXTRA_INFO), Origin::Sev);
    assert_eq!(origin_of(true, 0), Origin::Other);
    assert_eq!(origin_of(false, 0), Origin::Physical);
}

#[test]
fn edit_inputs_are_tagged_ordered_and_carry_utf16_units() {
    let edit = edit_diff("ab", "a𝔸");
    let inputs = edit_inputs(&edit);
    let keys: Vec<_> = inputs.iter().map(key_input).collect();

    assert_eq!(keys.len(), 2 + 2 * 2, "one backspace and two UTF-16 units");
    assert!(inputs.iter().all(|i| i.r#type == INPUT_KEYBOARD));
    assert!(keys.iter().all(|k| k.dwExtraInfo == SEV_EXTRA_INFO));

    assert_eq!(keys[0].wVk, VK_BACK);
    assert_eq!(keys[0].dwFlags, KEYBD_EVENT_FLAGS(0));
    assert_eq!(keys[1].wVk, VK_BACK);
    assert_eq!(keys[1].dwFlags, KEYEVENTF_KEYUP);

    assert_eq!(keys[2].wVk, VIRTUAL_KEY(0));
    assert_eq!(keys[2].wScan, 0xD835);
    assert_eq!(keys[2].dwFlags, KEYEVENTF_UNICODE);
    assert_eq!(keys[3].wScan, 0xD835);
    assert_eq!(keys[3].dwFlags, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);

    assert_eq!(keys[4].wScan, 0xDD38);
    assert_eq!(keys[4].dwFlags, KEYEVENTF_UNICODE);
    assert_eq!(keys[5].wScan, 0xDD38);
    assert_eq!(keys[5].dwFlags, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
}

#[test]
fn guarded_edit_starts_with_middle_dot_and_extra_backspace() {
    let mut edit = edit_diff("dat", "dât");
    edit.guard = true;
    edit.backspaces += 1;
    let inputs = edit_inputs(&edit);
    let keys: Vec<_> = inputs.iter().map(key_input).collect();

    assert_eq!(keys.len(), 2 + 3 * 2 + 2 * 2);
    assert_eq!(keys[0].wVk, VIRTUAL_KEY(0));
    assert_eq!(keys[0].wScan, 0x00B7);
    assert_eq!(keys[0].dwFlags, KEYEVENTF_UNICODE);
    assert_eq!(keys[1].wScan, 0x00B7);
    assert_eq!(keys[1].dwFlags, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
    for key in &keys[2..8] {
        assert_eq!(key.wVk, VK_BACK);
    }
    assert_eq!(keys[8].wScan, 0x00E2);
    assert_eq!(keys[10].wScan, 0x0074);
}

#[test]
fn empty_edit_produces_no_input() {
    assert!(edit_inputs(&edit_diff("", "")).is_empty());
}

#[test]
fn layout_accepts_english_and_vietnamese_only() {
    assert!(is_supported_layout(0x0409)); // en-US
    assert!(is_supported_layout(0x0809)); // en-GB
    assert!(is_supported_layout(0x042A)); // vi-VN
    assert!(!is_supported_layout(0x040C)); // fr-FR
    assert!(!is_supported_layout(0x0411)); // ja-JP
}

#[test]
fn process_basename_is_lowercase_file_name() {
    assert_eq!(
        process_basename(r"C:\Windows\System32\NOTEPAD.EXE"),
        "notepad.exe"
    );
    assert_eq!(process_basename("C:/Apps/sev-tray.exe"), "sev-tray.exe");
    assert_eq!(process_basename("code.exe"), "code.exe");
}

#[test]
fn elevation_request_uses_runas_and_only_for_the_tray() {
    let tray = Path::new(r"C:\Portable\sev-tray.exe");
    assert_eq!(
        elevation_request(tray),
        Ok(ElevationRequest {
            verb: RUNAS_VERB,
            exe: tray.to_path_buf(),
        })
    );
    assert_eq!(RUNAS_VERB, "runas");
    assert_eq!(TRAY_EXE_NAME, "sev-tray.exe");
    let upper = Path::new(r"C:\Portable\SEV-TRAY.EXE");
    assert_eq!(elevation_request(upper).unwrap().verb, "runas");

    let notepad = Path::new(r"C:\Windows\notepad.exe");
    assert_eq!(
        elevation_request(notepad),
        Err(ElevationError::NotTrayExe(notepad.to_path_buf()))
    );
}

#[test]
fn uac_cancellation_maps_to_a_clear_cancelled_error() {
    let cancelled = ElevationError::from_win32(1223); // ERROR_CANCELLED
    assert_eq!(cancelled, ElevationError::Cancelled);
    let message = cancelled.to_string().to_lowercase();
    assert!(message.contains("cancel"), "clear message, got {message:?}");

    assert_eq!(ElevationError::from_win32(5), ElevationError::Failed(5));
    assert!(ElevationError::Failed(5).to_string().contains('5'));
}
