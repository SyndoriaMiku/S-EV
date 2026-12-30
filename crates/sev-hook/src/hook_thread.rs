//! Windows hook thread: installs the keyboard and mouse hooks, runs the message loop, and feeds
//! the platform-free engine. Callbacks never block: they try-lock shared state and pass input
//! through when any piece is busy or stale. Foreground lookups run on the context worker.

use std::ffi::c_void;
use std::fmt;
use std::os::windows::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sev_config::{Config, InputMethod};
use windows::Win32::Foundation::{CloseHandle, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardLayout, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput, ToUnicodeEx,
    VIRTUAL_KEY, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION,
    KBDLLHOOKSTRUCT, KillTimer, LLKHF_ALTDOWN, LLKHF_INJECTED, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_QUIT, WM_RBUTTONDOWN,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_XBUTTONDOWN,
};
use windows::core::PWSTR;

use crate::context::{Foreground, Slot, active_app, context_worker};
use crate::edit_diff::{Edit, SUGGESTION_GUARD};
use crate::input::{Engine, InputSink, KeyEvent, Origin, Step, decide_key, origin_of};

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

/// Periodic re-arm interval. Windows removes a low-level hook whose callback exceeds its
/// timeout without notifying the process; the watchdog probes/reinstalls on this interval.
pub const HOOK_REARM_INTERVAL_MS: u32 = 30_000;

/// Modifier state captured for one physical key event from async key state and flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModifierState {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub caps_lock: bool,
    pub caps_down: bool,
}

impl ModifierState {
    pub fn chord(&self) -> bool {
        self.ctrl || self.alt || self.win
    }

    /// Explicit 256-byte keyboard state for `ToUnicodeEx`, including Shift/Ctrl/Alt,
    /// CapsLock toggle/down, and therefore AltGr (Ctrl+Alt).
    pub fn keyboard_state(&self) -> [u8; 256] {
        let mut state = [0u8; 256];
        let mut down = |vks: &[VIRTUAL_KEY]| {
            for vk in vks {
                state[vk.0 as usize] |= 0x80;
            }
        };
        if self.shift {
            down(&[VK_SHIFT, VK_LSHIFT, VK_RSHIFT]);
        }
        if self.ctrl {
            down(&[VK_CONTROL, VK_LCONTROL, VK_RCONTROL]);
        }
        if self.alt {
            down(&[VK_MENU, VK_LMENU, VK_RMENU]);
        }
        if self.caps_lock {
            state[VK_CAPITAL.0 as usize] |= 0x01;
        }
        if self.caps_down {
            state[VK_CAPITAL.0 as usize] |= 0x80;
        }
        state
    }
}

fn any_down(mut is_down: impl FnMut(u16) -> bool, keys: &[u16]) -> bool {
    keys.iter().any(|&vk| is_down(vk))
}

/// Builds modifier state from an injected key-state query, CapsLock toggle/down, and
/// `LLKHF_ALTDOWN`. Pure so tests never read live keyboard state.
pub fn detect_modifiers(
    mut is_down: impl FnMut(u16) -> bool,
    caps_lock: bool,
    caps_down: bool,
    altdown: bool,
) -> ModifierState {
    let ctrl = any_down(&mut is_down, &[VK_CONTROL.0, VK_LCONTROL.0, VK_RCONTROL.0]);
    let alt_key = any_down(&mut is_down, &[VK_MENU.0, VK_LMENU.0, VK_RMENU.0]);
    let shift = any_down(&mut is_down, &[VK_SHIFT.0, VK_LSHIFT.0, VK_RSHIFT.0]);
    let win = any_down(&mut is_down, &[VK_LWIN.0, VK_RWIN.0]);
    ModifierState {
        ctrl,
        alt: alt_key || altdown,
        shift,
        win,
        caps_lock,
        caps_down,
    }
}

/// Re-installs hooks on demand and reports removal/reinstall failures. Injectable closures
/// keep the state machine testable without installing live hooks.
pub struct HookWatchdog<H: Copy> {
    keyboard: Option<H>,
    mouse: Option<H>,
    degraded: bool,
}

impl<H: Copy> HookWatchdog<H> {
    pub fn new(keyboard: H, mouse: H) -> Self {
        Self {
            keyboard: Some(keyboard),
            mouse: Some(mouse),
            degraded: false,
        }
    }

    pub fn keyboard(&self) -> Option<H> {
        self.keyboard
    }

    pub fn mouse(&self) -> Option<H> {
        self.mouse
    }

    fn rearm_one(
        slot: &mut Option<H>,
        unhook: &mut impl FnMut(H) -> bool,
        install: &mut impl FnMut() -> Result<H, u32>,
    ) -> (bool, Option<u32>) {
        let was_removed = match slot.take() {
            Some(handle) => !unhook(handle),
            None => false,
        };
        match install() {
            Ok(handle) => {
                *slot = Some(handle);
                (was_removed, None)
            }
            Err(code) => {
                *slot = None;
                (was_removed, Some(code))
            }
        }
    }

    pub fn tick(
        &mut self,
        mut unhook: impl FnMut(H) -> bool,
        mut install_keyboard: impl FnMut() -> Result<H, u32>,
        mut install_mouse: impl FnMut() -> Result<H, u32>,
    ) -> Option<String> {
        let (keyboard_removed, keyboard_error) =
            Self::rearm_one(&mut self.keyboard, &mut unhook, &mut install_keyboard);
        let (mouse_removed, mouse_error) =
            Self::rearm_one(&mut self.mouse, &mut unhook, &mut install_mouse);
        let mut failures = Vec::new();
        if let Some(code) = keyboard_error {
            failures.push(format!("keyboard error {code}"));
        }
        if let Some(code) = mouse_error {
            failures.push(format!("mouse error {code}"));
        }
        if !failures.is_empty() {
            self.degraded = true;
            return Some(format!(
                "S-EV could not re-register the low-level hook ({}); will retry.",
                failures.join(", ")
            ));
        }
        let recovered = self.degraded;
        self.degraded = false;
        if keyboard_removed || mouse_removed {
            Some("Windows removed the S-EV low-level hook; S-EV re-registered it.".to_owned())
        } else if recovered {
            Some("S-EV re-registered the low-level hook after a previous failure.".to_owned())
        } else {
            None
        }
    }
}

const KEY_BOUNCE_WINDOW: Duration = Duration::from_millis(30);

struct KeyDebounce {
    released_at: [Option<Instant>; 256],
}

impl Default for KeyDebounce {
    fn default() -> Self {
        Self {
            released_at: [None; 256],
        }
    }
}

impl KeyDebounce {
    fn note_release(&mut self, vk: u32, now: Instant) {
        if let Some(slot) = self.released_at.get_mut(vk as usize) {
            *slot = Some(now);
        }
    }

    fn is_bounce_down(&self, vk: u32, now: Instant) -> bool {
        self.released_at
            .get(vk as usize)
            .and_then(|released| *released)
            .is_some_and(|released| now.duration_since(released) < KEY_BOUNCE_WINDOW)
    }

    fn reset(&mut self) {
        self.released_at = [None; 256];
    }
}

#[derive(Default)]
struct EngineState {
    engine: Engine,
    last_window: Option<isize>,
    bounce: KeyDebounce,
}

/// Serializes controllers because low-level hooks and callback state are process-global.
static CONTROLLER_LOCK: Mutex<()> = Mutex::new(());
static CONFIG: Mutex<Option<Arc<RwLock<Config>>>> = Mutex::new(None);
static REQUESTS: Mutex<Option<mpsc::SyncSender<()>>> = Mutex::new(None);
static SLOT: LazyLock<Arc<Slot>> = LazyLock::new(|| Arc::new(Mutex::new(None)));
static ENGINE: LazyLock<Mutex<EngineState>> = LazyLock::new(|| Mutex::new(EngineState::default()));
static RESET_PENDING: AtomicBool = AtomicBool::new(false);

pub struct HookController {
    hook: Option<JoinHandle<()>>,
    worker: Option<JoinHandle<()>>,
    thread_id: u32,
    exclusive: Option<std::sync::MutexGuard<'static, ()>>,
}

impl HookController {
    pub fn start(config: Arc<RwLock<Config>>) -> Result<Self, HookError> {
        Self::start_with_notice(config, |_| {})
    }

    /// Starts the hooks and invokes `notice` for user-visible watchdog notices
    /// (Windows removed the hook or re-registration failed).
    pub fn start_with_notice<F>(config: Arc<RwLock<Config>>, notice: F) -> Result<Self, HookError>
    where
        F: Fn(String) + Send + Sync + 'static,
    {
        let exclusive = CONTROLLER_LOCK
            .lock()
            .map_err(|_| HookError::Thread("controller lock poisoned".into()))?;
        let (request_tx, request_rx) = mpsc::sync_channel(1);
        let worker_slot = Arc::clone(&SLOT);
        let worker = thread::Builder::new()
            .name("sev-context".into())
            .spawn(move || context_worker(worker_slot, request_rx, Win32Foreground::new()))
            .map_err(|err| HookError::Thread(err.to_string()))?;
        set_shared(config, request_tx);

        let notice: Arc<dyn Fn(String) + Send + Sync> = Arc::new(notice);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let hook = match thread::Builder::new()
            .name("sev-hook".into())
            .spawn(move || hook_thread(ready_tx, notice))
        {
            Ok(hook) => hook,
            Err(err) => {
                stop_worker(worker);
                return Err(HookError::Thread(err.to_string()));
            }
        };
        let thread_id = match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(id)) => id,
            Ok(Err(error)) => {
                let _ = hook.join();
                stop_worker(worker);
                return Err(error);
            }
            Err(err) => {
                let _ = hook.join();
                stop_worker(worker);
                return Err(HookError::Thread(format!(
                    "hook thread did not start: {err}"
                )));
            }
        };
        Ok(Self {
            hook: Some(hook),
            worker: Some(worker),
            thread_id,
            exclusive: Some(exclusive),
        })
    }

    /// Posts WM_QUIT to the hook thread, joins it, then stops the context worker.
    pub fn stop(&mut self) {
        if let Some(hook) = self.hook.take() {
            // SAFETY: thread_id is the message-loop thread created by `start`.
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            let _ = hook.join();
        }
        if let Some(worker) = self.worker.take() {
            stop_worker(worker);
        }
        self.exclusive.take();
    }
}

impl Drop for HookController {
    fn drop(&mut self) {
        self.stop();
    }
}

fn set_shared(config: Arc<RwLock<Config>>, requests: mpsc::SyncSender<()>) {
    if let Ok(mut slot) = CONFIG.lock() {
        *slot = Some(config);
    }
    if let Ok(mut slot) = REQUESTS.lock() {
        *slot = Some(requests);
    }
}

/// Dropping the only request sender ends the worker's receive loop.
fn stop_worker(worker: JoinHandle<()>) {
    if let Ok(mut slot) = REQUESTS.lock() {
        *slot = None;
    }
    if let Ok(mut slot) = CONFIG.lock() {
        *slot = None;
    }
    let _ = worker.join();
}

fn hook_thread(
    ready: mpsc::SyncSender<Result<u32, HookError>>,
    notice: Arc<dyn Fn(String) + Send + Sync>,
) {
    // SAFETY: returns the calling thread's id; no preconditions.
    let thread_id = unsafe { GetCurrentThreadId() };
    // SAFETY: a null module name returns the executable's module handle.
    let module = unsafe { GetModuleHandleW(None) }.ok().map(|h| h.into());
    // SAFETY: callbacks are process-lifetime functions, uninstalled below before this thread exits.
    let keyboard =
        match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_callback), module, 0) } {
            Ok(hook) => hook,
            Err(error) => {
                let _ = ready.send(Err(HookError::Win32(error.code().0 as u32)));
                return;
            }
        };
    // SAFETY: as above.
    let mouse = match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_callback), module, 0) } {
        Ok(hook) => hook,
        Err(error) => {
            // SAFETY: `keyboard` was returned by SetWindowsHookExW on this thread.
            let _ = unsafe { UnhookWindowsHookEx(keyboard) };
            let _ = ready.send(Err(HookError::Win32(error.code().0 as u32)));
            return;
        }
    };
    let mut watchdog = HookWatchdog::new(keyboard, mouse);
    // Force the message queue into existence before reporting ready, otherwise a WM_QUIT posted
    // right after `start` returns would be dropped and `stop` would block forever.
    let mut message = MSG::default();
    // SAFETY: `message` is valid for writes; PM_NOREMOVE leaves the queue unchanged.
    let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
    if ready.send(Ok(thread_id)).is_ok() {
        // SAFETY: null hwnd posts WM_TIMER to this thread's queue; timer id 0 allocates one.
        let timer_id = unsafe { SetTimer(None, 0, HOOK_REARM_INTERVAL_MS, None) };
        loop {
            // SAFETY: `message` is valid; this thread owns its message queue.
            let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
            if result.0 <= 0 {
                break;
            }
            if message.message == WM_TIMER && timer_id != 0 {
                if let Some(notice_text) = watchdog.tick(
                    // SAFETY: handle came from SetWindowsHookExW on this thread; failure
                    // means Windows already removed it or the handle is no longer valid.
                    |handle| unsafe { UnhookWindowsHookEx(handle) }.is_ok(),
                    // SAFETY: installs the low-level keyboard callback on this message-loop thread.
                    || {
                        unsafe {
                            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_callback), module, 0)
                        }
                        .map_err(|error| error.code().0 as u32)
                    },
                    // SAFETY: installs the low-level mouse callback on this message-loop thread.
                    || {
                        unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_callback), module, 0) }
                            .map_err(|error| error.code().0 as u32)
                    },
                ) {
                    notice(notice_text);
                }
            }
        }
        if timer_id != 0 {
            // SAFETY: timer_id was returned by SetTimer on this thread.
            let _ = unsafe { KillTimer(None, timer_id) };
        }
    }
    // SAFETY: handles came from SetWindowsHookExW on this thread (or the watchdog).
    if let Some(handle) = watchdog.mouse() {
        unsafe {
            let _ = UnhookWindowsHookEx(handle);
        }
    }
    if let Some(handle) = watchdog.keyboard() {
        unsafe {
            let _ = UnhookWindowsHookEx(handle);
        }
    }
    if let Ok(mut state) = ENGINE.lock() {
        state.engine.reset();
        state.last_window = None;
        state.bounce.reset();
    }
}

/// Catches any panic so it never unwinds across the FFI boundary. On panic the key passes through.
unsafe extern "system" fn keyboard_callback(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let swallow = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: Windows passes the callback arguments of a low-level keyboard hook.
        unsafe { keyboard_swallows(code, wparam, lparam) }
    }))
    .unwrap_or(false);
    if swallow {
        LRESULT(1)
    } else {
        // SAFETY: forwarding the arguments Windows gave this callback.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }
}

/// Returns true when S-EV delivered the edit and the physical key must be swallowed.
///
/// # Safety
/// `lparam` must point to a `KBDLLHOOKSTRUCT` when `code` is `HC_ACTION`.
unsafe fn keyboard_swallows(code: i32, wparam: WPARAM, lparam: LPARAM) -> bool {
    if code != HC_ACTION as i32 || lparam.0 == 0 {
        return false;
    }
    let key_up = match wparam.0 as u32 {
        WM_KEYDOWN | WM_SYSKEYDOWN => false,
        WM_KEYUP | WM_SYSKEYUP => true,
        _ => return false,
    };
    // SAFETY: checked non-null above; Windows guarantees the layout for HC_ACTION.
    let hook = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let origin = origin_of(hook.flags.0 & LLKHF_INJECTED.0 != 0, hook.dwExtraInfo);
    if origin == Origin::Sev {
        return false;
    }
    // SAFETY: reads the foreground window handle; no side effects.
    let window = unsafe { GetForegroundWindow() }.0 as isize;
    // Never wait on the engine: if another path holds it, pass the key through and invalidate the
    // word. The first callback to reacquire the lock resets before processing any later key.
    let Some(step) = with_state(
        &ENGINE,
        &RESET_PENDING,
        |state| {
            state.engine.reset();
            state.last_window = None;
            state.bounce.reset();
        },
        |state| {
            let foreground_changed = state.last_window != Some(window);
            state.last_window = Some(window);
            if foreground_changed {
                state.bounce.reset();
            }
            let now = Instant::now();
            if origin == Origin::Physical {
                if key_up {
                    state.bounce.note_release(hook.vkCode, now);
                } else if state.bounce.is_bounce_down(hook.vkCode, now) {
                    return Step::Swallow;
                }
            }

            let modifier_state = detect_modifiers(
                // SAFETY: reads the async key state table; no side effects.
                |vk| unsafe { GetAsyncKeyState(vk as i32) } < 0,
                // SAFETY: low bit of VK_CAPITAL is the toggle state; high bit is key-down.
                unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0,
                // SAFETY: reads the async key state table; no side effects.
                unsafe { GetAsyncKeyState(VK_CAPITAL.0 as i32) } < 0,
                hook.flags.0 & LLKHF_ALTDOWN.0 != 0,
            );
            let modifier_held = modifier_state.chord();
            let active_settings = active_settings_now(window);
            let active = active_settings.is_some();
            let (method, z_clears_tone, fix_suggestions) =
                active_settings.unwrap_or((InputMethod::Telex, true, false));
            let (translated, reliable) = if key_up || modifier_held || !active {
                (None, true)
            } else {
                translate(hook.vkCode, hook.scanCode, window, &modifier_state)
            };
            let event = KeyEvent {
                vk: hook.vkCode,
                key_up,
                origin,
                translated: if reliable { translated } else { None },
                chord: modifier_held,
                foreground_changed,
                active: active && reliable,
                method,
                z_clears_tone,
                fix_suggestions,
            };
            decide_key(&mut state.engine, &mut SendInputSink, &event)
        },
    ) else {
        return false;
    };
    step == Step::Swallow
}

/// Snapshot-based activity/method check that never waits. Busy shared state counts as inactive.
fn active_settings_now(window: isize) -> Option<(InputMethod, bool, bool)> {
    let requests = REQUESTS.try_lock().ok()?;
    let requests = requests.as_ref()?;
    let config = CONFIG.try_lock().ok()?;
    let config = config.as_ref()?;
    let (basename, chromium) = active_app(&SLOT, requests, config, window, Instant::now())?;
    let config = config.try_read().ok()?;
    Some((
        config.input_method,
        config.z_clears_tone,
        uses_suggestion_guard(&basename, chromium),
    ))
}

/// Browser and Excel edit controls can own an inline suggestion selection that a plain Backspace
/// deletes instead of S-EV's character; the guard edit absorbs that selection first. Chromium
/// browsers are detected by loaded modules, with basename fallbacks for known apps.
pub fn uses_suggestion_guard(basename: &str, chromium: bool) -> bool {
    chromium
        || matches!(
            basename,
            "chrome.exe"
                | "msedge.exe"
                | "microsoftedge.exe"
                | "brave.exe"
                | "firefox.exe"
                | "opera.exe"
                | "vivaldi.exe"
                | "chromium.exe"
                | "sogouexplorer.exe"
                | "excel.exe"
        )
}

fn is_chromium_module(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "chrome.dll" | "chrome_elf.dll" | "msedge.dll" | "msedge_elf.dll"
    )
}

fn process_loads_chromium_modules(process_id: u32) -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
        TH32CS_SNAPMODULE32,
    };

    // SAFETY: creates a toolhelp snapshot for the process; the handle is closed below.
    let Ok(snapshot) =
        (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, process_id) })
    else {
        return false;
    };
    let mut entry = MODULEENTRY32W {
        dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = false;
    // SAFETY: `snapshot` is a valid snapshot handle and `entry` has the required size.
    let mut more = unsafe { Module32FirstW(snapshot, &mut entry) }.is_ok();
    while more {
        let len = entry
            .szModule
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szModule.len());
        if is_chromium_module(&String::from_utf16_lossy(&entry.szModule[..len])) {
            found = true;
            break;
        }
        // SAFETY: `snapshot` and `entry` remain valid for the next module entry.
        more = unsafe { Module32NextW(snapshot, &mut entry) }.is_ok();
    }
    // SAFETY: `snapshot` came from CreateToolhelp32Snapshot above and is closed once.
    let _ = unsafe { CloseHandle(snapshot) };
    found
}

unsafe extern "system" fn mouse_callback(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let clicked = matches!(
        wparam.0 as u32,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
    );
    if code == HC_ACTION as i32 && clicked {
        let _ = with_state(
            &ENGINE,
            &RESET_PENDING,
            |state| {
                state.engine.reset();
                state.last_window = None;
                state.bounce.reset();
            },
            |state| {
                state.engine.reset();
                state.last_window = None;
                state.bounce.reset();
            },
        );
    }
    // SAFETY: forwarding the arguments Windows gave this callback.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Reads the real foreground window's process. Runs only on the context worker.
struct Win32Foreground {
    chromium_cache: Option<(isize, u32, bool)>,
}

impl Win32Foreground {
    fn new() -> Self {
        Self {
            chromium_cache: None,
        }
    }
}

impl Foreground for Win32Foreground {
    fn window(&mut self) -> isize {
        // SAFETY: reads the foreground window handle; no side effects.
        unsafe { GetForegroundWindow() }.0 as isize
    }

    fn basename(&mut self, window: isize) -> Option<String> {
        let hwnd = HWND(window as *mut c_void);
        let mut process_id = 0u32;
        // SAFETY: `process_id` is valid for writes; an invalid window yields process id 0.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) };
        if process_id == 0 {
            return None;
        }
        // SAFETY: opens a limited query handle that is closed below.
        let process =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }.ok()?;
        let mut path = vec![0u16; 32768];
        let mut length = path.len() as u32;
        // SAFETY: `path` holds `length` writable UTF-16 units.
        let result = unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut length,
            )
        };
        // SAFETY: `process` came from OpenProcess above and is closed exactly once.
        let _ = unsafe { CloseHandle(process) };
        result.ok()?;
        Some(process_basename(&String::from_utf16_lossy(
            &path[..length as usize],
        )))
    }

    fn chromium(&mut self, window: isize) -> bool {
        let hwnd = HWND(window as *mut c_void);
        let mut process_id = 0u32;
        // SAFETY: `process_id` is valid for writes; an invalid window yields process id 0.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) };
        if process_id == 0 {
            return false;
        }
        if let Some((cached_window, cached_pid, value)) = self.chromium_cache {
            if cached_window == window && cached_pid == process_id {
                return value;
            }
        }
        let value = process_loads_chromium_modules(process_id);
        self.chromium_cache = Some((window, process_id, value));
        value
    }
}

/// Keyboard event for one layout character: `(char, reliable)`. Unreliable means another IME or an
/// unsupported layout is active, so the caller must pass through and reset.
fn translate(vk: u32, scan: u32, window: isize, modifiers: &ModifierState) -> (Option<char>, bool) {
    let hwnd = HWND(window as *mut c_void);
    // SAFETY: an invalid window yields thread id 0, and the layout call tolerates that.
    let thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
    // SAFETY: reads the keyboard layout of `thread`; no side effects.
    let layout = unsafe { GetKeyboardLayout(thread) };
    let lang_id = layout.0 as usize as u16;
    // Do not gate this on ImmIsIME: on at least one Windows 11 machine it returns TRUE for the
    // standard US layout (0x04090409), which rejected every key. The primary-language whitelist
    // excludes other-language layouts and IMEs.
    if !is_supported_layout(lang_id) {
        return (None, false);
    }
    let state = modifiers.keyboard_state();
    let mut units = [0u16; 8];
    // SAFETY: `units` is writable and `state` holds 256 bytes, as ToUnicodeEx requires.
    let count = unsafe { ToUnicodeEx(vk, scan, &state, &mut units, 0, Some(layout)) };
    if count != 1 {
        return (None, count >= 0);
    }
    char::decode_utf16(units[..count as usize].iter().copied())
        .next()
        .and_then(Result::ok)
        .map(|c| (Some(c), true))
        .unwrap_or((None, false))
}

/// Accepts English and Vietnamese keyboard layout primary languages. Other layouts pass.
pub fn is_supported_layout(lang_id: u16) -> bool {
    matches!(lang_id & 0x03ff, 0x0009 | 0x002A)
}

/// Runs `f` on the locked state without waiting. A callback that cannot take the lock raises
/// `pending`; the next callback that does take it resets the state before deciding.
fn with_state<S, T>(
    lock: &Mutex<S>,
    pending: &AtomicBool,
    reset: impl FnOnce(&mut S),
    f: impl FnOnce(&mut S) -> T,
) -> Option<T> {
    let Ok(mut state) = lock.try_lock() else {
        pending.store(true, Ordering::Release);
        return None;
    };
    if pending.swap(false, Ordering::AcqRel) {
        reset(&mut state);
    }
    Some(f(&mut state))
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
    let mut inputs = Vec::with_capacity(edit.event_count());
    if edit.guard {
        inputs.push(key_input(
            VIRTUAL_KEY(0),
            SUGGESTION_GUARD,
            KEYEVENTF_UNICODE,
        ));
        inputs.push(key_input(
            VIRTUAL_KEY(0),
            SUGGESTION_GUARD,
            KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
        ));
    }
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
                dwExtraInfo: crate::input::SEV_EXTRA_INFO,
            },
        },
    }
}

/// `SendInput` adapter. Returns how many events Windows accepted, in order.
struct SendInputSink;

impl InputSink for SendInputSink {
    fn send(&mut self, edit: &Edit) -> usize {
        let inputs = edit_inputs(edit);
        if inputs.is_empty() {
            return 0;
        }
        // SAFETY: `inputs` is a valid slice of INPUT structures of the given size.
        let accepted = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        accepted as usize
    }
}

/// Validates that `exe` is `S-EV.exe` and prepares the `runas` request. Pure: launches nothing.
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

/// Launches `exe` with `runas` and reports the Win32 outcome. This function is called only
/// explicitly from a user choice, and it never auto-elevates.
///
/// `Ok` means ShellExecuteExW accepted the request. It does not show that another elevated tray
/// is absent. Duplicate prevention belongs to Task 6's tray single-instance guard, so callers
/// must not treat this result as proof of it.
pub fn relaunch_elevated(exe: &Path) -> Result<(), crate::ElevationError> {
    use crate::ElevationError;
    use windows::Win32::UI::Shell::{SHELLEXECUTEINFOW, ShellExecuteExW};
    let request = elevation_request(exe)?;
    let file: Vec<u16> = request
        .exe
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let verb: Vec<u16> = request.verb.encode_utf16().chain(Some(0)).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        lpVerb: windows::core::PCWSTR(verb.as_ptr()),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        nShow: 1,
        ..Default::default()
    };
    // SAFETY: both strings outlive this call; `info` is a fully initialized SHELLEXECUTEINFOW.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|_| {
        // SAFETY: reads the calling thread's last error code.
        ElevationError::from_win32(unsafe { GetLastError() }.0)
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use std::cell::Cell;
    use std::time::{Duration, Instant};

    use super::{
        HookWatchdog, KEY_BOUNCE_WINDOW, KeyDebounce, ModifierState, detect_modifiers, edit_inputs,
        is_chromium_module, is_supported_layout, process_basename, process_loads_chromium_modules,
        uses_suggestion_guard, with_state,
    };
    use crate::edit_diff::edit_diff;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_CAPITAL, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_MENU, VK_RCONTROL, VK_RMENU,
        VK_RSHIFT, VK_RWIN, VK_SHIFT,
    };

    #[test]
    fn modifier_chord_uses_injected_async_key_state_and_alt_flag() {
        let down = |pressed: &[u16], vk: u16| pressed.contains(&vk);
        let ctrl = detect_modifiers(|vk| down(&[VK_LCONTROL.0], vk), false, false, false);
        assert!(ctrl.ctrl && ctrl.chord());
        let win = detect_modifiers(|vk| down(&[VK_RWIN.0], vk), false, false, false);
        assert!(win.win && win.chord());
        let alt_flag = detect_modifiers(|_| false, false, false, true);
        assert!(alt_flag.alt && alt_flag.chord());
        let alt_key = detect_modifiers(|vk| down(&[VK_RMENU.0], vk), false, false, false);
        assert!(alt_key.alt && alt_key.chord());
        let shift = detect_modifiers(|vk| down(&[VK_LSHIFT.0], vk), false, false, false);
        assert!(shift.shift);
        assert!(!shift.chord(), "Shift alone is not a shortcut chord");
        let none = detect_modifiers(|_| false, false, false, false);
        assert!(!none.ctrl && !none.alt && !none.win && !none.shift && !none.chord());
    }

    #[test]
    fn bounce_down_after_recent_release_is_ignored() {
        let start = Instant::now();
        let mut bounce = KeyDebounce::default();
        assert!(
            !bounce.is_bounce_down(0x08, start),
            "the first press has no prior release"
        );
        bounce.note_release(0x08, start);
        assert!(
            bounce.is_bounce_down(0x08, start + Duration::from_millis(4)),
            "a re-press within the bounce window must be dropped"
        );
        assert!(
            bounce.is_bounce_down(0x08, start + KEY_BOUNCE_WINDOW - Duration::from_millis(1)),
            "the boundary stays inside the debounce window"
        );
        assert!(
            !bounce.is_bounce_down(0x08, start + KEY_BOUNCE_WINDOW),
            "a deliberate re-press after the window must pass"
        );
        assert!(
            !bounce.is_bounce_down(0x41, start + Duration::from_millis(4)),
            "debounce is per key"
        );
        bounce.reset();
        assert!(
            !bounce.is_bounce_down(0x08, start + Duration::from_millis(4)),
            "reset clears stale bounce history"
        );
    }

    #[test]
    fn keyboard_state_buffer_sets_shift_ctrl_alt_caps_and_altgr_bits() {
        let state = ModifierState {
            ctrl: true,
            alt: true,
            shift: true,
            win: false,
            caps_lock: true,
            caps_down: false,
        }
        .keyboard_state();
        for vk in [VK_SHIFT, VK_LSHIFT, VK_RSHIFT] {
            assert_eq!(state[vk.0 as usize], 0x80, "shift bit for {vk:?}");
        }
        for vk in [VK_CONTROL, VK_LCONTROL, VK_RCONTROL] {
            assert_eq!(state[vk.0 as usize], 0x80, "ctrl bit for {vk:?}");
        }
        for vk in [VK_MENU, VK_LMENU, VK_RMENU] {
            assert_eq!(state[vk.0 as usize], 0x80, "alt/AltGr bit for {vk:?}");
        }
        assert_eq!(state[VK_CAPITAL.0 as usize], 0x01, "caps toggle bit");
        assert_eq!(state[0], 0);
        let caps_down = ModifierState {
            caps_lock: true,
            caps_down: true,
            ..Default::default()
        }
        .keyboard_state();
        assert_eq!(caps_down[VK_CAPITAL.0 as usize], 0x81);
    }

    fn next_handle(cell: &Cell<u32>) -> impl FnMut() -> Result<u32, u32> + '_ {
        move || {
            cell.set(cell.get() + 1);
            Ok(cell.get())
        }
    }

    #[test]
    fn watchdog_rearms_active_hooks_without_notice() {
        let mut watchdog = HookWatchdog::new(10u32, 20u32);
        let keyboard = Cell::new(100u32);
        let mouse = Cell::new(200u32);
        let notice = watchdog.tick(|_| true, next_handle(&keyboard), next_handle(&mouse));
        assert_eq!(notice, None);
        assert_eq!(watchdog.keyboard(), Some(101));
        assert_eq!(watchdog.mouse(), Some(201));
    }

    #[test]
    fn watchdog_reports_when_windows_removed_a_hook_and_re_registers_it() {
        let mut watchdog = HookWatchdog::new(10u32, 20u32);
        let keyboard = Cell::new(100u32);
        let mouse = Cell::new(200u32);
        let notice = watchdog
            .tick(
                |handle| handle != 10,
                next_handle(&keyboard),
                next_handle(&mouse),
            )
            .expect("removed hook must be reported");
        assert!(notice.contains("removed"));
        assert!(notice.contains("re-registered"));
        assert_eq!(watchdog.keyboard(), Some(101));
        assert_eq!(watchdog.mouse(), Some(201));
    }

    #[test]
    fn watchdog_reports_reinstall_failure_and_recovery() {
        let mut watchdog = HookWatchdog::new(10u32, 20u32);
        let notice = watchdog
            .tick(|_| true, || Err(5), || Ok(21))
            .expect("reinstall failure must be reported");
        assert!(notice.contains("could not re-register"));
        assert!(notice.contains('5'));
        assert_eq!(watchdog.keyboard(), None);
        assert_eq!(watchdog.mouse(), Some(21));

        let notice = watchdog
            .tick(|_| true, || Ok(11), || Ok(31))
            .expect("recovery from failure must be reported");
        assert!(notice.contains("previous failure"));
        assert_eq!(watchdog.keyboard(), Some(11));
        assert_eq!(watchdog.mouse(), Some(31));
        assert_eq!(watchdog.tick(|_| true, || Ok(12), || Ok(32)), None);
    }

    #[derive(Default)]
    struct Word {
        text: String,
    }

    #[test]
    fn busy_state_is_skipped_and_marks_a_pending_reset() {
        let lock = Mutex::new(Word {
            text: "abc".to_owned(),
        });
        let pending = AtomicBool::new(false);
        let _held = lock.lock().unwrap();
        let ran = with_state(&lock, &pending, |w| w.text.clear(), |w| w.text.len());
        assert_eq!(ran, None);
        assert!(pending.load(Ordering::Acquire));
    }

    #[test]
    fn first_free_access_after_busy_resets_before_the_callback_runs() {
        let lock = Mutex::new(Word {
            text: "abc".to_owned(),
        });
        let pending = AtomicBool::new(true);
        let seen = with_state(&lock, &pending, |w| w.text.clear(), |w| w.text.len());
        assert_eq!(seen, Some(0), "the stale word is forgotten first");
        assert!(!pending.load(Ordering::Acquire));
    }

    #[test]
    fn free_access_without_pending_does_not_reset() {
        let lock = Mutex::new(Word {
            text: "abc".to_owned(),
        });
        let pending = AtomicBool::new(false);
        let seen = with_state(&lock, &pending, |w| w.text.clear(), |w| w.text.len());
        assert_eq!(seen, Some(3));
    }

    #[test]
    fn edit_inputs_match_the_event_count_of_the_edit() {
        let edit = edit_diff("ab", "a𝔸");
        assert_eq!(edit_inputs(&edit).len(), edit.event_count());
        let deletion = edit_diff("tiếng", "");
        assert_eq!(edit_inputs(&deletion).len(), deletion.event_count());
        let mut guarded = edit_diff("dat", "dât");
        guarded.guard = true;
        guarded.backspaces += 1;
        assert_eq!(edit_inputs(&guarded).len(), guarded.event_count());
    }

    #[test]
    fn suggestion_guard_applies_only_to_browsers_and_excel() {
        for app in [
            "chrome.exe",
            "msedge.exe",
            "firefox.exe",
            "brave.exe",
            "sogouexplorer.exe",
            "excel.exe",
        ] {
            assert!(
                uses_suggestion_guard(app, false),
                "{app} should use the guard"
            );
        }
        for app in [
            "notepad.exe",
            "code.exe",
            "windows terminal.exe",
            "S-EV.exe",
        ] {
            assert!(
                !uses_suggestion_guard(app, false),
                "{app} should not use the guard"
            );
        }
    }

    #[test]
    fn suggestion_guard_accepts_chromium_engine_detection() {
        assert!(uses_suggestion_guard("unknown-browser.exe", true));
        assert!(!uses_suggestion_guard("unknown-browser.exe", false));
    }

    #[test]
    fn chromium_module_snapshot_works_for_a_process_without_chromium() {
        assert!(!process_loads_chromium_modules(std::process::id()));
    }

    #[test]
    fn chromium_module_detection_matches_standard_browser_modules_only() {
        for name in [
            "chrome.dll",
            "CHROME_ELF.DLL",
            "msedge.dll",
            "msedge_elf.dll",
        ] {
            assert!(is_chromium_module(name), "{name} should match");
        }
        for name in [
            "libcef.dll",
            "chrome.exe",
            "SogouExplorer.exe",
            "node.dll",
            "electron.exe",
        ] {
            assert!(!is_chromium_module(name), "{name} should not match");
        }
    }

    #[test]
    fn layout_primary_language_is_masked_from_lang_id() {
        // 0x0C09 is en-AU: primary language 0x09 with sublanguage bits set.
        assert!(is_supported_layout(0x0C09));
        assert!(!is_supported_layout(0x0C0C));
    }

    #[test]
    fn process_basename_handles_both_separators() {
        assert_eq!(process_basename(r"C:\Apps\Foo.EXE"), "foo.exe");
        assert_eq!(process_basename("/usr/bin/bar"), "bar");
    }
}
