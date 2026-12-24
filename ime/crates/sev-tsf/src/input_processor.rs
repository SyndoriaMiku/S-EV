//! TSF text input processor, key sink, composition sink and platform-free state.

use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use sev_config::{Backend, Config, is_excluded};
use sev_core::WordBuffer;
use windows::Win32::Foundation::{CloseHandle, E_FAIL, E_UNEXPECTED, LPARAM, WPARAM};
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
    ITfEditSession, ITfEditSession_Impl, ITfKeyEventSink, ITfKeyEventSink_Impl, ITfSource,
    ITfTextInputProcessor, ITfTextInputProcessor_Impl, ITfTextInputProcessorEx,
    ITfTextInputProcessorEx_Impl, ITfThreadMgr, TF_ANCHOR_END, TF_DEFAULT_SELECTION,
    TF_ES_READWRITE, TF_ES_SYNC, TF_SELECTION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::{BOOL, GUID, IUnknown, Interface, Ref, Result, implement};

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
            Some(c) if c.is_ascii_alphabetic() => {
                if self.typed >= MAX_WORD_CHARS {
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

fn foreground_process_name() -> Option<String> {
    // SAFETY: returns the current foreground window handle; no side effects.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: `pid` is valid for writes; invalid windows yield pid 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    // SAFETY: opens a limited-query handle closed below.
    let process_count =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut path = vec![0u16; 32768];
    let mut length = path.len() as u32;
    // SAFETY: `path` holds `length` writable UTF-16 units.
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

#[derive(Clone, Copy)]
struct PendingKey {
    vk: u32,
    intent: KeyIntent,
}

#[derive(Default)]
struct Meta {
    config: Config,
    tid: u32,
    last_context: Option<ITfContext>,
    composition: Option<ITfComposition>,
    key_cookie: Option<u32>,
    thread_mgr: Option<ITfThreadMgr>,
    pending: Option<PendingKey>,
}

struct Shared {
    owner_thread: u32,
    active: AtomicBool,
    service: Mutex<TextService>,
    meta: Mutex<Meta>,
}

impl Shared {
    fn new() -> Self {
        Self {
            owner_thread: current_thread(),
            active: AtomicBool::new(false),
            service: Mutex::new(TextService::default()),
            meta: Mutex::new(Meta::default()),
        }
    }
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

fn load_config() -> Config {
    match module_path() {
        Ok(path) => {
            let config_path = sev_config::config_path(Path::new(&path));
            sev_config::load(&config_path).config
        }
        Err(_) => Config::default(),
    }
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

fn reset_owned(shared: &Rc<Shared>) -> Result<()> {
    lock_service(shared)?.reset();
    let mut meta = lock_meta(shared)?;
    meta.pending = None;
    meta.composition = None;
    Ok(())
}

fn request_action(shared: &Rc<Shared>, context: &ITfContext, action: Action) -> Result<()> {
    let session: ITfEditSession =
        EditSession::new_object(shared.clone(), context.clone(), action).into();
    let tid = lock_meta(shared)?.tid;
    // SAFETY: context and edit session are live; synchronous flags ensure
    // DoEditSession runs before RequestEditSession returns.
    let hr = unsafe { context.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READWRITE) }?;
    hr.ok()?;
    Ok(())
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
        // SAFETY: `ec` is the active write edit cookie; range belongs to this context.
        unsafe { range.SetText(ec, 0, &utf16(text)) }?;
        return Ok(());
    }

    let mut selection = TF_SELECTION {
        range: ManuallyDrop::new(None),
        style: Default::default(),
    };
    let mut fetched = 0u32;
    // SAFETY: one selection slot is writable and `fetched` is a valid out pointer.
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
    // SAFETY: GetSelection returned one owned range in `selection.range`.
    let range = unsafe { ManuallyDrop::take(&mut selection.range) }.ok_or(E_FAIL)?;
    // SAFETY: collapse the cloned selection at the caret end.
    unsafe { range.Collapse(ec, TF_ANCHOR_END) }?;
    let manager: ITfContextComposition = context.cast()?;
    let sink: ITfCompositionSink = CompositionSink::new_object(shared.clone()).into();
    // SAFETY: manager and collapsed range are live; the sink stays referenced by TSF.
    let composition = unsafe { manager.StartComposition(ec, &range, &sink) }?;
    {
        // SAFETY: newly started composition belongs to this context and edit cookie.
        let composition_range = unsafe { composition.GetRange() }?;
        // SAFETY: replacing the empty S-EV composition text only.
        unsafe { composition_range.SetText(ec, 0, &utf16(text)) }?;
    }
    lock_meta(shared)?.composition = Some(composition);
    Ok(())
}

fn apply_action(shared: &Rc<Shared>, context: &ITfContext, action: Action, ec: u32) -> Result<()> {
    match action {
        Action::End => {
            {
                let mut service = lock_service(shared)?;
                service.reset();
            }
            let composition = {
                let mut meta = lock_meta(shared)?;
                meta.pending = None;
                meta.composition.take()
            };
            if let Some(composition) = composition {
                // SAFETY: ending our own live composition under the write edit cookie.
                unsafe { composition.EndComposition(ec) }?;
            }
            Ok(())
        }
        Action::Letter(c) => {
            let desired = {
                let mut service = lock_service(shared)?;
                match service.begin_letter(c) {
                    Some(desired) => desired,
                    None => {
                        service.abort();
                        return Ok(());
                    }
                }
            };
            if let Err(error) = set_composition_text(shared, context, ec, &desired) {
                if let Ok(mut service) = shared.service.lock() {
                    service.abort();
                }
                return Err(error);
            }
            Ok(())
        }
        Action::Backspace => {
            let desired = {
                let mut service = lock_service(shared)?;
                match service.begin_backspace() {
                    Some(desired) => desired,
                    None => return Ok(()),
                }
            };
            if desired.is_empty() {
                let composition = {
                    let mut meta = lock_meta(shared)?;
                    meta.pending = None;
                    meta.composition.take()
                };
                if let Some(composition) = composition {
                    // SAFETY: ending our own empty composition under this edit cookie.
                    unsafe { composition.EndComposition(ec) }?;
                }
                Ok(())
            } else {
                if let Err(error) = set_composition_text(shared, context, ec, &desired) {
                    if let Ok(mut service) = shared.service.lock() {
                        service.abort();
                    }
                    return Err(error);
                }
                Ok(())
            }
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
    let context = pic.cloned();
    let (config, old_context) = {
        let meta = lock_meta(shared)?;
        (meta.config.clone(), meta.last_context.clone())
    };
    if let (Some(new_context), Some(old_context)) = (context.as_ref(), old_context.as_ref()) {
        if !std::ptr::eq(
            Interface::as_raw(new_context),
            Interface::as_raw(old_context),
        ) {
            let _ = request_action(shared, old_context, Action::End);
            let _ = reset_owned(shared);
        }
    }

    let active_now = config_allows(&config, foreground_process_name().as_deref());
    if !active_now {
        let has_composition = lock_service(shared)?.has_composition();
        if has_composition {
            if let Some(context) = context.as_ref() {
                let _ = request_action(shared, context, Action::End);
            }
            let _ = reset_owned(shared);
        } else {
            lock_meta(shared)?.pending = None;
        }
        return Ok(BOOL(0));
    }

    let Some(context) = context else {
        lock_meta(shared)?.pending = None;
        return Ok(BOOL(0));
    };
    {
        let mut meta = lock_meta(shared)?;
        meta.last_context = Some(context.clone());
        meta.pending = None;
    }

    let vk = wparam.0 as u32;
    let backspace = vk == VK_BACK.0 as u32;
    let (modifier_only, chord) = modifier_flags(vk);
    let translated = if modifier_only || chord || backspace {
        None
    } else {
        translate_key(vk, lparam.0, Some(&context))
    };
    let intent = lock_service(shared)?.classify(KeyInput {
        active: true,
        chord,
        modifier_only,
        translated,
        backspace,
    });
    match intent {
        KeyIntent::Pass => Ok(BOOL(0)),
        KeyIntent::End => {
            let has_composition = lock_service(shared)?.has_composition();
            if has_composition {
                let _ = request_action(shared, &context, Action::End);
            }
            let _ = reset_owned(shared);
            Ok(BOOL(0))
        }
        KeyIntent::Letter(_) | KeyIntent::Backspace => {
            let mut meta = lock_meta(shared)?;
            meta.pending = Some(PendingKey { vk, intent });
            Ok(BOOL(1))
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
    let vk = wparam.0 as u32;
    let pending = {
        let mut meta = lock_meta(shared)?;
        match meta.pending.take() {
            Some(pending) if pending.vk == vk => Some(pending.intent),
            _ => None,
        }
    };
    let Some(intent) = pending else {
        return Ok(BOOL(0));
    };
    let config = lock_meta(shared)?.config.clone();
    if !config_allows(&config, foreground_process_name().as_deref()) {
        if let Some(context) = pic
            .cloned()
            .or_else(|| lock_meta(shared).ok()?.last_context.clone())
        {
            let _ = request_action(shared, &context, Action::End);
        }
        let _ = reset_owned(shared);
        return Ok(BOOL(0));
    }
    let context = match pic
        .cloned()
        .or_else(|| lock_meta(shared).ok()?.last_context.clone())
    {
        Some(context) => context,
        None => return Ok(BOOL(0)),
    };
    let action = match intent {
        KeyIntent::Letter(c) => Action::Letter(c),
        KeyIntent::Backspace => Action::Backspace,
        _ => return Ok(BOOL(0)),
    };
    Ok(BOOL(match request_action(shared, &context, action) {
        Ok(()) => 1,
        Err(_) => 0,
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
    let has_composition = lock_service(shared)?.has_composition();
    if has_composition {
        if let Some(context) = context.as_ref() {
            let _ = request_action(shared, context, Action::End);
        }
    }
    reset_owned(shared)?;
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

fn activate_with(shared: &Rc<Shared>, ptim: Option<&ITfThreadMgr>, tid: u32) -> Result<()> {
    if blocked_owner(shared) {
        return Err(E_UNEXPECTED.into());
    }
    if shared.active.load(Ordering::SeqCst) {
        return Ok(());
    }
    let config = load_config();
    let mut cookie = None;
    let mut thread_mgr = None;
    if let Some(tim) = ptim {
        let source: ITfSource = tim.cast()?;
        let sink: ITfKeyEventSink = CallbackSink::new_object(shared.clone()).into();
        let sink_unknown: IUnknown = sink.cast()?;
        // SAFETY: thread manager is live; the sink is alive through the AdviseSink call.
        let advised = unsafe { source.AdviseSink(&ITfKeyEventSink::IID, &sink_unknown) }?;
        cookie = Some(advised);
        thread_mgr = Some(tim.clone());
    }
    {
        let mut meta = lock_meta(shared)?;
        meta.config = config;
        meta.tid = tid;
        meta.last_context = None;
        meta.composition = None;
        meta.pending = None;
        meta.key_cookie = cookie;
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
    let (thread_mgr, cookie) = {
        let mut meta = lock_meta(shared)?;
        (meta.thread_mgr.take(), meta.key_cookie.take())
    };
    if let (Some(tim), Some(cookie)) = (thread_mgr, cookie) {
        if let Ok(source) = tim.cast::<ITfSource>() {
            // SAFETY: cookie came from AdviseSink on this same source.
            let _ = unsafe { source.UnadviseSink(cookie) };
        }
    }
    let context = lock_meta(shared)?.last_context.clone();
    let has_composition = lock_service(shared)?.has_composition();
    if has_composition {
        if let Some(context) = context.as_ref() {
            let _ = request_action(shared, context, Action::End);
        }
    }
    reset_owned(shared)?;
    lock_meta(shared)?.last_context = None;
    Ok(())
}

#[implement(
    ITfTextInputProcessor,
    ITfTextInputProcessorEx,
    ITfKeyEventSink,
    ITfCompositionSink
)]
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
        guard_result(|| activate_with(&self.shared, ptim.as_ref(), tid))
    }
    fn Deactivate(&self) -> Result<()> {
        guard_result(|| deactivate(&self.shared))
    }
}

impl ITfTextInputProcessorEx_Impl for Tip_Impl {
    fn ActivateEx(&self, ptim: Ref<ITfThreadMgr>, tid: u32, _dwflags: u32) -> Result<()> {
        guard_result(|| activate_with(&self.shared, ptim.as_ref(), tid))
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

impl ITfCompositionSink_Impl for Tip_Impl {
    fn OnCompositionTerminated(
        &self,
        _ecwrite: u32,
        _pcomposition: Ref<ITfComposition>,
    ) -> Result<()> {
        guard_result(|| composition_terminated(&self.shared))
    }
}

#[implement(ITfKeyEventSink)]
struct CallbackSink {
    shared: Rc<Shared>,
    _live: LiveGuard,
}

impl CallbackSink {
    fn new_object(shared: Rc<Shared>) -> Self {
        Self {
            shared,
            _live: LiveGuard::new(),
        }
    }
}

impl ITfKeyEventSink_Impl for CallbackSink_Impl {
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
    _live: LiveGuard,
}

impl EditSession {
    fn new_object(shared: Rc<Shared>, context: ITfContext, action: Action) -> Self {
        Self {
            shared,
            context,
            action,
            _live: LiveGuard::new(),
        }
    }
}

impl ITfEditSession_Impl for EditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        guard_result(|| {
            if blocked_owner(&self.shared) {
                return Err(E_UNEXPECTED.into());
            }
            apply_action(&self.shared, &self.context, self.action, ec)
        })
    }
}

pub(crate) fn create_tip() -> IUnknown {
    let shared = Rc::new(Shared::new());
    let tip: IUnknown = Tip::new_object(shared).into();
    tip
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_guards_return_error_or_false_without_unwinding() {
        let result: Result<()> = guard_result(|| panic!("test panic"));
        assert_eq!(result.unwrap_err().code(), E_FAIL);

        let result = guarded_bool(|| panic!("test panic"));
        assert_eq!(result.unwrap(), BOOL(0));
    }

    #[test]
    fn blocked_owner_detects_other_threads() {
        let mut shared = Shared::new();
        shared.owner_thread = current_thread().wrapping_add(1);
        let shared = std::rc::Rc::new(shared);
        assert!(blocked_owner(&shared));
    }
}
