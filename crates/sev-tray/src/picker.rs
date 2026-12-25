//! One-shot window picker: drag from the button to a window and release to resolve its process name.
//! The hovered window is framed with a purple border while the picker is armed.

use std::ffi::c_void;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, Once};

use windows::Win32::Foundation::{
    COLORREF, CloseHandle, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateSolidBrush, DeleteObject, HGDIOBJ, RGN_DIFF, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GA_ROOT, GetAncestor, GetCursorPos, GetMessageW, GetWindowRect,
    GetWindowThreadProcessId, HC_ACTION, HWND_TOPMOST, LWA_ALPHA, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE,
    PeekMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos, SetWindowsHookExW, ShowWindow,
    TranslateMessage, UnhookWindowsHookEx, WH_MOUSE_LL, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP,
};
use windows::core::{PWSTR, w};

#[derive(Debug, PartialEq, Eq)]
pub enum PickerOutcome {
    Picked(String),
    Cancelled,
    Failed(String),
}

const HIGHLIGHT_COLOR: COLORREF = COLORREF(0x00FF5A9A);
const HIGHLIGHT_THICKNESS: i32 = 3;

static RESULT: Mutex<Option<Sender<PickerOutcome>>> = Mutex::new(None);
static HIGHLIGHT_CLASS: Once = Once::new();
static HIGHLIGHT: Mutex<HighlightState> = Mutex::new(HighlightState {
    hwnd: 0,
    target: 0,
    rect: (0, 0, 0, 0),
});

struct HighlightState {
    hwnd: isize,
    target: isize,
    rect: (i32, i32, i32, i32),
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: forwarding the window message to the default window procedure.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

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

unsafe fn ensure_highlight_window() -> Option<HWND> {
    if let Ok(state) = HIGHLIGHT.lock() {
        if state.hwnd != 0 {
            return Some(HWND(state.hwnd as *mut c_void));
        }
    }
    // SAFETY: registering a small overlay window class once for the picker border.
    unsafe {
        HIGHLIGHT_CLASS.call_once(|| {
            let Ok(module) = GetModuleHandleW(None) else {
                return;
            };
            let class = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(overlay_wnd_proc),
                hInstance: HINSTANCE(module.0),
                hbrBackground: CreateSolidBrush(HIGHLIGHT_COLOR),
                lpszClassName: w!("SevPickerHighlight"),
                ..Default::default()
            };
            let _ = RegisterClassW(&class);
        });
        let module = GetModuleHandleW(None).ok()?;
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            w!("SevPickerHighlight"),
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(HINSTANCE(module.0)),
            None,
        )
        .ok()?;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        if let Ok(mut state) = HIGHLIGHT.lock() {
            state.hwnd = hwnd.0 as isize;
        }
        Some(hwnd)
    }
}

unsafe fn clear_highlight() {
    if let Ok(mut state) = HIGHLIGHT.lock() {
        if state.hwnd != 0 {
            // SAFETY: hwnd is the overlay window created on this thread.
            unsafe {
                let _ = ShowWindow(HWND(state.hwnd as *mut c_void), SW_HIDE);
            }
        }
        state.target = 0;
        state.rect = (0, 0, 0, 0);
    }
}

unsafe fn update_highlight(point: POINT) {
    // SAFETY: point is a screen coordinate from the mouse hook.
    let target = unsafe { windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(point) };
    // SAFETY: target may be null; GetAncestor handles null by returning null.
    let root = unsafe { GetAncestor(target, GA_ROOT) };
    if root.0.is_null() {
        unsafe { clear_highlight() };
        return;
    }
    let mut pid = 0u32;
    // SAFETY: pid is valid for writes.
    unsafe { GetWindowThreadProcessId(root, Some(&mut pid)) };
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        unsafe { clear_highlight() };
        return;
    }
    let mut rect = RECT::default();
    // SAFETY: rect is valid for writes.
    if unsafe { GetWindowRect(root, &mut rect) }.is_err()
        || rect.right <= rect.left
        || rect.bottom <= rect.top
    {
        unsafe { clear_highlight() };
        return;
    }
    let geometry = (
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
    );
    let target_key = root.0 as isize;
    if let Ok(state) = HIGHLIGHT.lock() {
        if state.target == target_key && state.rect == geometry && state.hwnd != 0 {
            return;
        }
    }
    let Some(hwnd) = (unsafe { ensure_highlight_window() }) else {
        return;
    };
    let (left, top, width, height) = geometry;
    // SAFETY: region handles are created and the final region is owned by the window after SetWindowRgn.
    unsafe {
        let outer = CreateRectRgn(0, 0, width, height);
        let inner = CreateRectRgn(
            HIGHLIGHT_THICKNESS,
            HIGHLIGHT_THICKNESS,
            (width - HIGHLIGHT_THICKNESS).max(0),
            (height - HIGHLIGHT_THICKNESS).max(0),
        );
        let _ = CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF);
        let _ = DeleteObject(HGDIOBJ(inner.0));
        let _ = SetWindowRgn(hwnd, Some(outer), true);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            left,
            top,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    if let Ok(mut state) = HIGHLIGHT.lock() {
        state.target = target_key;
        state.rect = geometry;
    }
}

unsafe fn destroy_highlight() {
    let hwnd = if let Ok(mut state) = HIGHLIGHT.lock() {
        let hwnd = state.hwnd;
        state.hwnd = 0;
        state.target = 0;
        state.rect = (0, 0, 0, 0);
        hwnd
    } else {
        0
    };
    if hwnd != 0 {
        // SAFETY: hwnd is the overlay window created on this thread.
        let _ = unsafe { DestroyWindow(HWND(hwnd as *mut c_void)) };
    }
}

/// Resolves the top-level window under `point` to its process executable name.
/// `Ok(None)` means the window belongs to S-EV and the picker should stay armed.
unsafe fn resolve_point(point: POINT) -> Result<Option<String>, String> {
    // SAFETY: point is a valid screen coordinate.
    let target = unsafe { windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(point) };
    // SAFETY: target may be null; GetAncestor handles null by returning null.
    let root = unsafe { GetAncestor(target, GA_ROOT) };
    match process_name(root) {
        Some((pid, _)) if pid == unsafe { GetCurrentProcessId() } => Ok(None),
        Some((_, name)) => Ok(Some(name)),
        None => Err("Không lấy được tên tiến trình.".to_owned()),
    }
}

fn finish(outcome: PickerOutcome) -> LRESULT {
    // SAFETY: clearing/hiding the overlay window from the picker thread.
    unsafe { clear_highlight() };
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
    if message == WM_MOUSEMOVE {
        // SAFETY: HC_ACTION mouse hook lparam points to MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        unsafe { update_highlight(info.pt) };
        // SAFETY: forwarding the callback arguments unchanged.
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    if message == WM_LBUTTONUP {
        // SAFETY: hide the border first so releasing over it still selects the window underneath.
        unsafe { clear_highlight() };
        // SAFETY: HC_ACTION mouse hook lparam points to MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let point = POINT {
            x: info.pt.x,
            y: info.pt.y,
        };
        match unsafe { resolve_point(point) } {
            // Releasing on S-EV itself keeps the picker armed for the next click.
            Ok(None) => {}
            Ok(Some(name)) => return finish(PickerOutcome::Picked(name)),
            Err(message) => return finish(PickerOutcome::Failed(message)),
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
    let (ready_sender, ready_receiver) = channel();
    std::thread::spawn(move || {
        let mut message = MSG::default();
        // SAFETY: creates this thread's message queue without consuming a message.
        let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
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
                let _ = ready_sender.send(());
                return;
            }
        };
        let _ = ready_sender.send(());
        // The button may have been released while the hook was being installed; resolve it now.
        if unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } >= 0 {
            let mut point = POINT::default();
            if unsafe { GetCursorPos(&mut point) }.is_ok() {
                match unsafe { resolve_point(point) } {
                    Ok(Some(name)) => {
                        finish(PickerOutcome::Picked(name));
                    }
                    Ok(None) => {}
                    Err(message) => {
                        finish(PickerOutcome::Failed(message));
                    }
                }
            }
        }
        loop {
            // SAFETY: this thread owns its message queue.
            let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
            if result.0 <= 0 {
                break;
            }
            // SAFETY: dispatching messages keeps the low-level hook callback pumping.
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        // SAFETY: hook came from SetWindowsHookExW on this thread.
        let _ = unsafe { UnhookWindowsHookEx(hook) };
        unsafe { destroy_highlight() };
        // Ensure no waiters hang if the thread exits unexpectedly.
        if let Ok(mut slot) = RESULT.lock() {
            if let Some(sender) = slot.take() {
                let _ = sender.send(PickerOutcome::Cancelled);
            }
        }
    });
    let _ = ready_receiver.recv();
    receiver
}
