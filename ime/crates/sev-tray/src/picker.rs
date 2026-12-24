//! One-shot window picker: drag from the button to a window and release to resolve its process name.

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GA_ROOT, GetAncestor, GetMessageW, GetWindowThreadProcessId, HC_ACTION, MSG,
    MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostQuitMessage, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_MOUSE_LL, WM_LBUTTONUP, WM_RBUTTONDOWN,
};
use windows::core::PWSTR;

#[derive(Debug, PartialEq, Eq)]
pub enum PickerOutcome {
    Picked(String),
    Cancelled,
    Failed(String),
}

static RESULT: Mutex<Option<Sender<PickerOutcome>>> = Mutex::new(None);

fn process_name(hwnd: HWND) -> Option<(u32, String)> {
    let mut pid = 0u32;
    // SAFETY: pid is valid for writes; returns 0 for invalid windows.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    // SAFETY: handle is closed below; process only needs limited query access.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut path = vec![0u16; 32768];
    let mut length = path.len() as u32;
    // SAFETY: path is writable for `length` UTF-16 units.
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )
    };
    // SAFETY: process came from OpenProcess and is closed exactly once.
    let _ = unsafe { CloseHandle(process) };
    result.ok()?;
    let full = String::from_utf16_lossy(&path[..length as usize]);
    let base = full.rsplit(['\\', '/']).next()?.trim().to_ascii_lowercase();
    (!base.is_empty()).then_some((pid, base))
}

fn finish(outcome: PickerOutcome) -> LRESULT {
    if let Ok(mut slot) = RESULT.lock() {
        if let Some(sender) = slot.take() {
            let _ = sender.send(outcome);
        }
    }
    // SAFETY: posts WM_QUIT to this hook thread's message queue.
    unsafe { PostQuitMessage(0) };
    LRESULT(1)
}

unsafe extern "system" fn mouse_callback(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 || lparam.0 == 0 {
        // SAFETY: forwarding the callback arguments unchanged.
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let message = wparam.0 as u32;
    if message == WM_LBUTTONUP {
        // SAFETY: HC_ACTION mouse hook lparam points to MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let point = POINT {
            x: info.pt.x,
            y: info.pt.y,
        };
        // SAFETY: point is a valid screen coordinate.
        let target = unsafe { windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(point) };
        // SAFETY: target may be null; GetAncestor handles null by returning null.
        let root = unsafe { GetAncestor(target, GA_ROOT) };
        match process_name(root) {
            // Releasing on S-EV itself keeps the picker armed for the next click.
            Some((pid, _)) if pid == unsafe { GetCurrentProcessId() } => {}
            Some((_, name)) => return finish(PickerOutcome::Picked(name)),
            None => {
                return finish(PickerOutcome::Failed(
                    "Không lấy được tên tiến trình.".to_owned(),
                ));
            }
        }
    }
    if message == WM_RBUTTONDOWN {
        return finish(PickerOutcome::Cancelled);
    }
    // SAFETY: forwarding the callback arguments unchanged.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Starts the one-shot picker thread and returns the result channel.
pub fn start() -> Receiver<PickerOutcome> {
    let (sender, receiver) = channel();
    if let Ok(mut slot) = RESULT.lock() {
        *slot = Some(sender);
    }
    std::thread::spawn(move || {
        let hook = match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_callback), None, 0) } {
            Ok(hook) => hook,
            Err(error) => {
                if let Ok(mut slot) = RESULT.lock() {
                    if let Some(sender) = slot.take() {
                        let _ = sender.send(PickerOutcome::Failed(format!(
                            "Không cài được bộ chọn cửa sổ: {error}"
                        )));
                    }
                }
                return;
            }
        };
        let mut message = MSG::default();
        // SAFETY: creates this thread's message queue without consuming a message.
        let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
        loop {
            // SAFETY: this thread owns its message queue.
            let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
            if result.0 <= 0 {
                break;
            }
        }
        // SAFETY: hook came from SetWindowsHookExW on this thread.
        let _ = unsafe { UnhookWindowsHookEx(hook) };
        // Ensure no waiters hang if the thread exits unexpectedly.
        if let Ok(mut slot) = RESULT.lock() {
            if let Some(sender) = slot.take() {
                let _ = sender.send(PickerOutcome::Cancelled);
            }
        }
    });
    receiver
}
