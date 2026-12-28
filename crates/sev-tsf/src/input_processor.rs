//! TSF text input processor, key sink, composition sink and platform-free state.

//! Thread-affinity note: a TIP and this module's `Rc`-backed state are single-thread
//! apartment objects. COM methods reject foreign-thread calls before touching state;
//! callers must also follow COM rules and not release the server objects cross-thread.

use std::cell::Cell;
use std::fs;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use sev_config::{Backend, Config, InputMethod, is_excluded};
use sev_core::WordBuffer;
use windows::Win32::Foundation::{CloseHandle, E_FAIL, E_UNEXPECTED, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, GetKeyboardState, ToUnicodeEx, VIRTUAL_KEY, VK_BACK,
    VK_CAPITAL, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl, ITfContext, ITfContextComposition,
    ITfEditSession, ITfEditSession_Impl, ITfKeyEventSink, ITfKeyEventSink_Impl, ITfKeystrokeMgr,
    ITfTextInputProcessor, ITfTextInputProcessor_Impl, ITfTextInputProcessorEx,
    ITfTextInputProcessorEx_Impl, ITfThreadMgr, TF_ANCHOR_END, TF_ANCHOR_START,
    TF_DEFAULT_SELECTION, TF_ES_READWRITE, TF_ES_SYNC, TF_SELECTION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::{BOOL, GUID, IUnknown, IUnknownImpl, Interface, Ref, Result, implement};

use crate::com_server::{LiveGuard, module_path};

pub const MAX_WORD_CHARS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyIntent {
    Pass,
    End,
    Letter(char),
    Backspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyInput {
    pub active: bool,
    pub chord: bool,
    pub modifier_only: bool,
    pub translated: Option<char>,
    pub backspace: bool,
}

#[allow(clippy::result_unit_err)]
pub trait CompositionHost {
    fn set_text(&mut self, text: &str) -> std::result::Result<(), ()>;
    fn end(&mut self) -> std::result::Result<(), ()>;
}

/// Sealed Telex word state for the active TSF composition. Telex and word-boundary
/// behavior come from `sev-core::WordBuffer`; only the composition lifecycle is local.
#[derive(Default)]
pub struct TextService {
    buffer: WordBuffer,
    shown: String,
    typed: usize,
    active_composition: bool,
}

impl TextService {
    pub fn set_method(&mut self, method: InputMethod) {
        self.buffer.set_method(method);
    }

    pub fn set_z_clears_tone(&mut self, z_clears_tone: bool) {
        self.buffer.set_z_clears_tone(z_clears_tone);
    }

    pub fn z_clears_tone(&self) -> bool {
        self.buffer.z_clears_tone()
    }

    pub fn method(&self) -> InputMethod {
        self.buffer.method()
    }

    /// Decides whether this key changes S-EV's composition. Non-letter keys are `End`
    /// (pass through after terminating the owned composition); Shift/CapsLock are `Pass`.
    pub fn classify(&self, input: KeyInput) -> KeyIntent {
        if input.modifier_only {
            return KeyIntent::Pass;
        }
        if !input.active || input.chord {
            return KeyIntent::End;
        }
        if input.backspace {
            return if self.active_composition {
                KeyIntent::Backspace
            } else {
                KeyIntent::Pass
            };
        }
        match input.translated {
            Some(c)
                if c.is_ascii_alphabetic()
                    || (self.method() == InputMethod::Vni && matches!(c, '1'..='9')) =>
            {
                if self.typed >= MAX_WORD_CHARS || !self.buffer.accepts(c) {
                    KeyIntent::End
                } else {
                    KeyIntent::Letter(c)
                }
            }
            _ => KeyIntent::End,
        }
    }

    pub(crate) fn begin_letter(&mut self, c: char) -> Option<String> {
        if self.typed >= MAX_WORD_CHARS {
            return None;
        }
        self.typed += 1;
        let desired = self.buffer.push(c);
        self.shown = desired.clone();
        self.active_composition = true;
        Some(desired)
    }

    pub(crate) fn begin_backspace(&mut self) -> Option<String> {
        if !self.active_composition || self.typed == 0 {
            return None;
        }
        self.typed -= 1;
        let desired = self.buffer.backspace();
        if desired.is_empty() {
            self.reset();
        } else {
            self.shown = desired.clone();
        }
        Some(desired)
    }

    pub(crate) fn abort(&mut self) {
        self.reset();
    }

    /// Applies one classified key to a composition host. Never edits app-owned text; the
    /// host only changes the S-EV composition range. Returns whether the key was consumed.
    #[allow(clippy::result_unit_err)]
    pub fn apply_key(
        &mut self,
        intent: KeyIntent,
        host: &mut dyn CompositionHost,
    ) -> std::result::Result<bool, ()> {
        match intent {
            KeyIntent::Pass => Ok(false),
            KeyIntent::End => {
                self.end_word(host)?;
                Ok(false)
            }
            KeyIntent::Letter(c) => match self.begin_letter(c) {
                Some(desired) => match host.set_text(&desired) {
                    Ok(()) => Ok(true),
                    Err(()) => {
                        self.reset();
                        Err(())
                    }
                },
                None => Ok(false),
            },
            KeyIntent::Backspace => match self.begin_backspace() {
                Some(desired) if desired.is_empty() => match host.end() {
                    Ok(()) => Ok(true),
                    Err(()) => {
                        self.reset();
                        Err(())
                    }
                },
                Some(desired) => match host.set_text(&desired) {
                    Ok(()) => Ok(true),
                    Err(()) => {
                        self.reset();
                        Err(())
                    }
                },
                None => Ok(false),
            },
        }
    }

    /// Ends an owned composition at a word boundary or reset. The host finalizes the
    /// visible text; S-EV then forgets the word.
    #[allow(clippy::result_unit_err)]
    pub fn end_word(&mut self, host: &mut dyn CompositionHost) -> std::result::Result<(), ()> {
        if self.active_composition {
            let result = host.end();
            self.reset();
            result
        } else {
            self.reset();
            Ok(())
        }
    }

    /// The app or TSF terminated our composition; forget it without ending it again.
    pub fn on_terminated(&mut self) {
        self.reset();
    }

    pub fn reset(&mut self) {
        self.buffer.clear();
        self.shown.clear();
        self.typed = 0;
        self.active_composition = false;
    }

    pub fn has_composition(&self) -> bool {
        self.active_composition
    }

    pub fn shown(&self) -> &str {
        &self.shown
    }
}

/// Whether S-EV TSF should process keys in this process/app. A missing process name is
/// treated as inactive so unknown foregrounds receive keys normally.
pub fn config_allows(config: &Config, exe_name: Option<&str>) -> bool {
    config.enabled
        && config.backend == Backend::Tsf
        && exe_name.is_some_and(|name| !is_excluded(&config.excluded_apps, name))
}

pub fn process_basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_ascii_lowercase()
}

fn query_foreground_name(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    // SAFETY: `pid` is valid for writes; invalid windows yield pid 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    // SAFETY: opens a limited-query handle closed below.
    let process_count =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut path = [0u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: `path` is a stack buffer of `length` writable UTF-16 units.
    let result = unsafe {
        QueryFullProcessImageNameW(
            process_count,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(path.as_mut_ptr()),
            &mut length,
        )
    };
    // SAFETY: handle came from OpenProcess above and is closed exactly once.
    let _ = unsafe { CloseHandle(process_count) };
    result.ok()?;
    Some(process_basename(&String::from_utf16_lossy(
        &path[..length as usize],
    )))
}

fn foreground_name_cached(shared: &Rc<Shared>) -> Option<String> {
    // SAFETY: returns the current foreground window handle; no side effects.
    let hwnd = unsafe { GetForegroundWindow() };
    let key = hwnd.0 as isize;
    if let Ok(meta) = shared.meta.lock() {
        if let Some((cached_key, name)) = &meta.foreground {
            if *cached_key == key {
                return name.clone();
            }
        }
    }
    let name = if hwnd.0.is_null() {
        None
    } else {
        query_foreground_name(hwnd)
    };
    if let Ok(mut meta) = shared.meta.lock() {
        meta.foreground = Some((key, name.clone()));
    }
    name
}

fn current_thread() -> u32 {
    // SAFETY: returns the calling thread id; no preconditions.
    unsafe { GetCurrentThreadId() }
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

#[derive(Debug, Clone, Copy)]
enum Action {
    Letter(char),
    Backspace,
    End,
}

#[derive(Clone)]
struct PendingKey {
    vk: u32,
    intent: KeyIntent,
    target: Option<ITfContext>,
}

struct ConfigCache {
    path: Option<PathBuf>,
    loaded: bool,
    seen: Option<Vec<u8>>,
    config: Config,
    #[cfg(test)]
    reads: usize,
}

impl ConfigCache {
    fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            loaded: false,
            seen: None,
            config: Config::default(),
            #[cfg(test)]
            reads: 0,
        }
    }

    /// Reloads when the file bytes change, so config edits apply without reactivation.
    fn current(&mut self) -> Config {
        #[cfg(test)]
        {
            self.reads += 1;
        }
        let bytes = self.path.as_ref().and_then(|path| fs::read(path).ok());
        if self.loaded && bytes == self.seen {
            return self.config.clone();
        }
        self.loaded = true;
        self.seen = bytes;
        self.config = match &self.path {
            Some(path) => sev_config::load(path).config,
            None => Config::default(),
        };
        self.config.clone()
    }
}

#[derive(Default)]
struct Meta {
    tid: u32,
    last_context: Option<ITfContext>,
    composition: Option<ITfComposition>,
    thread_mgr: Option<ITfThreadMgr>,
    pending: Option<PendingKey>,
    foreground: Option<(isize, Option<String>)>,
}

struct Shared {
    owner_thread: u32,
    active: AtomicBool,
    service: Mutex<TextService>,
    meta: Mutex<Meta>,
    config: Mutex<ConfigCache>,
}

impl Shared {
    fn new(config_path: Option<PathBuf>) -> Self {
        Self {
            owner_thread: current_thread(),
            active: AtomicBool::new(false),
            service: Mutex::new(TextService::default()),
            meta: Mutex::new(Meta::default()),
            config: Mutex::new(ConfigCache::new(config_path)),
        }
    }
}

fn module_config_path() -> Option<PathBuf> {
    module_path()
        .ok()
        .map(|path| sev_config::config_path(Path::new(&path)))
}

fn lock_service(shared: &Shared) -> Result<MutexGuard<'_, TextService>> {
    shared.service.lock().map_err(|_| E_FAIL.into())
}

fn lock_meta(shared: &Shared) -> Result<MutexGuard<'_, Meta>> {
    shared.meta.lock().map_err(|_| E_FAIL.into())
}

fn guard_result<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(_) => Err(E_FAIL.into()),
    }
}

fn guarded_bool(f: impl FnOnce() -> Result<BOOL>) -> Result<BOOL> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(_)) | Err(_) => Ok(BOOL(0)),
    }
}

fn current_config(shared: &Rc<Shared>) -> Result<Config> {
    let mut cache = shared
        .config
        .lock()
        .map_err(|_| windows::core::Error::from(E_FAIL))?;
    Ok(cache.current())
}

fn blocked_owner(shared: &Rc<Shared>) -> bool {
    current_thread() != shared.owner_thread
}

fn key_held(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: reads the async key state table; no side effects.
    (unsafe { GetKeyState(vk.0 as i32) }) < 0
}

fn modifier_flags(vk: u32) -> (bool, bool) {
    let vk = vk as u16;
    let modifier_only = [VK_SHIFT.0, VK_LSHIFT.0, VK_RSHIFT.0, VK_CAPITAL.0].contains(&vk);
    let system_modifier = [
        VK_CONTROL.0,
        VK_LCONTROL.0,
        VK_RCONTROL.0,
        VK_MENU.0,
        VK_LMENU.0,
        VK_RMENU.0,
        VK_LWIN.0,
        VK_RWIN.0,
    ]
    .contains(&vk);
    let held = [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ]
    .into_iter()
    .any(key_held);
    (modifier_only, system_modifier || held)
}

fn keyboard_layout(
    context: Option<&ITfContext>,
) -> windows::Win32::UI::Input::KeyboardAndMouse::HKL {
    let hwnd = context
        .and_then(|ctx| {
            // SAFETY: calls the active view getter on a valid context.
            unsafe { ctx.GetActiveView().ok() }
        })
        .and_then(|view| {
            // SAFETY: view is a valid COM interface; vcview 0 requests the document view.
            unsafe { view.GetWnd().ok() }
        })
        .unwrap_or_else(|| {
            // SAFETY: returns the current foreground window handle; no side effects.
            unsafe { GetForegroundWindow() }
        });
    let thread = if hwnd.0.is_null() {
        0
    } else {
        // SAFETY: valid window handle; thread id is returned directly.
        unsafe { GetWindowThreadProcessId(hwnd, None) }
    };
    // SAFETY: reads the keyboard layout of `thread`; no side effects.
    unsafe { GetKeyboardLayout(thread) }
}

fn translate_key(vk: u32, lparam: isize, context: Option<&ITfContext>) -> Option<char> {
    let scan = ((lparam as usize >> 16) & 0xff) as u32;
    let mut state = [0u8; 256];
    // SAFETY: `state` is a valid 256-byte keyboard state buffer.
    if unsafe { GetKeyboardState(&mut state) }.is_err() {
        return None;
    }
    let layout = keyboard_layout(context);
    let mut units = [0u16; 8];
    // SAFETY: buffers are valid and sized as ToUnicodeEx requires.
    let count = unsafe { ToUnicodeEx(vk, scan, &state, &mut units, 0, Some(layout)) };
    if count != 1 {
        return None;
    }
    char::decode_utf16(units[..1].iter().copied())
        .next()
        .and_then(|result| result.ok())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActionOutcome {
    Applied,
    Passed,
    Failed,
}

fn reset_local(shared: &Rc<Shared>) {
    if let Ok(mut service) = shared.service.lock() {
        service.reset();
    }
    if let Ok(mut meta) = shared.meta.lock() {
        meta.pending = None;
    }
}

fn end_composition_in_session(shared: &Rc<Shared>, ec: u32) -> Result<()> {
    let composition = {
        let mut meta = lock_meta(shared)?;
        meta.composition.take()
    };
    let result = match composition {
        Some(composition) => {
            // SAFETY: ending our own live composition under this edit cookie.
            unsafe { composition.EndComposition(ec) }
        }
        None => Ok(()),
    };
    if let Ok(mut service) = shared.service.lock() {
        service.reset();
    }
    let mut meta = lock_meta(shared)?;
    meta.pending = None;
    meta.composition = None;
    result
}

fn fail_owned_composition(shared: &Rc<Shared>, ec: u32) {
    let composition = shared
        .meta
        .lock()
        .ok()
        .and_then(|mut meta| meta.composition.take());
    if let Some(composition) = composition {
        // SAFETY: best-effort end of an owned composition in the current write session.
        let _ = unsafe { composition.EndComposition(ec) };
    }
    if let Ok(mut service) = shared.service.lock() {
        service.reset();
    }
    if let Ok(mut meta) = shared.meta.lock() {
        meta.pending = None;
        meta.composition = None;
    }
}

fn end_owned_composition(shared: &Rc<Shared>, context: Option<&ITfContext>) -> Result<()> {
    let has_composition = lock_meta(shared)?.composition.is_some();
    if !has_composition {
        reset_local(shared);
        return Ok(());
    }
    let target = context.cloned().or_else(|| {
        shared
            .meta
            .lock()
            .ok()
            .and_then(|meta| meta.last_context.clone())
    });
    if let Some(target) = target {
        match request_action(shared, &target, Action::End) {
            Ok(_) => return Ok(()),
            Err(error) => {
                // Action::End already cleared local ownership when its edit session ran.
                // If the outer request failed before DoEditSession, end the remaining
                // composition directly as a best effort so it is not silently dropped.
                let remaining = shared
                    .meta
                    .lock()
                    .ok()
                    .and_then(|mut meta| meta.composition.take());
                if let Some(composition) = remaining {
                    // SAFETY: no valid edit cookie is available on this fallback path.
                    let _ = unsafe { composition.EndComposition(0) };
                }
                reset_local(shared);
                return Err(error);
            }
        }
    }
    let composition = lock_meta(shared)?.composition.take();
    if let Some(composition) = composition {
        // SAFETY: best effort with no context available; local ownership is still cleared.
        let _ = unsafe { composition.EndComposition(0) };
    }
    reset_local(shared);
    Ok(())
}

fn request_action(
    shared: &Rc<Shared>,
    context: &ITfContext,
    action: Action,
) -> Result<ActionOutcome> {
    let outcome = Rc::new(Cell::new(None));
    let session: ITfEditSession =
        EditSession::new_object(shared.clone(), context.clone(), action, outcome.clone()).into();
    let tid = lock_meta(shared)?.tid;
    // SAFETY: context and edit session are live; synchronous flags ensure
    // DoEditSession runs before RequestEditSession returns.
    let hr = unsafe { context.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READWRITE) }?;
    hr.ok()?;
    Ok(outcome.get().unwrap_or(ActionOutcome::Failed))
}

fn selection_matches_composition(
    context: &ITfContext,
    composition: &ITfComposition,
    ec: u32,
) -> Result<bool> {
    // SAFETY: valid live composition; read its owned range.
    let composition_range = unsafe { composition.GetRange() }?;
    // SAFETY: clone so collapsing our copy does not move the composition range.
    let expected = unsafe { composition_range.Clone() }?;
    // SAFETY: edit cookie valid in this edit session.
    unsafe { expected.Collapse(ec, TF_ANCHOR_END) }?;

    let mut selection = TF_SELECTION {
        range: ManuallyDrop::new(None),
        style: Default::default(),
    };
    let mut fetched = 0u32;
    // SAFETY: one selection slot is writable and fetched is a valid out pointer.
    unsafe {
        context.GetSelection(
            ec,
            TF_DEFAULT_SELECTION,
            std::slice::from_mut(&mut selection),
            &mut fetched as *mut u32,
        )
    }?;
    if fetched == 0 {
        return Ok(false);
    }
    // SAFETY: GetSelection returned one owned range in selection.range.
    let selection_range = unsafe { ManuallyDrop::take(&mut selection.range) }.ok_or(E_FAIL)?;
    // SAFETY: a non-collapsed selection is not a safe caret for owned composition.
    if !unsafe { selection_range.IsEmpty(ec) }?.as_bool() {
        return Ok(false);
    }
    let caret = selection_range;
    // SAFETY: collapse the selection copy at the caret for comparison.
    unsafe { caret.Collapse(ec, TF_ANCHOR_END) }?;
    // SAFETY: both ranges belong to this context and edit session.
    let same_start = unsafe { expected.IsEqualStart(ec, &caret, TF_ANCHOR_START) }?.as_bool();
    let same_end = unsafe { expected.IsEqualEnd(ec, &caret, TF_ANCHOR_END) }?.as_bool();
    Ok(same_start && same_end)
}

fn selection_still_owned(
    shared: &Rc<Shared>,
    context: &ITfContext,
    ec: u32,
    outcome: &Cell<Option<ActionOutcome>>,
) -> Result<bool> {
    let existing = lock_meta(shared)?.composition.clone();
    let Some(composition) = existing else {
        return Ok(true);
    };
    match selection_matches_composition(context, &composition, ec) {
        Ok(true) => Ok(true),
        Ok(false) => {
            let result = end_composition_in_session(shared, ec);
            outcome.set(Some(if result.is_ok() {
                ActionOutcome::Passed
            } else {
                ActionOutcome::Failed
            }));
            match result {
                Ok(()) => Ok(false),
                Err(error) => Err(error),
            }
        }
        Err(error) => {
            let _ = end_composition_in_session(shared, ec);
            outcome.set(Some(ActionOutcome::Failed));
            Err(error)
        }
    }
}

fn move_caret_to_composition_end(
    context: &ITfContext,
    composition: &ITfComposition,
    ec: u32,
) -> Result<()> {
    // Clone first: collapsing the composition's own range would move the owned range itself.
    let range = unsafe { composition.GetRange() }?;
    let caret = unsafe { range.Clone() }?;
    // SAFETY: caret is a live range copy in this context and edit session.
    unsafe { caret.Collapse(ec, TF_ANCHOR_END) }?;
    let mut selection = TF_SELECTION {
        range: ManuallyDrop::new(Some(caret)),
        style: Default::default(),
    };
    // SAFETY: one live TF_SELECTION entry is passed for this edit cookie.
    let result = unsafe { context.SetSelection(ec, std::slice::from_ref(&selection)) };
    // SAFETY: recover our owned range reference; SetSelection does not take ownership of the
    // caller's TF_SELECTION array entries.
    drop(unsafe { ManuallyDrop::take(&mut selection.range) });
    result
}

fn set_composition_text(
    shared: &Rc<Shared>,
    context: &ITfContext,
    ec: u32,
    text: &str,
) -> Result<()> {
    let existing = lock_meta(shared)?.composition.clone();
    if let Some(composition) = existing {
        // SAFETY: valid live composition; updates only S-EV's owned range.
        let range = unsafe { composition.GetRange() }?;
        // SAFETY: ec is the active write edit cookie; range belongs to this context.
        unsafe { range.SetText(ec, 0, &utf16(text)) }?;
        return move_caret_to_composition_end(context, &composition, ec);
    }

    let mut selection = TF_SELECTION {
        range: ManuallyDrop::new(None),
        style: Default::default(),
    };
    let mut fetched = 0u32;
    // SAFETY: one selection slot is writable and fetched is a valid out pointer.
    unsafe {
        context.GetSelection(
            ec,
            TF_DEFAULT_SELECTION,
            std::slice::from_mut(&mut selection),
            &mut fetched as *mut u32,
        )
    }?;
    if fetched == 0 {
        return Err(E_UNEXPECTED.into());
    }
    // SAFETY: GetSelection returned one owned range in selection.range.
    let range = unsafe { ManuallyDrop::take(&mut selection.range) }.ok_or(E_FAIL)?;
    // Typing over a non-collapsed selection replaces that selected text in this edit session.
    let empty = unsafe { range.IsEmpty(ec) }?.as_bool();
    if !empty {
        // SAFETY: range is the app selection inside this write edit session.
        unsafe { range.SetText(ec, 0, &[]) }?;
    }
    // SAFETY: collapse at the start to place the new composition at the replacement point.
    unsafe { range.Collapse(ec, TF_ANCHOR_START) }?;
    let manager: ITfContextComposition = context.cast()?;
    let sink: ITfCompositionSink = CompositionSink::new_object(shared.clone()).into();
    // SAFETY: manager and collapsed range are live; the sink stays referenced by TSF.
    let composition = unsafe { manager.StartComposition(ec, &range, &sink) }?;

    // Record ownership immediately; if storage fails, end the newly started composition.
    if let Err(error) = lock_meta(shared).map(|mut meta| {
        meta.composition = Some(composition.clone());
    }) {
        // SAFETY: ownership was not stored, so end locally under this edit cookie.
        let _ = unsafe { composition.EndComposition(ec) };
        return Err(error);
    }

    let result = (|| -> Result<()> {
        // SAFETY: newly started composition belongs to this context and edit cookie.
        let composition_range = unsafe { composition.GetRange() }?;
        // SAFETY: replacing the empty S-EV composition text only.
        unsafe { composition_range.SetText(ec, 0, &utf16(text)) }?;
        move_caret_to_composition_end(context, &composition, ec)
    })();
    if let Err(error) = result {
        // Never drop a host composition un-ended after StartComposition succeeded.
        let owned = shared
            .meta
            .lock()
            .ok()
            .and_then(|mut meta| meta.composition.take());
        let composition = owned.unwrap_or(composition);
        // SAFETY: end the composition started above under this edit cookie.
        let _ = unsafe { composition.EndComposition(ec) };
        return Err(error);
    }
    Ok(())
}

fn apply_action(
    shared: &Rc<Shared>,
    context: &ITfContext,
    action: Action,
    ec: u32,
    outcome: &Cell<Option<ActionOutcome>>,
) -> Result<()> {
    match action {
        Action::End => {
            let result = end_composition_in_session(shared, ec);
            outcome.set(Some(if result.is_ok() {
                ActionOutcome::Passed
            } else {
                ActionOutcome::Failed
            }));
            result
        }
        Action::Letter(c) => {
            if !selection_still_owned(shared, context, ec, outcome)? {
                return Ok(());
            }
            let desired = {
                let mut service = lock_service(shared)?;
                match service.begin_letter(c) {
                    Some(desired) => Some(desired),
                    None => {
                        service.abort();
                        None
                    }
                }
            };
            let Some(desired) = desired else {
                outcome.set(Some(ActionOutcome::Passed));
                return Ok(());
            };
            if let Err(error) = set_composition_text(shared, context, ec, &desired) {
                fail_owned_composition(shared, ec);
                outcome.set(Some(ActionOutcome::Failed));
                return Err(error);
            }
            outcome.set(Some(ActionOutcome::Applied));
            Ok(())
        }
        Action::Backspace => {
            if !selection_still_owned(shared, context, ec, outcome)? {
                return Ok(());
            }
            let desired = {
                let mut service = lock_service(shared)?;
                match service.begin_backspace() {
                    Some(desired) => Some(desired),
                    None => {
                        service.abort();
                        None
                    }
                }
            };
            let Some(desired) = desired else {
                outcome.set(Some(ActionOutcome::Passed));
                return Ok(());
            };
            if desired.is_empty() {
                if let Err(error) = set_composition_text(shared, context, ec, "") {
                    fail_owned_composition(shared, ec);
                    outcome.set(Some(ActionOutcome::Failed));
                    return Err(error);
                }
                let result = end_composition_in_session(shared, ec);
                outcome.set(Some(if result.is_ok() {
                    ActionOutcome::Applied
                } else {
                    ActionOutcome::Failed
                }));
                return result;
            }
            if let Err(error) = set_composition_text(shared, context, ec, &desired) {
                fail_owned_composition(shared, ec);
                outcome.set(Some(ActionOutcome::Failed));
                return Err(error);
            }
            outcome.set(Some(ActionOutcome::Applied));
            Ok(())
        }
    }
}

fn key_test_down(
    shared: &Rc<Shared>,
    pic: Ref<ITfContext>,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Result<BOOL> {
    if blocked_owner(shared) || !shared.active.load(Ordering::SeqCst) {
        return Ok(BOOL(0));
    }
    let foreground = foreground_name_cached(shared);
    key_test_down_resolved(
        shared,
        pic.as_ref(),
        wparam.0 as u32,
        lparam.0,
        foreground.as_deref(),
    )
}

fn key_test_down_resolved(
    shared: &Rc<Shared>,
    context: Option<&ITfContext>,
    vk: u32,
    lparam: isize,
    foreground: Option<&str>,
) -> Result<BOOL> {
    if blocked_owner(shared) || !shared.active.load(Ordering::SeqCst) {
        return Ok(BOOL(0));
    }
    let backspace = vk == VK_BACK.0 as u32;
    let (modifier_only, chord) = modifier_flags(vk);
    let translated = if modifier_only || chord || backspace {
        None
    } else {
        translate_key(vk, lparam, context)
    };
    key_test_phase(
        shared,
        context,
        vk,
        foreground,
        modifier_only,
        chord,
        translated,
        backspace,
    )
}

/// Pure test phase: decides and records pending work without performing any edit.
#[allow(clippy::too_many_arguments)]
fn key_test_phase(
    shared: &Rc<Shared>,
    context: Option<&ITfContext>,
    vk: u32,
    foreground: Option<&str>,
    modifier_only: bool,
    chord: bool,
    translated: Option<char>,
    backspace: bool,
) -> Result<BOOL> {
    if blocked_owner(shared) || !shared.active.load(Ordering::SeqCst) {
        return Ok(BOOL(0));
    }
    let config = current_config(shared)?;
    let active_now = config_allows(&config, foreground);
    let context = context.cloned();
    let old_context = lock_meta(shared)?.last_context.clone();
    let context_changed = match (&context, &old_context) {
        (Some(new), Some(old)) => !std::ptr::eq(Interface::as_raw(new), Interface::as_raw(old)),
        (Some(_), None) => false,
        (None, Some(_)) => true,
        (None, None) => false,
    };
    let method_changed = {
        let mut service = lock_service(shared)?;
        let method_changed = service.method() != config.input_method;
        if method_changed {
            service.set_method(config.input_method);
        }
        let z_changed = service.z_clears_tone() != config.z_clears_tone;
        if z_changed {
            service.set_z_clears_tone(config.z_clears_tone);
        }
        method_changed || z_changed
    };
    let has_composition = lock_service(shared)?.has_composition();
    if (context_changed || method_changed) && !has_composition {
        reset_local(shared);
    }
    if !active_now && !has_composition {
        reset_local(shared);
    }
    let target = if context_changed && has_composition {
        old_context.or_else(|| context.clone())
    } else {
        context.clone()
    };
    let effective_translated =
        if !active_now || ((context_changed || method_changed) && has_composition) {
            None
        } else {
            translated
        };
    let intent = if has_composition && (context_changed || method_changed || !active_now) {
        KeyIntent::End
    } else if modifier_only {
        KeyIntent::Pass
    } else {
        lock_service(shared)?.classify(KeyInput {
            active: active_now,
            chord,
            modifier_only,
            translated: effective_translated,
            backspace,
        })
    };
    let preserve_owned_context = has_composition && context_changed;
    let mut meta = lock_meta(shared)?;
    if !preserve_owned_context {
        if let Some(current) = context.as_ref() {
            meta.last_context = Some(current.clone());
        }
    }
    match intent {
        KeyIntent::Pass => {
            meta.pending = None;
            Ok(BOOL(0))
        }
        KeyIntent::End => {
            if has_composition {
                meta.pending = Some(PendingKey { vk, intent, target });
                Ok(BOOL(1))
            } else {
                meta.pending = None;
                Ok(BOOL(0))
            }
        }
        KeyIntent::Letter(_) | KeyIntent::Backspace => {
            if context.is_none() {
                meta.pending = None;
                Ok(BOOL(0))
            } else {
                meta.pending = Some(PendingKey { vk, intent, target });
                Ok(BOOL(1))
            }
        }
    }
}

fn key_down(
    shared: &Rc<Shared>,
    pic: Ref<ITfContext>,
    wparam: WPARAM,
    _lparam: LPARAM,
) -> Result<BOOL> {
    if blocked_owner(shared) || !shared.active.load(Ordering::SeqCst) {
        return Ok(BOOL(0));
    }
    key_down_with_foreground(shared, pic.as_ref(), wparam.0 as u32, None)
}

/// Key phase: performs all composition edits/termination and reports whether the key
/// was actually consumed. Boundary/reset keys end the composition and return FALSE.
fn key_down_with_foreground(
    shared: &Rc<Shared>,
    context: Option<&ITfContext>,
    vk: u32,
    _foreground: Option<&str>,
) -> Result<BOOL> {
    if blocked_owner(shared) || !shared.active.load(Ordering::SeqCst) {
        lock_meta(shared)?.pending = None;
        return Ok(BOOL(0));
    }
    let pic = context.cloned();
    let pending = {
        let mut meta = lock_meta(shared)?;
        let pending = meta.pending.take();
        if pending.is_none() {
            if let Some(context) = pic.clone() {
                meta.last_context = Some(context);
            }
        }
        pending
    };
    let Some(pending) = pending else {
        return Ok(BOOL(0));
    };
    if pending.vk != vk {
        if let Some(context) = pic.clone() {
            lock_meta(shared)?.last_context = Some(context);
        }
        return Ok(BOOL(0));
    }
    let current_context = pic.clone().or_else(|| {
        lock_meta(shared)
            .ok()
            .and_then(|meta| meta.last_context.clone())
    });
    if pending.intent == KeyIntent::End {
        let target = pending.target.or(current_context);
        let _ = end_owned_composition(shared, target.as_ref());
        if let Some(context) = pic.clone() {
            lock_meta(shared)?.last_context = Some(context);
        }
        return Ok(BOOL(0));
    }
    let target = pending.target.or(current_context);
    let Some(context) = target else {
        fail_owned_composition(shared, 0);
        return Ok(BOOL(0));
    };
    let action = match pending.intent {
        KeyIntent::Letter(c) => Action::Letter(c),
        KeyIntent::Backspace => Action::Backspace,
        _ => return Ok(BOOL(0)),
    };
    let outcome = match request_action(shared, &context, action) {
        Ok(outcome) => outcome,
        Err(_) => {
            let has_composition = lock_meta(shared)?.composition.is_some();
            if has_composition {
                let _ = end_owned_composition(shared, Some(&context));
            }
            reset_local(shared);
            ActionOutcome::Failed
        }
    };
    if let Some(context) = pic.clone() {
        lock_meta(shared)?.last_context = Some(context);
    }
    Ok(BOOL(match outcome {
        ActionOutcome::Applied => 1,
        _ => 0,
    }))
}

fn key_set_focus(shared: &Rc<Shared>, _foreground: BOOL) -> Result<()> {
    if blocked_owner(shared) {
        return Err(E_UNEXPECTED.into());
    }
    if !shared.active.load(Ordering::SeqCst) {
        return Ok(());
    }
    let context = lock_meta(shared)?.last_context.clone();
    end_owned_composition(shared, context.as_ref())?;
    Ok(())
}

fn composition_terminated(shared: &Rc<Shared>) -> Result<()> {
    if blocked_owner(shared) {
        return Err(E_UNEXPECTED.into());
    }
    lock_service(shared)?.on_terminated();
    let mut meta = lock_meta(shared)?;
    meta.pending = None;
    meta.composition = None;
    Ok(())
}

fn activate_with(
    shared: &Rc<Shared>,
    ptim: Option<&ITfThreadMgr>,
    tid: u32,
    sink: Option<ITfKeyEventSink>,
) -> Result<()> {
    if blocked_owner(shared) {
        return Err(E_UNEXPECTED.into());
    }
    if shared.active.load(Ordering::SeqCst) {
        return Ok(());
    }
    let _ = current_config(shared)?;
    let mut thread_mgr = None;
    if let (Some(tim), Some(sink)) = (ptim, sink) {
        let key_event_mgr: ITfKeystrokeMgr = tim.cast()?;
        // SAFETY: the thread manager is live and the sink stays alive through the advise call
        // (TSF holds its own reference after AdviseKeyEventSink succeeds).
        unsafe { key_event_mgr.AdviseKeyEventSink(tid, &sink, true) }?;
        thread_mgr = Some(tim.clone());
    }
    {
        let mut meta = lock_meta(shared)?;
        meta.tid = tid;
        meta.last_context = None;
        meta.composition = None;
        meta.pending = None;
        meta.foreground = None;
        meta.thread_mgr = thread_mgr;
    }
    lock_service(shared)?.reset();
    shared.active.store(true, Ordering::SeqCst);
    Ok(())
}

fn deactivate(shared: &Rc<Shared>) -> Result<()> {
    if blocked_owner(shared) {
        return Err(E_UNEXPECTED.into());
    }
    shared.active.store(false, Ordering::SeqCst);
    let (thread_mgr, tid) = {
        let mut meta = lock_meta(shared)?;
        (meta.thread_mgr.take(), meta.tid)
    };
    if let Some(tim) = thread_mgr {
        if let Ok(key_event_mgr) = tim.cast::<ITfKeystrokeMgr>() {
            // SAFETY: tid was used to advise this sink on the same thread manager.
            let _ = unsafe { key_event_mgr.UnadviseKeyEventSink(tid) };
        }
    }
    let context = lock_meta(shared)?.last_context.clone();
    let _ = end_owned_composition(shared, context.as_ref());
    let mut meta = lock_meta(shared)?;
    meta.last_context = None;
    meta.pending = None;
    meta.foreground = None;
    Ok(())
}

#[implement(ITfTextInputProcessor, ITfTextInputProcessorEx, ITfKeyEventSink)]
pub(crate) struct Tip {
    shared: Rc<Shared>,
    _live: LiveGuard,
}

impl Tip {
    fn new_object(shared: Rc<Shared>) -> Self {
        Self {
            shared,
            _live: LiveGuard::new(),
        }
    }
}

impl Drop for Tip {
    fn drop(&mut self) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if self.shared.active.load(Ordering::SeqCst) {
                let _ = deactivate(&self.shared);
            }
        }));
    }
}

impl ITfTextInputProcessor_Impl for Tip_Impl {
    fn Activate(&self, ptim: Ref<ITfThreadMgr>, tid: u32) -> Result<()> {
        let sink: ITfKeyEventSink = self.to_interface();
        guard_result(|| activate_with(&self.shared, ptim.as_ref(), tid, Some(sink)))
    }
    fn Deactivate(&self) -> Result<()> {
        guard_result(|| deactivate(&self.shared))
    }
}

impl ITfTextInputProcessorEx_Impl for Tip_Impl {
    fn ActivateEx(&self, ptim: Ref<ITfThreadMgr>, tid: u32, _dwflags: u32) -> Result<()> {
        let sink: ITfKeyEventSink = self.to_interface();
        guard_result(|| activate_with(&self.shared, ptim.as_ref(), tid, Some(sink)))
    }
}

impl ITfKeyEventSink_Impl for Tip_Impl {
    fn OnSetFocus(&self, fforeground: BOOL) -> Result<()> {
        guard_result(|| key_set_focus(&self.shared, fforeground))
    }
    fn OnTestKeyDown(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        guarded_bool(|| key_test_down(&self.shared, pic, wparam, lparam))
    }
    fn OnTestKeyUp(&self, _pic: Ref<ITfContext>, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        guarded_bool(|| Ok(BOOL(0)))
    }
    fn OnKeyDown(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        guarded_bool(|| key_down(&self.shared, pic, wparam, lparam))
    }
    fn OnKeyUp(&self, _pic: Ref<ITfContext>, _wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        guarded_bool(|| Ok(BOOL(0)))
    }
    fn OnPreservedKey(&self, _pic: Ref<ITfContext>, _rguid: *const GUID) -> Result<BOOL> {
        guarded_bool(|| Ok(BOOL(0)))
    }
}

#[implement(ITfCompositionSink)]
struct CompositionSink {
    shared: Rc<Shared>,
    _live: LiveGuard,
}

impl CompositionSink {
    fn new_object(shared: Rc<Shared>) -> Self {
        Self {
            shared,
            _live: LiveGuard::new(),
        }
    }
}

impl ITfCompositionSink_Impl for CompositionSink_Impl {
    fn OnCompositionTerminated(
        &self,
        _ecwrite: u32,
        _pcomposition: Ref<ITfComposition>,
    ) -> Result<()> {
        guard_result(|| composition_terminated(&self.shared))
    }
}

#[implement(ITfEditSession)]
struct EditSession {
    shared: Rc<Shared>,
    context: ITfContext,
    action: Action,
    outcome: Rc<Cell<Option<ActionOutcome>>>,
    _live: LiveGuard,
}

impl EditSession {
    fn new_object(
        shared: Rc<Shared>,
        context: ITfContext,
        action: Action,
        outcome: Rc<Cell<Option<ActionOutcome>>>,
    ) -> Self {
        Self {
            shared,
            context,
            action,
            outcome,
            _live: LiveGuard::new(),
        }
    }
}

impl ITfEditSession_Impl for EditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        let result = guard_result(|| {
            if blocked_owner(&self.shared) {
                return Err(E_UNEXPECTED.into());
            }
            apply_action(&self.shared, &self.context, self.action, ec, &self.outcome)
        });
        if result.is_err() && self.outcome.get().is_none() {
            self.outcome.set(Some(ActionOutcome::Failed));
        }
        result
    }
}

pub(crate) fn create_tip() -> IUnknown {
    let shared = Rc::new(Shared::new(module_config_path()));
    let tip: IUnknown = Tip::new_object(shared).into();
    tip
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER, S_OK};
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::UI::TextServices::{
        IEnumITfCompositionView, IEnumTfContextViews, IEnumTfProperties, ITfComposition_Impl,
        ITfCompositionView, ITfContext_Impl, ITfContextComposition_Impl, ITfContextView,
        ITfDocumentMgr, ITfProperty, ITfRange, ITfRange_Impl, ITfRangeBackup, ITfReadOnlyProperty,
        TF_CONTEXT_EDIT_CONTEXT_FLAGS, TF_HALTCOND, TS_STATUS, TfAnchor, TfGravity, TfShiftDir,
    };
    use windows::core::{BOOL, HRESULT, PCWSTR};

    #[derive(Clone, Copy, Default)]
    struct RangeData {
        start: usize,
        end: usize,
    }

    #[derive(Default)]
    struct FakeContextData {
        text: String,
        selection_start: usize,
        selection_end: usize,
        composition_active: bool,
        composition_range: Rc<RefCell<RangeData>>,
        start_calls: usize,
        end_calls: usize,
        end_attempts: usize,
        set_calls: usize,
        selection_calls: usize,
        selection_set_calls: usize,
        request_calls: usize,
        fail_start: bool,
        fail_get_range: bool,
        fail_set_text: bool,
        fail_end: bool,
        fail_selection: bool,
        fail_request: bool,
    }

    thread_local! {
        static RANGE_REGISTRY: RefCell<HashMap<usize, Rc<RefCell<RangeData>>>> =
            RefCell::new(HashMap::new());
    }

    fn raw_range(range: &ITfRange) -> usize {
        Interface::as_raw(range) as usize
    }

    fn make_range(context: Rc<RefCell<FakeContextData>>, data: Rc<RefCell<RangeData>>) -> ITfRange {
        let range: ITfRange = FakeRange {
            context,
            data: data.clone(),
        }
        .into();
        let raw = raw_range(&range);
        RANGE_REGISTRY.with(|registry| {
            registry.borrow_mut().insert(raw, data);
        });
        range
    }

    fn lookup_range(range: &ITfRange) -> Option<Rc<RefCell<RangeData>>> {
        let raw = raw_range(range);
        RANGE_REGISTRY.with(|registry| registry.borrow().get(&raw).cloned())
    }

    #[implement(ITfRange)]
    struct FakeRange {
        context: Rc<RefCell<FakeContextData>>,
        data: Rc<RefCell<RangeData>>,
    }

    impl ITfRange_Impl for FakeRange_Impl {
        fn GetText(
            &self,
            _ec: u32,
            _dwflags: u32,
            _pchtext: windows::core::PWSTR,
            _cchmax: u32,
            _pcch: *mut u32,
        ) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn SetText(&self, _ec: u32, _dwflags: u32, pchtext: &PCWSTR, cch: i32) -> Result<()> {
            let mut data = self.data.borrow_mut();
            let mut context = self.context.borrow_mut();
            context.set_calls += 1;
            if context.fail_set_text {
                return Err(E_FAIL.into());
            }
            let text = if pchtext.is_null() || cch <= 0 {
                String::new()
            } else {
                // SAFETY: the caller supplies cch UTF-16 units at pchtext.
                let units = unsafe { std::slice::from_raw_parts(pchtext.as_ptr(), cch as usize) };
                String::from_utf16_lossy(units)
            };
            let mut chars: Vec<char> = context.text.chars().collect();
            let start = data.start.min(chars.len());
            let end = data.end.max(start).min(chars.len());
            let new_chars: Vec<char> = text.chars().collect();
            chars.splice(start..end, new_chars.iter().copied());
            context.text = chars.into_iter().collect();
            data.start = start;
            data.end = start + new_chars.len();
            // Deliberately does NOT move the context selection: production code must set
            // the caret explicitly after composition edits.
            Ok(())
        }

        fn GetFormattedText(&self, _ec: u32) -> Result<IDataObject> {
            Err(E_NOTIMPL.into())
        }

        fn GetEmbedded(
            &self,
            _ec: u32,
            _rguidservice: *const GUID,
            _riid: *const GUID,
        ) -> Result<IUnknown> {
            Err(E_NOTIMPL.into())
        }

        fn InsertEmbedded(
            &self,
            _ec: u32,
            _dwflags: u32,
            _pdataobject: Ref<IDataObject>,
        ) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn ShiftStart(
            &self,
            _ec: u32,
            _cchreq: i32,
            _pcch: *mut i32,
            _phalt: *const TF_HALTCOND,
        ) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn ShiftEnd(
            &self,
            _ec: u32,
            _cchreq: i32,
            _pcch: *mut i32,
            _phalt: *const TF_HALTCOND,
        ) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn ShiftStartToRange(
            &self,
            _ec: u32,
            _prange: Ref<ITfRange>,
            _apos: TfAnchor,
        ) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn ShiftEndToRange(&self, _ec: u32, _prange: Ref<ITfRange>, _apos: TfAnchor) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn ShiftStartRegion(&self, _ec: u32, _dir: TfShiftDir) -> Result<BOOL> {
            Err(E_NOTIMPL.into())
        }

        fn ShiftEndRegion(&self, _ec: u32, _dir: TfShiftDir) -> Result<BOOL> {
            Err(E_NOTIMPL.into())
        }

        fn IsEmpty(&self, _ec: u32) -> Result<BOOL> {
            let data = self.data.borrow();
            Ok(BOOL((data.start >= data.end) as i32))
        }

        fn Collapse(&self, _ec: u32, apos: TfAnchor) -> Result<()> {
            let mut data = self.data.borrow_mut();
            let position = if apos == TF_ANCHOR_END {
                data.end
            } else {
                data.start
            };
            data.start = position;
            data.end = position;
            Ok(())
        }

        fn IsEqualStart(&self, _ec: u32, pwith: Ref<ITfRange>, _apos: TfAnchor) -> Result<BOOL> {
            let Some(other) = pwith.as_ref().and_then(lookup_range) else {
                return Ok(BOOL(0));
            };
            let mine = *self.data.borrow();
            let theirs = *other.borrow();
            Ok(BOOL(
                (mine.start == theirs.start && mine.end == theirs.end) as i32,
            ))
        }

        fn IsEqualEnd(&self, _ec: u32, pwith: Ref<ITfRange>, _apos: TfAnchor) -> Result<BOOL> {
            let Some(other) = pwith.as_ref().and_then(lookup_range) else {
                return Ok(BOOL(0));
            };
            let mine = *self.data.borrow();
            let theirs = *other.borrow();
            Ok(BOOL(
                (mine.start == theirs.start && mine.end == theirs.end) as i32,
            ))
        }

        fn CompareStart(&self, _ec: u32, _pwith: Ref<ITfRange>, _apos: TfAnchor) -> Result<i32> {
            Err(E_NOTIMPL.into())
        }

        fn CompareEnd(&self, _ec: u32, _pwith: Ref<ITfRange>, _apos: TfAnchor) -> Result<i32> {
            Err(E_NOTIMPL.into())
        }

        fn AdjustForInsert(&self, _ec: u32, _cchinsert: u32) -> Result<BOOL> {
            Err(E_NOTIMPL.into())
        }

        fn GetGravity(&self, _pgstart: *mut TfGravity, _pgend: *mut TfGravity) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn SetGravity(&self, _ec: u32, _gstart: TfGravity, _gend: TfGravity) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn Clone(&self) -> Result<ITfRange> {
            let copy = *self.data.borrow();
            Ok(make_range(
                self.context.clone(),
                Rc::new(RefCell::new(copy)),
            ))
        }

        fn GetContext(&self) -> Result<ITfContext> {
            Err(E_NOTIMPL.into())
        }
    }

    #[implement(ITfComposition)]
    struct FakeComposition {
        context: Rc<RefCell<FakeContextData>>,
    }

    impl ITfComposition_Impl for FakeComposition_Impl {
        fn GetRange(&self) -> Result<ITfRange> {
            let context = self.context.borrow();
            if context.fail_get_range {
                return Err(E_FAIL.into());
            }
            if !context.composition_active {
                return Err(E_FAIL.into());
            }
            let data = context.composition_range.clone();
            drop(context);
            Ok(make_range(self.context.clone(), data))
        }

        fn ShiftStart(&self, _ecwrite: u32, _pnewstart: Ref<ITfRange>) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn ShiftEnd(&self, _ecwrite: u32, _pnewend: Ref<ITfRange>) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn EndComposition(&self, _ecwrite: u32) -> Result<()> {
            let mut context = self.context.borrow_mut();
            context.end_attempts += 1;
            if context.fail_end {
                return Err(E_FAIL.into());
            }
            context.composition_active = false;
            context.end_calls += 1;
            Ok(())
        }
    }

    #[implement(ITfContext, ITfContextComposition)]
    struct FakeContext {
        state: Rc<RefCell<FakeContextData>>,
    }

    impl ITfContext_Impl for FakeContext_Impl {
        fn RequestEditSession(
            &self,
            _tid: u32,
            pes: Ref<ITfEditSession>,
            _dwflags: TF_CONTEXT_EDIT_CONTEXT_FLAGS,
        ) -> Result<HRESULT> {
            {
                let mut state = self.state.borrow_mut();
                state.request_calls += 1;
                if state.fail_request {
                    return Err(E_FAIL.into());
                }
            }
            let Some(session) = pes.as_ref() else {
                return Ok(E_POINTER);
            };
            // SAFETY: session is a live interface supplied by the caller.
            match unsafe { session.DoEditSession(700) } {
                Ok(()) => Ok(S_OK),
                Err(error) => Ok(error.code()),
            }
        }

        fn InWriteSession(&self, _tid: u32) -> Result<BOOL> {
            Ok(BOOL(0))
        }

        fn GetSelection(
            &self,
            _ec: u32,
            _ulindex: u32,
            _ulcount: u32,
            pselection: *mut TF_SELECTION,
            pcfetched: *mut u32,
        ) -> Result<()> {
            let (start, end) = {
                let mut state = self.state.borrow_mut();
                state.selection_calls += 1;
                if state.fail_selection {
                    return Err(E_FAIL.into());
                }
                (state.selection_start, state.selection_end)
            };
            if pselection.is_null() || pcfetched.is_null() {
                return Err(E_POINTER.into());
            }
            let range = make_range(
                self.state.clone(),
                Rc::new(RefCell::new(RangeData { start, end })),
            );
            // SAFETY: caller provided writable selection/fetched pointers.
            unsafe {
                (*pselection).range = ManuallyDrop::new(Some(range));
                (*pselection).style = Default::default();
                *pcfetched = 1;
            }
            Ok(())
        }

        fn SetSelection(
            &self,
            _ec: u32,
            _ulcount: u32,
            _pselection: *const TF_SELECTION,
        ) -> Result<()> {
            let range = {
                if _ulcount == 0 || _pselection.is_null() {
                    return Err(E_POINTER.into());
                }
                // SAFETY: caller passes `_ulcount` valid TF_SELECTION entries.
                let selection = unsafe { &*_pselection };
                // SAFETY: ManuallyDrop<Option<ITfRange>> is live for this call.
                let range = (*selection.range).as_ref().ok_or(E_POINTER)?;
                lookup_range(range).ok_or(E_FAIL)?
            };
            let data = range.borrow();
            let mut state = self.state.borrow_mut();
            state.selection_set_calls += 1;
            state.selection_start = data.start;
            state.selection_end = data.end;
            Ok(())
        }

        fn GetStart(&self, _ec: u32) -> Result<ITfRange> {
            Err(E_NOTIMPL.into())
        }

        fn GetEnd(&self, _ec: u32) -> Result<ITfRange> {
            Err(E_NOTIMPL.into())
        }

        fn GetActiveView(&self) -> Result<ITfContextView> {
            Err(E_NOTIMPL.into())
        }

        fn EnumViews(&self) -> Result<IEnumTfContextViews> {
            Err(E_NOTIMPL.into())
        }

        fn GetStatus(&self) -> Result<TS_STATUS> {
            Err(E_NOTIMPL.into())
        }

        fn GetProperty(&self, _guidprop: *const GUID) -> Result<ITfProperty> {
            Err(E_NOTIMPL.into())
        }

        fn GetAppProperty(&self, _guidprop: *const GUID) -> Result<ITfReadOnlyProperty> {
            Err(E_NOTIMPL.into())
        }

        fn TrackProperties(
            &self,
            _prgprop: *const *const GUID,
            _cprop: u32,
            _prgappprop: *const *const GUID,
            _cappprop: u32,
        ) -> Result<ITfReadOnlyProperty> {
            Err(E_NOTIMPL.into())
        }

        fn EnumProperties(&self) -> Result<IEnumTfProperties> {
            Err(E_NOTIMPL.into())
        }

        fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> {
            Err(E_NOTIMPL.into())
        }

        fn CreateRangeBackup(&self, _ec: u32, _prange: Ref<ITfRange>) -> Result<ITfRangeBackup> {
            Err(E_NOTIMPL.into())
        }
    }

    impl ITfContextComposition_Impl for FakeContext_Impl {
        fn StartComposition(
            &self,
            _ecwrite: u32,
            _pcompositionrange: Ref<ITfRange>,
            _psink: Ref<ITfCompositionSink>,
        ) -> Result<ITfComposition> {
            let mut context = self.state.borrow_mut();
            context.start_calls += 1;
            if context.fail_start {
                return Err(E_FAIL.into());
            }
            if context.composition_active {
                return Err(E_FAIL.into());
            }
            let (start, end) = _pcompositionrange
                .as_ref()
                .and_then(lookup_range)
                .map(|data| {
                    let data = data.borrow();
                    (data.start, data.end)
                })
                .unwrap_or((context.selection_end, context.selection_end));
            let range = Rc::new(RefCell::new(RangeData { start, end }));
            context.composition_range = range;
            context.composition_active = true;
            drop(context);
            let composition: ITfComposition = FakeComposition {
                context: self.state.clone(),
            }
            .into();
            Ok(composition)
        }

        fn EnumCompositions(&self) -> Result<IEnumITfCompositionView> {
            Err(E_NOTIMPL.into())
        }

        fn FindComposition(
            &self,
            _ecread: u32,
            _ptestrange: Ref<ITfRange>,
        ) -> Result<IEnumITfCompositionView> {
            Err(E_NOTIMPL.into())
        }

        fn TakeOwnership(
            &self,
            _ecwrite: u32,
            _pcomposition: Ref<ITfCompositionView>,
            _psink: Ref<ITfCompositionSink>,
        ) -> Result<ITfComposition> {
            Err(E_NOTIMPL.into())
        }
    }

    fn new_context() -> (Rc<RefCell<FakeContextData>>, ITfContext) {
        let state = Rc::new(RefCell::new(FakeContextData::default()));
        let context: ITfContext = FakeContext {
            state: state.clone(),
        }
        .into();
        (state, context)
    }

    fn temp_config(config: &Config) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("sev-tsf-keyflow-{}-{}", std::process::id(), id));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sev.json");
        sev_config::save(&path, config).unwrap();
        path
    }

    fn tsf_config() -> Config {
        Config {
            backend: Backend::Tsf,
            ..Default::default()
        }
    }

    fn activated_shared(config_path: Option<PathBuf>) -> Rc<Shared> {
        let shared = Rc::new(Shared::new(config_path));
        activate_with(&shared, None, 9, None).unwrap();
        shared
    }

    fn press(
        shared: &Rc<Shared>,
        context: &ITfContext,
        vk: u32,
        translated: Option<char>,
        backspace: bool,
        foreground: &str,
    ) -> (BOOL, BOOL) {
        let test = key_test_phase(
            shared,
            Some(context),
            vk,
            Some(foreground),
            false,
            false,
            translated,
            backspace,
        )
        .unwrap();
        let down = if test.as_bool() {
            key_down_with_foreground(shared, Some(context), vk, Some(foreground)).unwrap()
        } else {
            BOOL(0)
        };
        (test, down)
    }

    fn type_char(shared: &Rc<Shared>, context: &ITfContext, c: char, foreground: &str) -> BOOL {
        let vk = (c.to_ascii_uppercase() as u32) | 0x40;
        let (test, down) = press(shared, context, vk, Some(c), false, foreground);
        assert!(test.as_bool(), "letter should be offered to OnKeyDown");
        down
    }

    fn press_backspace(
        shared: &Rc<Shared>,
        context: &ITfContext,
        foreground: &str,
    ) -> (BOOL, BOOL) {
        press(shared, context, VK_BACK.0 as u32, None, true, foreground)
    }

    #[test]
    fn panic_guards_return_error_or_false_without_unwinding() {
        let result: Result<()> = guard_result(|| panic!("test panic"));
        assert_eq!(result.unwrap_err().code(), E_FAIL);

        let result = guarded_bool(|| panic!("test panic"));
        assert_eq!(result.unwrap(), BOOL(0));
    }

    #[test]
    fn blocked_owner_detects_other_threads() {
        let mut shared = Shared::new(None);
        shared.owner_thread = current_thread().wrapping_add(1);
        let shared = Rc::new(shared);
        assert!(blocked_owner(&shared));
    }

    #[test]
    fn first_letter_replaces_non_collapsed_selection_and_keeps_typing() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        state.borrow_mut().text = "xx".into();
        state.borrow_mut().selection_start = 0;
        state.borrow_mut().selection_end = 2;
        for c in "hoaf".chars() {
            assert!(
                type_char(&shared, &context, c, "notepad.exe").as_bool(),
                "key {c:?} must be consumed"
            );
        }
        assert_eq!(state.borrow().text, "hòa");
        assert_eq!(state.borrow().selection_start, 3);
        assert_eq!(state.borrow().selection_end, 3);
        assert!(state.borrow().composition_active);
        assert!(
            state.borrow().selection_set_calls >= 4,
            "each edit sets the caret to the composition end"
        );
        assert_eq!(lock_service(&shared).unwrap().shown(), "hòa");
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn z_clear_tone_can_be_disabled_from_config() {
        let config = Config {
            z_clears_tone: false,
            ..tsf_config()
        };
        let config_path = temp_config(&config);
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        for c in "as".chars() {
            assert!(type_char(&shared, &context, c, "notepad.exe").as_bool());
        }
        assert!(type_char(&shared, &context, 'z', "notepad.exe").as_bool());
        assert_eq!(state.borrow().text, "áz");
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn first_letter_over_partial_selection_keeps_caret_and_second_key_edits() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        state.borrow_mut().text = "xyz".into();
        state.borrow_mut().selection_start = 1;
        state.borrow_mut().selection_end = 3;
        assert!(type_char(&shared, &context, 'a', "notepad.exe").as_bool());
        assert_eq!(state.borrow().text, "xa");
        assert_eq!(state.borrow().selection_start, 2);
        assert_eq!(state.borrow().selection_end, 2);
        assert_eq!(state.borrow().composition_range.borrow().start, 1);
        assert_eq!(state.borrow().composition_range.borrow().end, 2);

        assert!(type_char(&shared, &context, 'a', "notepad.exe").as_bool());
        assert_eq!(state.borrow().text, "xâ");
        assert_eq!(state.borrow().selection_start, 2);
        assert_eq!(state.borrow().selection_end, 2);
        assert_eq!(state.borrow().composition_range.borrow().start, 1);
        assert_eq!(state.borrow().composition_range.borrow().end, 2);
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn key_event_reads_config_once_across_test_and_key_phases() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        let before = shared.config.lock().unwrap().reads;
        assert!(type_char(&shared, &context, 'h', "notepad.exe").as_bool());
        assert_eq!(state.borrow().text, "h");
        assert_eq!(
            shared.config.lock().unwrap().reads,
            before + 1,
            "OnTestKeyDown and OnKeyDown for one key event must share one config read"
        );

        sev_config::save(
            &config_path,
            &Config {
                backend: Backend::Tsf,
                ..tsf_config()
            },
        )
        .unwrap();
        let before = shared.config.lock().unwrap().reads;
        assert!(type_char(&shared, &context, 'o', "notepad.exe").as_bool());
        assert_eq!(shared.config.lock().unwrap().reads, before + 1);
        assert_eq!(state.borrow().text, "ho");
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn key_flow_handles_vni_digits_and_switching_method_ends_composition() {
        let config_path = temp_config(&Config {
            backend: Backend::Tsf,
            input_method: InputMethod::Vni,
            ..Default::default()
        });
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        let fg = "notepad.exe";

        assert!(type_char(&shared, &context, 'a', fg).as_bool());
        assert!(type_char(&shared, &context, '1', fg).as_bool());
        assert_eq!(state.borrow().text, "á");
        assert!(state.borrow().composition_active);
        assert!(type_char(&shared, &context, 'b', fg).as_bool());
        assert_eq!(state.borrow().text, "a1b");
        assert!(state.borrow().composition_active);

        sev_config::save(
            &config_path,
            &Config {
                backend: Backend::Tsf,
                input_method: InputMethod::Telex,
                ..Default::default()
            },
        )
        .unwrap();
        let (test, down) = press(&shared, &context, 0x58, Some('x'), false, fg);
        assert!(test.as_bool(), "active composition needs OnKeyDown to end");
        assert!(
            !down.as_bool(),
            "method switch ends composition and passes the key"
        );
        assert_eq!(state.borrow().text, "a1b");
        assert!(!state.borrow().composition_active);
        assert_eq!(state.borrow().end_calls, 1);
        assert!(!lock_service(&shared).unwrap().has_composition());
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn key_flow_reloads_config_without_reactivation() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        let fg = "notepad.exe";

        assert!(type_char(&shared, &context, 'a', fg).as_bool());
        assert_eq!(state.borrow().text, "a");
        assert!(state.borrow().composition_active);
        assert_eq!(state.borrow().end_calls, 0);

        // Switch backend to Hook: next key ends owned composition and passes through.
        let hook = Config {
            backend: Backend::Hook,
            ..Default::default()
        };
        sev_config::save(&config_path, &hook).unwrap();
        let (test, down) = press(&shared, &context, 0x42, Some('b'), false, fg);
        assert!(test.as_bool(), "active composition needs OnKeyDown to end");
        assert!(!down.as_bool(), "key passes through after backend switch");
        assert_eq!(state.borrow().text, "a");
        assert_eq!(state.borrow().end_calls, 1);
        assert!(!state.borrow().composition_active);
        assert!(!lock_service(&shared).unwrap().has_composition());

        // Switch back to Tsf: processing resumes without reactivation.
        sev_config::save(&config_path, &tsf_config()).unwrap();
        assert!(type_char(&shared, &context, 'c', fg).as_bool());
        assert_eq!(state.borrow().text, "ac");
        assert!(state.borrow().composition_active);
        assert_eq!(lock_service(&shared).unwrap().shown(), "c");

        // Disable in config: ends composition and passes through.
        sev_config::save(
            &config_path,
            &Config {
                enabled: false,
                backend: Backend::Tsf,
                ..Default::default()
            },
        )
        .unwrap();
        let (test, down) = press(&shared, &context, 0x44, Some('d'), false, fg);
        assert!(test.as_bool());
        assert!(!down.as_bool());
        assert_eq!(state.borrow().text, "ac");
        assert_eq!(state.borrow().end_calls, 2);
        assert!(!lock_service(&shared).unwrap().has_composition());

        // Exclusion change applies without reactivation.
        sev_config::save(
            &config_path,
            &Config {
                enabled: true,
                backend: Backend::Tsf,
                excluded_apps: vec!["notepad.exe".into()],
                toggle_hotkey: None,
                toggle_method_hotkey: None,
                input_method: InputMethod::Telex,
                start_with_windows: false,
                z_clears_tone: true,
            },
        )
        .unwrap();
        let (test, down) = press(&shared, &context, 0x45, Some('e'), false, fg);
        assert!(!test.as_bool());
        assert!(!down.as_bool());
        assert!(!state.borrow().composition_active);
        assert_eq!(state.borrow().text, "ac");

        // Non-excluded foreground still works with the reloaded config.
        assert!(type_char(&shared, &context, 'f', "code.exe").as_bool());
        assert_eq!(state.borrow().text, "acf");
        assert!(state.borrow().composition_active);
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn key_flow_ends_composition_when_selection_moves_outside() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        {
            let mut state = state.borrow_mut();
            state.text = "xyz".into();
            state.selection_start = 3;
            state.selection_end = 3;
        }
        assert!(type_char(&shared, &context, 'a', "notepad.exe").as_bool());
        assert_eq!(state.borrow().text, "xyza");
        assert!(state.borrow().composition_active);

        // Caret moved outside the owned composition (before it).
        state.borrow_mut().selection_start = 1;
        state.borrow_mut().selection_end = 1;
        let (test, down) = press(&shared, &context, 0x42, Some('b'), false, "notepad.exe");
        assert!(test.as_bool());
        assert!(!down.as_bool(), "stale composition key must pass through");
        assert_eq!(state.borrow().text, "xyza");
        assert_eq!(state.borrow().end_calls, 1);
        assert!(!state.borrow().composition_active);
        assert!(!lock_service(&shared).unwrap().has_composition());

        // Subsequent key at a valid caret starts a fresh composition.
        state.borrow_mut().selection_start = 4;
        state.borrow_mut().selection_end = 4;
        assert!(type_char(&shared, &context, 'c', "notepad.exe").as_bool());
        assert_eq!(state.borrow().text, "xyzac");
        assert!(state.borrow().composition_active);
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn key_flow_backspace_after_selection_move_does_not_delete() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        assert!(type_char(&shared, &context, 'a', "notepad.exe").as_bool());
        state.borrow_mut().selection_start = 0;
        state.borrow_mut().selection_end = 0;
        let (test, down) = press_backspace(&shared, &context, "notepad.exe");
        assert!(test.as_bool());
        assert!(!down.as_bool());
        assert_eq!(state.borrow().text, "a");
        assert_eq!(state.borrow().end_calls, 1);
        assert!(!state.borrow().composition_active);
        assert!(!lock_service(&shared).unwrap().has_composition());
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn key_flow_edits_through_context_and_backspace_fires_once() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        for c in "tieengs".chars() {
            assert!(type_char(&shared, &context, c, "notepad.exe").as_bool());
        }
        assert_eq!(state.borrow().text, "tiếng");
        assert_eq!(state.borrow().set_calls, 7);
        assert!(state.borrow().composition_active);

        let before = state.borrow().set_calls;
        let (test, down) = press_backspace(&shared, &context, "notepad.exe");
        assert!(test.as_bool());
        assert!(down.as_bool());
        assert_eq!(state.borrow().set_calls, before + 1);
        assert_eq!(state.borrow().text, sev_core::transform("tieeng"));

        while state.borrow().composition_active {
            let (test, down) = press_backspace(&shared, &context, "notepad.exe");
            assert!(test.as_bool());
            assert!(down.as_bool());
        }
        assert_eq!(state.borrow().end_calls, 1);
        assert_eq!(state.borrow().text, "");
        let before = state.borrow().set_calls;
        let (test, down) = press_backspace(&shared, &context, "notepad.exe");
        assert!(!test.as_bool());
        assert!(!down.as_bool());
        assert_eq!(state.borrow().set_calls, before);
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn key_flow_boundary_is_side_effect_free_until_key_down() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        for c in "hoaf".chars() {
            assert!(type_char(&shared, &context, c, "notepad.exe").as_bool());
        }
        assert_eq!(state.borrow().text, "hòa");
        let before_sets = state.borrow().set_calls;

        let test = key_test_phase(
            &shared,
            Some(&context),
            0x20,
            Some("notepad.exe"),
            false,
            false,
            Some(' '),
            false,
        )
        .unwrap();
        assert!(test.as_bool());
        assert!(state.borrow().composition_active);
        assert_eq!(state.borrow().end_calls, 0);
        assert_eq!(state.borrow().set_calls, before_sets);

        let down =
            key_down_with_foreground(&shared, Some(&context), 0x20, Some("notepad.exe")).unwrap();
        assert!(!down.as_bool(), "boundary key passes through after ending");
        assert!(!state.borrow().composition_active);
        assert_eq!(state.borrow().end_calls, 1);
        assert_eq!(state.borrow().text, "hòa");
        assert!(!lock_service(&shared).unwrap().has_composition());

        assert!(type_char(&shared, &context, 'a', "notepad.exe").as_bool());
        assert_eq!(lock_service(&shared).unwrap().shown(), "a");
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn composition_failures_end_owned_composition_and_reset_state() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();

        state.borrow_mut().fail_get_range = true;
        let (test, down) = press(&shared, &context, 0x41, Some('a'), false, "notepad.exe");
        assert!(test.as_bool());
        assert!(!down.as_bool());
        assert_eq!(state.borrow().start_calls, 1);
        assert_eq!(state.borrow().end_attempts, 1);
        assert!(!state.borrow().composition_active);
        assert!(!lock_service(&shared).unwrap().has_composition());

        state.borrow_mut().fail_get_range = false;
        state.borrow_mut().fail_set_text = true;
        let (test, down) = press(&shared, &context, 0x42, Some('b'), false, "notepad.exe");
        assert!(test.as_bool());
        assert!(!down.as_bool());
        assert_eq!(state.borrow().start_calls, 2);
        assert_eq!(state.borrow().end_attempts, 2);
        assert!(!state.borrow().composition_active);
        assert!(!lock_service(&shared).unwrap().has_composition());
        assert_eq!(state.borrow().text, "");

        state.borrow_mut().fail_set_text = false;
        assert!(type_char(&shared, &context, 'c', "notepad.exe").as_bool());
        assert_eq!(state.borrow().text, "c");
        assert!(state.borrow().composition_active);

        state.borrow_mut().fail_set_text = true;
        let (test, down) = press(&shared, &context, 0x44, Some('d'), false, "notepad.exe");
        assert!(test.as_bool());
        assert!(!down.as_bool());
        assert_eq!(state.borrow().end_attempts, 3);
        assert!(!state.borrow().composition_active);
        assert!(!lock_service(&shared).unwrap().has_composition());
        assert_eq!(state.borrow().text, "c");

        state.borrow_mut().fail_set_text = false;
        state.borrow_mut().fail_start = true;
        let (test, down) = press(&shared, &context, 0x45, Some('e'), false, "notepad.exe");
        assert!(test.as_bool());
        assert!(!down.as_bool());
        assert!(!state.borrow().composition_active);
        assert!(!lock_service(&shared).unwrap().has_composition());
        assert_eq!(state.borrow().text, "c");

        state.borrow_mut().fail_start = false;
        assert!(type_char(&shared, &context, 'f', "notepad.exe").as_bool());
        assert!(state.borrow().composition_active);
        state.borrow_mut().fail_request = true;
        let (test, down) = press(&shared, &context, 0x47, Some('g'), false, "notepad.exe");
        assert!(test.as_bool());
        assert!(!down.as_bool());
        assert!(!lock_service(&shared).unwrap().has_composition());
        assert_eq!(state.borrow().text, "cf");
        assert_eq!(state.borrow().end_attempts, 4);
        assert!(!state.borrow().composition_active);
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn end_failure_still_attempts_end_and_clears_local_state() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        assert!(type_char(&shared, &context, 'a', "notepad.exe").as_bool());
        state.borrow_mut().fail_end = true;
        let (test, down) = press(&shared, &context, 0x20, Some(' '), false, "notepad.exe");
        assert!(test.as_bool());
        assert!(!down.as_bool());
        assert_eq!(state.borrow().end_attempts, 1);
        assert_eq!(state.borrow().end_calls, 0);
        assert!(!lock_service(&shared).unwrap().has_composition());
        assert!(lock_meta(&shared).unwrap().composition.is_none());
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }
    #[test]
    fn modifier_only_ends_composition_when_backend_changes() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        assert!(type_char(&shared, &context, 'a', "notepad.exe").as_bool());
        assert!(state.borrow().composition_active);

        sev_config::save(&config_path, &Config::default()).unwrap(); // Backend::Hook
        let vk = VK_SHIFT.0 as u32;
        let test = key_test_phase(
            &shared,
            Some(&context),
            vk,
            Some("notepad.exe"),
            true,
            false,
            None,
            false,
        )
        .unwrap();
        assert!(test.as_bool());
        let down =
            key_down_with_foreground(&shared, Some(&context), vk, Some("notepad.exe")).unwrap();
        assert!(!down.as_bool());
        assert_eq!(state.borrow().end_calls, 1);
        assert!(!state.borrow().composition_active);
        assert!(!lock_service(&shared).unwrap().has_composition());
        assert_eq!(state.borrow().text, "a");
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn modifier_only_does_not_discard_context_change_end() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (first_state, first_context) = new_context();
        let (second_state, second_context) = new_context();
        assert!(type_char(&shared, &first_context, 'a', "notepad.exe").as_bool());
        assert!(first_state.borrow().composition_active);

        let vk = VK_SHIFT.0 as u32;
        let test = key_test_phase(
            &shared,
            Some(&second_context),
            vk,
            Some("notepad.exe"),
            true,
            false,
            None,
            false,
        )
        .unwrap();
        assert!(test.as_bool());
        assert_eq!(first_state.borrow().end_calls, 0);
        let down =
            key_down_with_foreground(&shared, Some(&second_context), vk, Some("notepad.exe"))
                .unwrap();
        assert!(!down.as_bool());
        assert_eq!(first_state.borrow().end_calls, 1);
        assert_eq!(second_state.borrow().end_calls, 0);
        assert!(!first_state.borrow().composition_active);
        assert!(!lock_service(&shared).unwrap().has_composition());

        assert!(type_char(&shared, &second_context, 'b', "notepad.exe").as_bool());
        assert_eq!(second_state.borrow().text, "b");
        assert!(second_state.borrow().composition_active);
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn exclusion_reload_ends_active_composition() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        assert!(type_char(&shared, &context, 'a', "notepad.exe").as_bool());
        assert!(state.borrow().composition_active);

        sev_config::save(
            &config_path,
            &Config {
                enabled: true,
                backend: Backend::Tsf,
                excluded_apps: vec!["notepad.exe".into()],
                toggle_hotkey: None,
                toggle_method_hotkey: None,
                input_method: InputMethod::Telex,
                start_with_windows: false,
                z_clears_tone: true,
            },
        )
        .unwrap();
        let (test, down) = press(&shared, &context, 0x42, Some('b'), false, "notepad.exe");
        assert!(test.as_bool());
        assert!(!down.as_bool());
        assert_eq!(state.borrow().end_calls, 1);
        assert!(!state.borrow().composition_active);
        assert!(!lock_service(&shared).unwrap().has_composition());
        assert_eq!(state.borrow().text, "a");
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }

    #[test]
    fn non_collapsed_selection_ending_at_composition_end_does_not_pass() {
        let config_path = temp_config(&tsf_config());
        let shared = activated_shared(Some(config_path.clone()));
        let (state, context) = new_context();
        assert!(type_char(&shared, &context, 'a', "notepad.exe").as_bool());
        assert_eq!(state.borrow().text, "a");
        // A non-collapsed selection that happens to end at the composition end.
        state.borrow_mut().selection_start = 0;
        state.borrow_mut().selection_end = 1;
        let (test, down) = press(&shared, &context, 0x42, Some('b'), false, "notepad.exe");
        assert!(test.as_bool());
        assert!(!down.as_bool());
        assert_eq!(state.borrow().end_calls, 1);
        assert!(!state.borrow().composition_active);
        assert!(!lock_service(&shared).unwrap().has_composition());
        assert_eq!(state.borrow().text, "a");
        let _ = fs::remove_dir_all(config_path.parent().unwrap());
    }
}
