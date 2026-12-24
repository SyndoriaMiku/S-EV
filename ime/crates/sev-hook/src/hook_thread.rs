//! Windows hook lifecycle and event handling. Callbacks only inspect in-memory state and enqueue
//! the smallest possible `SendInput` batch; they never perform file I/O.

use std::fmt;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, RwLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use sev_config::{Config, is_excluded};
use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::Ime::ImmIsIME;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, GetKeyboardState, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput, VIRTUAL_KEY,
    VK_BACK, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION,
    KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_XBUTTONDOWN,
};
use windows::core::PWSTR;

use crate::edit_diff::Edit;
use crate::input::{Engine, KeyEvent, Origin, SEV_EXTRA_INFO, Step, decide_key, origin_of};

#[derive(Debug)]
pub enum HookError {
    Win32(u32),
    Thread(String),
}

impl fmt::Display for HookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Win32(code) => write!(f, "hook setup failed (win32 error {code})"),
            Self::Thread(message) => write!(f, "hook thread failed: {message}"),
        }
    }
}

impl std::error::Error for HookError {}

/// Serializes controllers because low-level hooks and callback state are process-global.
static CONTROLLER_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static RUNTIME: OnceLock<Mutex<Runtime>> = OnceLock::new();

#[derive(Default)]
struct Runtime {
    config: Option<Arc<RwLock<Config>>>,
    engine: Engine,
    foreground: Option<(isize, u32)>,
}

pub struct HookController {
    thread: Option<JoinHandle<()>>,
    thread_id: u32,
    exclusive: Option<std::sync::MutexGuard<'static, ()>>,
}

impl HookController {
    pub fn start(config: Arc<RwLock<Config>>) -> Result<Self, HookError> {
        let exclusive = CONTROLLER_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| HookError::Thread("controller lock poisoned".into()))?;
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("sev-hook".into())
            .spawn(move || hook_thread(config, ready_tx))
            .map_err(|err| HookError::Thread(err.to_string()))?;
        let thread_id = match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(id)) => id,
            Ok(Err(error)) => {
                let _ = thread.join();
                return Err(error);
            }
            Err(err) => {
                let _ = thread.join();
                return Err(HookError::Thread(format!(
                    "hook thread did not start: {err}"
                )));
            }
        };
        Ok(Self {
            thread: Some(thread),
            thread_id,
            exclusive: Some(exclusive),
        })
    }

    /// Posts WM_QUIT to the hook thread and joins it.
    pub fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            // SAFETY: thread_id is the message-loop thread created by `start`.
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            let _ = thread.join();
            clear_runtime();
        }
        self.exclusive.take();
    }
}

impl Drop for HookController {
    fn drop(&mut self) {
        self.stop();
    }
}

fn runtime() -> &'static Mutex<Runtime> {
    RUNTIME.get_or_init(|| Mutex::new(Runtime::default()))
}

fn hook_thread(config: Arc<RwLock<Config>>, ready: mpsc::SyncSender<Result<u32, HookError>>) {
    let thread_id = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    {
        let Ok(mut runtime) = runtime().lock() else {
            let _ = ready.send(Err(HookError::Thread("runtime lock poisoned".into())));
            return;
        };
        runtime.config = Some(config);
        runtime.engine.reset();
        runtime.foreground = None;
    }
    // SAFETY: a low-level hook is attached to the current process's message loop. The hook
    // callbacks are process-lifetime functions and are uninstalled before this thread exits.
    let keyboard = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard_callback),
            GetModuleHandleW(None).ok().map(|h| h.into()),
            0,
        )
    };
    let keyboard = match keyboard {
        Ok(hook) => hook,
        Err(error) => {
            clear_runtime();
            let _ = ready.send(Err(HookError::Win32(error.code().0 as u32)));
            return;
        }
    };
    let mouse = unsafe {
        SetWindowsHookExW(
            WH_MOUSE_LL,
            Some(mouse_callback),
            GetModuleHandleW(None).ok().map(|h| h.into()),
            0,
        )
    };
    let mouse = match mouse {
        Ok(hook) => hook,
        Err(error) => {
            unsafe {
                let _ = UnhookWindowsHookEx(keyboard);
            }
            clear_runtime();
            let _ = ready.send(Err(HookError::Win32(error.code().0 as u32)));
            return;
        }
    };
    // Force the message queue into existence before reporting ready, otherwise a WM_QUIT
    // posted right after `start` returns would be dropped and `stop` would block forever.
    let mut message = MSG::default();
    let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
    if ready.send(Ok(thread_id)).is_err() {
        unsafe {
            let _ = UnhookWindowsHookEx(mouse);
            let _ = UnhookWindowsHookEx(keyboard);
        }
        clear_runtime();
        return;
    }
    loop {
        // SAFETY: `message` is writable and this thread owns its message queue.
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 <= 0 {
            break;
        }
    }
    unsafe {
        let _ = UnhookWindowsHookEx(mouse);
        let _ = UnhookWindowsHookEx(keyboard);
    }
    clear_runtime();
}

fn clear_runtime() {
    if let Ok(mut runtime) = runtime().lock() {
        runtime.config = None;
        runtime.engine.reset();
        runtime.foreground = None;
    }
}

unsafe extern "system" fn keyboard_callback(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 || lparam.0 == 0 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let hook = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let event_type = wparam.0 as u32;
    if !matches!(
        event_type,
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP
    ) {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let origin = origin_of(hook.flags.0 & 0x10 != 0, hook.dwExtraInfo);
    if origin == Origin::Sev {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }

    let foreground = unsafe { GetForegroundWindow() };
    let (process_id, basename) = foreground_process(foreground);
    let changed = {
        let Ok(mut runtime) = runtime().lock() else {
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        };
        let identity = (foreground.0 as isize, process_id);
        let changed = runtime
            .foreground
            .is_some_and(|previous| previous != identity);
        runtime.foreground = Some(identity);
        changed
    };
    let config = runtime().lock().ok().and_then(|state| state.config.clone());
    let active = config
        .and_then(|config| {
            config.read().ok().map(|c| {
                c.enabled
                    && c.backend == sev_config::Backend::Hook
                    && !is_excluded(&c.excluded_apps, &basename)
            })
        })
        .unwrap_or(false);

    let key_up = matches!(event_type, WM_KEYUP | WM_SYSKEYUP);
    let modifier_held = unsafe {
        [
            VK_CONTROL,
            VK_LCONTROL,
            VK_RCONTROL,
            VK_MENU,
            VK_LMENU,
            VK_RMENU,
            VK_LWIN,
            VK_RWIN,
        ]
        .iter()
        .any(|vk| GetKeyState(vk.0 as i32) < 0)
    };
    let (translated, reliable) = if key_up || modifier_held || !active {
        (None, true)
    } else {
        translate(hook.vkCode, hook.scanCode, foreground)
    };
    let event = KeyEvent {
        vk: hook.vkCode,
        key_up,
        origin,
        translated: if reliable { translated } else { None },
        chord: modifier_held,
        foreground_changed: changed,
        active: active && reliable,
    };
    let step = runtime()
        .lock()
        .map(|mut state| decide_key(&mut state.engine, &event))
        .unwrap_or(Step::Pass);
    match step {
        Step::Pass => unsafe { CallNextHookEx(None, code, wparam, lparam) },
        Step::Replace(edit) => {
            send_edit(&edit);
            LRESULT(1)
        }
    }
}

unsafe extern "system" fn mouse_callback(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && matches!(
            wparam.0 as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        let _ = lparam.0 as *const MSLLHOOKSTRUCT;
        if let Ok(mut runtime) = runtime().lock() {
            runtime.engine.reset();
            runtime.foreground = None;
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn foreground_process(hwnd: HWND) -> (u32, String) {
    let mut process_id = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) };
    if process_id == 0 {
        return (0, String::new());
    }
    let process = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }
    {
        Ok(process) => process,
        Err(_) => return (process_id, String::new()),
    };
    let mut path = [0u16; 32768];
    let mut length = path.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )
    };
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(process);
    }
    if result.is_err() {
        return (process_id, String::new());
    }
    (
        process_id,
        process_basename(&String::from_utf16_lossy(&path[..length as usize])),
    )
}

fn translate(vk: u32, scan: u32, hwnd: HWND) -> (Option<char>, bool) {
    let thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
    let layout = unsafe { GetKeyboardLayout(thread) };
    let lang_id = layout.0 as usize as u16;
    if !is_supported_layout(lang_id) || unsafe { ImmIsIME(layout).as_bool() } {
        return (None, false);
    }
    let mut state = [0u8; 256];
    if unsafe { GetKeyboardState(&mut state) }.is_err() {
        return (None, false);
    }
    let mut units = [0u16; 8];
    let count = unsafe {
        windows::Win32::UI::Input::KeyboardAndMouse::ToUnicodeEx(
            vk,
            scan,
            &state,
            &mut units,
            0,
            Some(layout),
        )
    };
    if count != 1 {
        return (None, count >= 0);
    }
    char::decode_utf16(units[..count as usize].iter().copied())
        .next()
        .and_then(Result::ok)
        .map(|c| (Some(c), true))
        .unwrap_or((None, false))
}

/// Accepts English and Vietnamese keyboard layout primary languages. Other layouts and IMEs pass.
pub fn is_supported_layout(lang_id: u16) -> bool {
    matches!(lang_id & 0x03ff, 0x0009 | 0x002A)
}

/// Lowercase basename of a full Windows path.
pub fn process_basename(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Ordered `SendInput` batch for one edit. Each key-down and key-up carries the S-EV tag.
pub fn edit_inputs(edit: &Edit) -> Vec<INPUT> {
    let mut inputs = Vec::with_capacity((edit.backspaces as usize + edit.insert.len()) * 2);
    for _ in 0..edit.backspaces {
        inputs.push(key_input(VK_BACK, 0, KEYBD_EVENT_FLAGS(0)));
        inputs.push(key_input(VK_BACK, 0, KEYEVENTF_KEYUP));
    }
    for unit in &edit.insert {
        inputs.push(key_input(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE));
        inputs.push(key_input(
            VIRTUAL_KEY(0),
            *unit,
            KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
        ));
    }
    inputs
}

fn key_input(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: SEV_EXTRA_INFO,
            },
        },
    }
}

fn send_edit(edit: &Edit) {
    let inputs = edit_inputs(edit);
    if !inputs.is_empty() {
        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }
}

/// Builds one explicit `runas` request. Does not invoke UAC.
pub fn elevation_request(exe: &Path) -> Result<crate::ElevationRequest, crate::ElevationError> {
    use crate::{ElevationError, ElevationRequest, RUNAS_VERB, TRAY_EXE_NAME};
    if !exe
        .file_name()
        .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(TRAY_EXE_NAME))
    {
        return Err(ElevationError::NotTrayExe(exe.to_path_buf()));
    }
    Ok(ElevationRequest {
        verb: RUNAS_VERB,
        exe: exe.to_path_buf(),
    })
}

/// Launches the current `sev-tray.exe` with `runas`. This function is called only explicitly.
pub fn relaunch_elevated(exe: &Path) -> Result<(), crate::ElevationError> {
    use crate::ElevationError;
    let request = elevation_request(exe)?;
    let wide: Vec<u16> = request
        .exe
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let verb: Vec<u16> = request.verb.encode_utf16().chain(Some(0)).collect();
    let mut info = windows::Win32::UI::Shell::SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<windows::Win32::UI::Shell::SHELLEXECUTEINFOW>() as u32,
        lpVerb: windows::core::PCWSTR(verb.as_ptr()),
        lpFile: windows::core::PCWSTR(wide.as_ptr()),
        nShow: 1,
        ..Default::default()
    };
    // SAFETY: strings remain alive for the call; this is the explicit user-invoked elevation API.
    unsafe { windows::Win32::UI::Shell::ShellExecuteExW(&mut info) }
        .map_err(|_| ElevationError::from_win32(unsafe { GetLastError() }.0))
}
