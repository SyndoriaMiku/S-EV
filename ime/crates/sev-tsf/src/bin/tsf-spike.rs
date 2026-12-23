//! Temporary Task 1 probe. Remove once `ime/docs/tsf-spike.md` records the results.
//!
//! Usage:
//!   tsf-spike status                 (read-only; no COM initialization)
//!   tsf-spike register <sev_tsf.dll> (refuses: machine-wide TSF profile API is out of HKCU scope)
//!   tsf-spike unregister             (removes this probe's partial HKCU CLSID tree only)
//!   tsf-spike watch <milliseconds>   (waits for the TIP's Activate signal)

use std::env;
use std::process::ExitCode;

use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::PCWSTR;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let needs_com = matches!(args.as_slice(), [cmd, _] if cmd == "register")
        || matches!(args.as_slice(), [cmd] if cmd == "unregister");

    let mut com_initialized = false;
    if needs_com {
        // SAFETY: the process owns its main thread; paired with CoUninitialize below.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_err() {
            eprintln!("error: CoInitializeEx failed: {hr:?}");
            return ExitCode::FAILURE;
        }
        com_initialized = true;
    }

    let result: Result<(), String> = match args.as_slice() {
        [cmd] if cmd == "status" => {
            println!("hkcu_clsid_registered={}", sev_tsf::user_tip_registered());
            Ok(())
        }
        [cmd, dll] if cmd == "register" => sev_tsf::register_user_tip(dll)
            .map(|()| println!("registered"))
            .map_err(|e| e.to_string()),
        [cmd] if cmd == "unregister" => sev_tsf::unregister_user_tip()
            .map(|()| println!("unregistered"))
            .map_err(|e| e.to_string()),
        [cmd, ms] if cmd == "watch" => ms
            .parse::<u32>()
            .map_err(|e| format!("bad milliseconds: {e}"))
            .and_then(watch),
        _ => Err("usage: tsf-spike status | register <dll> | unregister | watch <ms>".into()),
    };

    if com_initialized {
        // SAFETY: balances the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Waits up to `ms` for the spike TIP to signal activation. Reports only that fact;
/// it never reads or writes keyboard text.
fn watch(ms: u32) -> Result<(), String> {
    let name: Vec<u16> = sev_tsf::ACTIVATION_EVENT
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: NUL-terminated name; auto-reset, initially unsignaled.
    let event = unsafe { CreateEventW(None, false, false, PCWSTR(name.as_ptr())) }
        .map_err(|e| format!("CreateEventW failed: {e}"))?;
    // SAFETY: `event` is a valid handle from CreateEventW.
    let wait = unsafe { WaitForSingleObject(event, ms) };
    // SAFETY: `event` is a valid handle owned by this function.
    let _ = unsafe { CloseHandle(event) };
    if wait == WAIT_OBJECT_0 {
        println!("activated=true");
        Ok(())
    } else if wait == WAIT_TIMEOUT {
        println!("activated=false (timeout)");
        Err("timed out waiting for activation".into())
    } else {
        println!("activated=false (wait failed: {wait:?})");
        Err("wait failed".into())
    }
}
