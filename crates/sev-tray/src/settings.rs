//! Settings validation, hotkey parsing/registration, and save-then-apply commits.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use sev_config::{Backend, Config, ConfigError, InputMethod, normalize_exclusion};

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: u32,
    pub vk: u32,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyError {
    Empty,
    InvalidSyntax(String),
    DuplicateModifier(String),
    UnsupportedKey(String),
    MissingModifier(String),
    AlreadyRegistered,
    RegistrationFailed(u32),
}

impl fmt::Display for HotkeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("hotkey is empty"),
            Self::InvalidSyntax(token) => write!(f, "invalid hotkey syntax near {token:?}"),
            Self::DuplicateModifier(name) => write!(f, "duplicate hotkey modifier: {name}"),
            Self::UnsupportedKey(key) => write!(f, "unsupported hotkey key: {key:?}"),
            Self::MissingModifier(key) => write!(
                f,
                "hotkey {key:?} needs Ctrl, Alt, Shift, Win, or a function key"
            ),
            Self::AlreadyRegistered => {
                f.write_str("hotkey is already registered by another application")
            }
            Self::RegistrationFailed(code) => {
                write!(f, "could not register hotkey (Win32 error {code})")
            }
        }
    }
}

impl std::error::Error for HotkeyError {}

pub fn parse_hotkey(input: &str) -> Result<Hotkey, HotkeyError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(HotkeyError::Empty);
    }
    let mut modifiers = 0u32;
    let mut key: Option<(u32, String)> = None;

    for raw in trimmed.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            return Err(HotkeyError::InvalidSyntax(raw.to_owned()));
        }
        if let Some((bit, name)) = modifier_token(token) {
            if modifiers & bit != 0 {
                return Err(HotkeyError::DuplicateModifier(name.to_owned()));
            }
            modifiers |= bit;
            continue;
        }
        if key.is_some() {
            return Err(HotkeyError::UnsupportedKey(token.to_owned()));
        }
        let parsed =
            key_token(token).ok_or_else(|| HotkeyError::UnsupportedKey(token.to_owned()))?;
        key = Some(parsed);
    }

    let Some((vk, key_label)) = key else {
        return Err(HotkeyError::InvalidSyntax(trimmed.to_owned()));
    };
    let is_function_key = (0x70..=0x87).contains(&vk);
    if modifiers == 0 && !is_function_key {
        return Err(HotkeyError::MissingModifier(key_label));
    }
    let label = format_label(modifiers, &key_label);
    Ok(Hotkey {
        modifiers,
        vk,
        label,
    })
}

fn modifier_token(token: &str) -> Option<(u32, &'static str)> {
    if token.eq_ignore_ascii_case("ctrl") || token.eq_ignore_ascii_case("control") {
        Some((MOD_CONTROL, "Ctrl"))
    } else if token.eq_ignore_ascii_case("alt") {
        Some((MOD_ALT, "Alt"))
    } else if token.eq_ignore_ascii_case("shift") {
        Some((MOD_SHIFT, "Shift"))
    } else if token.eq_ignore_ascii_case("win") || token.eq_ignore_ascii_case("windows") {
        Some((MOD_WIN, "Win"))
    } else {
        None
    }
}

fn key_token(token: &str) -> Option<(u32, String)> {
    let mut chars = token.chars();
    let first = chars.next()?;
    let rest = chars.as_str();
    if rest.is_empty() {
        if first.is_ascii_alphabetic() {
            let upper = first.to_ascii_uppercase();
            return Some((upper as u32, upper.to_string()));
        }
        if first.is_ascii_digit() {
            return Some((first as u32, first.to_string()));
        }
        return None;
    }
    if (first == 'f' || first == 'F') && rest.len() <= 2 && rest.chars().all(|c| c.is_ascii_digit())
    {
        let number: u32 = rest.parse().ok()?;
        if (1..=24).contains(&number) {
            return Some((0x70 + number - 1, format!("F{number}")));
        }
    }
    None
}

fn format_label(modifiers: u32, key: &str) -> String {
    let mut parts = Vec::new();
    if modifiers & MOD_CONTROL != 0 {
        parts.push("Ctrl");
    }
    if modifiers & MOD_ALT != 0 {
        parts.push("Alt");
    }
    if modifiers & MOD_SHIFT != 0 {
        parts.push("Shift");
    }
    if modifiers & MOD_WIN != 0 {
        parts.push("Win");
    }
    parts.push(key);
    parts.join("+")
}

pub trait HotkeyApi {
    fn register(&mut self, id: i32, hotkey: &Hotkey) -> Result<(), HotkeyError>;
    fn unregister(&mut self, id: i32);
}

pub struct HotkeyController<A: HotkeyApi> {
    api: A,
    current: Option<Hotkey>,
    id: i32,
}

impl<A: HotkeyApi> HotkeyController<A> {
    #[cfg(test)]
    pub fn new(api: A) -> Self {
        Self::with_id(api, 1)
    }

    pub fn with_id(api: A, id: i32) -> Self {
        Self {
            api,
            current: None,
            id,
        }
    }

    pub fn current(&self) -> Option<&Hotkey> {
        self.current.as_ref()
    }

    pub fn pause(&mut self) {
        if self.current.take().is_some() {
            self.api.unregister(self.id);
        }
    }

    /// Applies a saved hotkey. A configured value that fails to parse is treated as unset
    /// and returned as a non-fatal diagnostic; registration failure stays an error.
    pub fn apply_configured(&mut self, input: Option<&str>) -> Result<Option<String>, HotkeyError> {
        let trimmed = input.map(str::trim).filter(|text| !text.is_empty());
        let Some(text) = trimmed else {
            self.apply_desired(None)?;
            return Ok(None);
        };
        match parse_hotkey(text) {
            Ok(_) => {
                self.apply(Some(text))?;
                Ok(None)
            }
            Err(error) => {
                self.apply_desired(None)?;
                Ok(Some(format!(
                    "Saved toggle hotkey {text:?} is invalid and was treated as unset: {error}"
                )))
            }
        }
    }

    pub fn apply(&mut self, input: Option<&str>) -> Result<(), HotkeyError> {
        let trimmed = input.map(str::trim).filter(|text| !text.is_empty());
        let desired = match trimmed {
            Some(text) => Some(parse_hotkey(text)?),
            None => None,
        };
        self.apply_desired(desired)
    }

    fn apply_desired(&mut self, desired: Option<Hotkey>) -> Result<(), HotkeyError> {
        if desired == self.current {
            return Ok(());
        }
        let previous = self.current.take();
        if previous.is_some() {
            self.api.unregister(self.id);
        }
        let Some(hotkey) = desired else {
            return Ok(());
        };
        match self.api.register(self.id, &hotkey) {
            Ok(()) => {
                self.current = Some(hotkey);
                Ok(())
            }
            Err(error) => {
                if let Some(old) = previous {
                    if self.api.register(self.id, &old).is_ok() {
                        self.current = Some(old);
                    }
                }
                Err(error)
            }
        }
    }
}

enum HotkeyCommand {
    Register(
        i32,
        Hotkey,
        std::sync::mpsc::SyncSender<Result<(), HotkeyError>>,
    ),
    Unregister(i32, std::sync::mpsc::SyncSender<()>),
    Quit,
}

/// Real Win32 `RegisterHotKey` backend on a dedicated message-loop thread.
pub struct SystemHotkeyApi {
    commands: std::sync::mpsc::Sender<HotkeyCommand>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SystemHotkeyApi {
    pub fn new() -> (Self, Receiver<i32>) {
        let (command_tx, command_rx) = std::sync::mpsc::channel();
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("sev-hotkey".into())
            .spawn(move || hotkey_thread(command_rx, event_tx))
            .expect("spawn hotkey thread");
        (
            Self {
                commands: command_tx,
                thread: Some(thread),
            },
            event_rx,
        )
    }
}

impl Drop for SystemHotkeyApi {
    fn drop(&mut self) {
        let _ = self.commands.send(HotkeyCommand::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl HotkeyApi for SystemHotkeyApi {
    fn register(&mut self, id: i32, hotkey: &Hotkey) -> Result<(), HotkeyError> {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.commands
            .send(HotkeyCommand::Register(id, hotkey.clone(), reply_tx))
            .map_err(|_| HotkeyError::RegistrationFailed(0))?;
        reply_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap_or(Err(HotkeyError::RegistrationFailed(0)))
    }

    fn unregister(&mut self, id: i32) {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        if self
            .commands
            .send(HotkeyCommand::Unregister(id, reply_tx))
            .is_ok()
        {
            let _ = reply_rx.recv_timeout(std::time::Duration::from_secs(2));
        }
    }
}

fn hotkey_thread(commands: Receiver<HotkeyCommand>, events: std::sync::mpsc::Sender<i32>) {
    use std::sync::mpsc::TryRecvError;
    use std::time::Duration;
    use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, GetLastError};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        MSG, PM_NOREMOVE, PM_REMOVE, PeekMessageW, WM_HOTKEY,
    };

    let mut registered: Vec<i32> = Vec::new();
    let mut msg = MSG::default();
    // SAFETY: creates this thread's message queue so RegisterHotKey can post WM_HOTKEY here.
    let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };

    loop {
        loop {
            match commands.try_recv() {
                Ok(HotkeyCommand::Register(id, hotkey, reply)) => {
                    if let Some(index) = registered.iter().position(|&existing| existing == id) {
                        registered.remove(index);
                        // SAFETY: unregisters the hotkey owned by this thread.
                        let _ = unsafe { UnregisterHotKey(None, id) };
                    }
                    let modifiers = HOT_KEY_MODIFIERS(hotkey.modifiers) | MOD_NOREPEAT;
                    // SAFETY: registers a hotkey on this thread; vk comes from validated input.
                    let result = unsafe { RegisterHotKey(None, id, modifiers, hotkey.vk) };
                    let mapped = match result {
                        Ok(()) => {
                            registered.push(id);
                            Ok(())
                        }
                        Err(err) => {
                            // SAFETY: reads the calling thread's last error right after the call.
                            let code = unsafe { GetLastError() }.0;
                            if code == ERROR_HOTKEY_ALREADY_REGISTERED.0 {
                                Err(HotkeyError::AlreadyRegistered)
                            } else if code != 0 {
                                Err(HotkeyError::RegistrationFailed(code))
                            } else {
                                Err(HotkeyError::RegistrationFailed(err.code().0 as u32))
                            }
                        }
                    };
                    let _ = reply.send(mapped);
                }
                Ok(HotkeyCommand::Unregister(id, reply)) => {
                    if let Some(index) = registered.iter().position(|&existing| existing == id) {
                        registered.remove(index);
                        // SAFETY: unregisters the hotkey owned by this thread.
                        let _ = unsafe { UnregisterHotKey(None, id) };
                    }
                    let _ = reply.send(());
                }
                Ok(HotkeyCommand::Quit) => {
                    for id in registered.drain(..) {
                        // SAFETY: unregisters the hotkey owned by this thread.
                        let _ = unsafe { UnregisterHotKey(None, id) };
                    }
                    return;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    for id in registered.drain(..) {
                        // SAFETY: unregisters the hotkey owned by this thread.
                        let _ = unsafe { UnregisterHotKey(None, id) };
                    }
                    return;
                }
            }
        }
        // SAFETY: drains this thread's message queue without blocking.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_HOTKEY {
                let id = msg.wParam.0 as i32;
                if id == 1 || id == 2 {
                    let _ = events.send(id);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn resolve_config_path(exe: &Path) -> PathBuf {
    sev_config::config_path(exe)
}

#[derive(Debug)]
pub enum SettingsError {
    Hotkey(HotkeyError),
    InvalidExclusion(ConfigError),
    Save(ConfigError),
    Apply(String),
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hotkey(err) => write!(f, "{err}"),
            Self::InvalidExclusion(err) => write!(f, "{err}"),
            Self::Save(err) => write!(f, "could not save sev.json: {err}"),
            Self::Apply(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for SettingsError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsDraft {
    pub backend: Backend,
    pub input_method: InputMethod,
    pub enabled: bool,
    pub toggle_hotkey: String,
    pub toggle_method_hotkey: String,
    pub excluded_apps: Vec<String>,
    pub new_exclusion: String,
    pub start_with_windows: bool,
    pub z_clears_tone: bool,
}

impl SettingsDraft {
    pub fn from_config(config: &Config) -> Self {
        Self {
            backend: config.backend,
            input_method: config.input_method,
            enabled: config.enabled,
            toggle_hotkey: config.toggle_hotkey.clone().unwrap_or_default(),
            toggle_method_hotkey: config.toggle_method_hotkey.clone().unwrap_or_default(),
            excluded_apps: config.excluded_apps.clone(),
            new_exclusion: String::new(),
            start_with_windows: config.start_with_windows,
            z_clears_tone: config.z_clears_tone,
        }
    }

    pub fn to_config(&self) -> Result<Config, SettingsError> {
        let toggle_hotkey = {
            let trimmed = self.toggle_hotkey.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(parse_hotkey(trimmed).map_err(SettingsError::Hotkey)?.label)
            }
        };
        let toggle_method_hotkey = {
            let trimmed = self.toggle_method_hotkey.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(parse_hotkey(trimmed).map_err(SettingsError::Hotkey)?.label)
            }
        };
        let mut excluded_apps = Vec::with_capacity(self.excluded_apps.len());
        for entry in &self.excluded_apps {
            let normalized = normalize_exclusion(entry).map_err(SettingsError::InvalidExclusion)?;
            if !excluded_apps.contains(&normalized) {
                excluded_apps.push(normalized);
            }
        }
        Ok(Config {
            enabled: self.enabled,
            backend: self.backend,
            input_method: self.input_method,
            excluded_apps,
            toggle_hotkey,
            toggle_method_hotkey,
            start_with_windows: self.start_with_windows,
            z_clears_tone: self.z_clears_tone,
        })
    }

    pub fn add_exclusion(&mut self, entry: &str) -> Result<(), SettingsError> {
        let normalized = normalize_exclusion(entry).map_err(SettingsError::InvalidExclusion)?;
        if !self
            .excluded_apps
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&normalized))
        {
            self.excluded_apps.push(normalized);
        }
        Ok(())
    }

    pub fn add_new_exclusion(&mut self) -> Result<(), SettingsError> {
        let entry = self.new_exclusion.clone();
        self.add_exclusion(&entry)?;
        self.new_exclusion.clear();
        Ok(())
    }

    pub fn remove_exclusion(&mut self, index: usize) {
        if index < self.excluded_apps.len() {
            self.excluded_apps.remove(index);
        }
    }
}

/// Tray tooltip text; includes a short error/status indicator when an apply failed or a
/// notice needs to stay visible while the settings window is hidden.
pub fn tray_tooltip(config: &Config, error: Option<&str>) -> String {
    let backend = match config.backend {
        Backend::Hook => "Hook",
        Backend::Tsf => "TSF",
    };
    let state = if config.enabled { "on" } else { "off" };
    let base = format!("S-EV IME ({backend}, {state})");
    match error.map(str::trim).filter(|text| !text.is_empty()) {
        Some(error) => {
            let combined = format!("{base} - {error}");
            if combined.chars().count() <= 127 {
                combined
            } else {
                combined.chars().take(127).collect()
            }
        }
        None => base,
    }
}

/// Picks the detail appended to the tray tooltip: an error wins over a status notice.
pub fn tooltip_detail<'a>(error: Option<&'a str>, status: Option<&'a str>) -> Option<&'a str> {
    error
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .or_else(|| status.map(str::trim).filter(|text| !text.is_empty()))
}

pub struct SettingsController {
    path: PathBuf,
    config: Config,
    diagnostic: Option<String>,
}

impl SettingsController {
    fn commit_candidate<F>(
        &mut self,
        candidate: Config,
        mut apply: F,
    ) -> Result<Config, SettingsError>
    where
        F: FnMut(&Config) -> Result<(), String>,
    {
        sev_config::save(&self.path, &candidate).map_err(SettingsError::Save)?;
        match apply(&candidate) {
            Ok(()) => {
                self.config = candidate.clone();
                Ok(candidate)
            }
            Err(message) => {
                let save_result =
                    sev_config::save(&self.path, &self.config).map_err(SettingsError::Save);
                let apply_result = apply(&self.config).map_err(SettingsError::Apply);
                match (save_result, apply_result) {
                    (Ok(()), Ok(())) => Err(SettingsError::Apply(message)),
                    (Err(save), Ok(())) => Err(SettingsError::Apply(format!(
                        "{message}; restoring previous config failed: {save}"
                    ))),
                    (Ok(()), Err(apply)) => Err(SettingsError::Apply(format!(
                        "{message}; restoring previous backend failed: {apply}"
                    ))),
                    (Err(save), Err(apply)) => Err(SettingsError::Apply(format!(
                        "{message}; restoring previous config failed: {save}; restoring previous backend failed: {apply}"
                    ))),
                }
            }
        }
    }

    pub fn open(path: PathBuf) -> (Self, SettingsDraft, Option<String>) {
        let loaded = sev_config::load(&path);
        let draft = SettingsDraft::from_config(&loaded.config);
        (
            Self {
                path,
                config: loaded.config,
                diagnostic: loaded.diagnostic.clone(),
            },
            draft,
            loaded.diagnostic,
        )
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn diagnostic(&self) -> Option<&str> {
        self.diagnostic.as_deref()
    }

    /// Elevated restart is available only when the saved backend is Hook, never from an
    /// unsaved backend selection in the settings draft.
    pub fn restart_elevated_available(&self) -> bool {
        self.config.backend == Backend::Hook
    }

    pub fn commit<F>(&mut self, draft: &SettingsDraft, apply: F) -> Result<Config, SettingsError>
    where
        F: FnMut(&Config) -> Result<(), String>,
    {
        let candidate = draft.to_config()?;
        self.commit_candidate(candidate, apply)
    }

    /// Toggles only the saved enabled flag; unsaved draft edits (backend, exclusions,
    /// hotkey) are preserved in the draft and are not saved or applied.
    pub fn toggle_enabled<F>(
        &mut self,
        draft: &mut SettingsDraft,
        apply: F,
    ) -> Result<Config, SettingsError>
    where
        F: FnMut(&Config) -> Result<(), String>,
    {
        let mut candidate = self.config.clone();
        candidate.enabled = !candidate.enabled;
        let config = self.commit_candidate(candidate, apply)?;
        draft.enabled = config.enabled;
        Ok(config)
    }

    /// Changes only the saved input method; unsaved draft edits are preserved.
    pub fn set_input_method<F>(
        &mut self,
        draft: &mut SettingsDraft,
        method: InputMethod,
        apply: F,
    ) -> Result<Config, SettingsError>
    where
        F: FnMut(&Config) -> Result<(), String>,
    {
        let mut candidate = self.config.clone();
        candidate.input_method = method;
        let config = self.commit_candidate(candidate, apply)?;
        draft.input_method = config.input_method;
        Ok(config)
    }

    /// Toggles only the saved input method; unsaved draft edits are preserved.
    pub fn toggle_input_method<F>(
        &mut self,
        draft: &mut SettingsDraft,
        apply: F,
    ) -> Result<Config, SettingsError>
    where
        F: FnMut(&Config) -> Result<(), String>,
    {
        let next = match self.config.input_method {
            InputMethod::Telex => InputMethod::Vni,
            InputMethod::Vni => InputMethod::Telex,
        };
        self.set_input_method(draft, next, apply)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use sev_config::{Backend, Config, InputMethod};

    use super::{
        Hotkey, HotkeyApi, HotkeyController, HotkeyError, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN,
        SettingsController, SettingsDraft, SettingsError, parse_hotkey, resolve_config_path,
        tooltip_detail, tray_tooltip,
    };
    use crate::backend::{BackendManager, BackendOps};

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("sev-tray-tests").join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[derive(Clone, Default)]
    struct RecordingHotkeyApi {
        calls: Rc<RefCell<Vec<String>>>,
        conflict: Option<String>,
    }

    impl HotkeyApi for RecordingHotkeyApi {
        fn register(&mut self, _id: i32, hotkey: &Hotkey) -> Result<(), HotkeyError> {
            self.calls
                .borrow_mut()
                .push(format!("register:{}", hotkey.label));
            if self.conflict.as_deref() == Some(hotkey.label.as_str()) {
                Err(HotkeyError::AlreadyRegistered)
            } else {
                Ok(())
            }
        }

        fn unregister(&mut self, _id: i32) {
            self.calls.borrow_mut().push("unregister".to_string());
        }
    }

    #[derive(Default)]
    struct FakeBackendOps {
        events: Rc<RefCell<Vec<&'static str>>>,
        active_hook: bool,
        active_tsf: bool,
        tip_enabled: bool,
    }

    impl BackendOps for FakeBackendOps {
        fn start_hook(&mut self, _config: &Config) -> Result<(), crate::backend::BackendError> {
            assert!(!self.active_hook && !self.active_tsf);
            self.active_hook = true;
            self.events.borrow_mut().push("start_hook");
            Ok(())
        }

        fn stop_hook(&mut self) -> Result<(), crate::backend::BackendError> {
            assert!(self.active_hook);
            self.active_hook = false;
            self.events.borrow_mut().push("stop_hook");
            Ok(())
        }

        fn start_tsf(&mut self, _config: &Config) -> Result<(), crate::backend::BackendError> {
            assert!(!self.active_hook && !self.active_tsf);
            self.active_tsf = true;
            self.events.borrow_mut().push("start_tsf");
            Ok(())
        }

        fn stop_tsf(&mut self) -> Result<(), crate::backend::BackendError> {
            assert!(self.active_tsf);
            self.active_tsf = false;
            self.events.borrow_mut().push("stop_tsf");
            Ok(())
        }

        fn tip_enabled(&mut self) -> bool {
            self.tip_enabled
        }

        fn open_keyboard_settings(&mut self) -> Result<(), crate::backend::BackendError> {
            self.events.borrow_mut().push("open_keyboard_settings");
            Ok(())
        }
    }

    #[test]
    fn parse_canonicalizes_modifiers_and_letter_key() {
        let hotkey = parse_hotkey(" ctrl + shift + v ").unwrap();
        assert_eq!(hotkey.modifiers, MOD_CONTROL | MOD_SHIFT);
        assert_eq!(hotkey.vk, 0x56);
        assert_eq!(hotkey.label, "Ctrl+Shift+V");
    }

    #[test]
    fn parse_accepts_standalone_function_keys() {
        let hotkey = parse_hotkey("f8").unwrap();
        assert_eq!(hotkey.modifiers, 0);
        assert_eq!(hotkey.vk, 0x77);
        assert_eq!(hotkey.label, "F8");
        assert_eq!(parse_hotkey("F24").unwrap().label, "F24");
    }

    #[test]
    fn parse_orders_all_modifiers_deterministically() {
        let hotkey = parse_hotkey("win+shift+alt+ctrl+a").unwrap();
        assert_eq!(
            hotkey.modifiers,
            MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN
        );
        assert_eq!(hotkey.label, "Ctrl+Alt+Shift+Win+A");
    }

    #[test]
    fn parse_rejects_duplicate_modifiers() {
        assert_eq!(
            parse_hotkey("Ctrl+Ctrl+V"),
            Err(HotkeyError::DuplicateModifier("Ctrl".into()))
        );
        assert_eq!(
            parse_hotkey("shift+Shift+F2"),
            Err(HotkeyError::DuplicateModifier("Shift".into()))
        );
    }

    #[test]
    fn parse_rejects_unsupported_keys() {
        assert!(matches!(
            parse_hotkey("Ctrl+Shift+Plus"),
            Err(HotkeyError::UnsupportedKey(_))
        ));
        assert!(matches!(
            parse_hotkey("Ctrl+F25"),
            Err(HotkeyError::UnsupportedKey(_))
        ));
        assert!(matches!(
            parse_hotkey("Ctrl+A+B"),
            Err(HotkeyError::UnsupportedKey(_))
        ));
    }

    #[test]
    fn parse_rejects_empty_and_malformed_forms() {
        assert_eq!(parse_hotkey("   "), Err(HotkeyError::Empty));
        assert!(matches!(
            parse_hotkey("Ctrl+Shift+"),
            Err(HotkeyError::InvalidSyntax(_))
        ));
        assert!(matches!(
            parse_hotkey("Ctrl+Shift"),
            Err(HotkeyError::InvalidSyntax(_))
        ));
    }

    #[test]
    fn parse_rejects_plain_printable_keys_without_modifiers() {
        assert!(matches!(
            parse_hotkey("V"),
            Err(HotkeyError::MissingModifier(_))
        ));
        assert!(matches!(
            parse_hotkey("7"),
            Err(HotkeyError::MissingModifier(_))
        ));
    }

    #[test]
    fn pause_unregisters_hotkey_and_restore_registers_it_again() {
        let api = RecordingHotkeyApi::default();
        let calls = Rc::clone(&api.calls);
        let mut controller = HotkeyController::new(api);
        controller.apply(Some("Ctrl+Shift+V")).unwrap();
        controller.pause();
        assert_eq!(controller.current(), None);
        assert_eq!(
            calls.borrow().as_slice(),
            ["register:Ctrl+Shift+V", "unregister"]
        );
        controller.pause();
        assert_eq!(calls.borrow().len(), 2, "second pause is a no-op");
        controller.apply(Some("Ctrl+Shift+V")).unwrap();
        assert_eq!(
            calls.borrow().as_slice(),
            [
                "register:Ctrl+Shift+V",
                "unregister",
                "register:Ctrl+Shift+V"
            ]
        );
        assert_eq!(controller.current().unwrap().label, "Ctrl+Shift+V");
    }

    #[test]
    fn pause_without_a_hotkey_does_not_unregister() {
        let api = RecordingHotkeyApi::default();
        let calls = Rc::clone(&api.calls);
        let mut controller = HotkeyController::new(api);
        controller.pause();
        assert!(calls.borrow().is_empty());
        assert_eq!(controller.current(), None);
    }

    #[test]
    fn tray_tooltip_surfaces_apply_errors_and_truncates() {
        let config = Config {
            enabled: true,
            backend: Backend::Hook,
            ..Default::default()
        };
        assert_eq!(tray_tooltip(&config, None), "S-EV IME (Hook, on)");
        assert_eq!(tray_tooltip(&config, Some("   ")), "S-EV IME (Hook, on)");
        let message = "hotkey is already registered by another application";
        let text = tray_tooltip(&config, Some(message));
        assert!(text.starts_with("S-EV IME (Hook, on) - "));
        assert!(text.contains(message));
        let clipped = tray_tooltip(&config, Some(&"x".repeat(300)));
        assert!(clipped.chars().count() <= 127);
    }

    #[test]
    fn empty_hotkey_never_registers_or_unregisters() {
        let api = RecordingHotkeyApi::default();
        let calls = Rc::clone(&api.calls);
        let mut controller = HotkeyController::new(api);
        controller.apply(None).unwrap();
        controller.apply(Some("")).unwrap();
        controller.apply(Some("   ")).unwrap();
        assert!(calls.borrow().is_empty());
        assert_eq!(controller.current(), None);
    }

    #[test]
    fn valid_hotkey_registers_once_and_reapplying_same_is_a_noop() {
        let api = RecordingHotkeyApi::default();
        let calls = Rc::clone(&api.calls);
        let mut controller = HotkeyController::new(api);
        controller.apply(Some("ctrl+shift+v")).unwrap();
        controller.apply(Some("Ctrl+Shift+V")).unwrap();
        assert_eq!(calls.borrow().as_slice(), ["register:Ctrl+Shift+V"]);
        assert_eq!(controller.current().unwrap().label, "Ctrl+Shift+V");
    }

    #[test]
    fn changing_hotkey_unregisters_old_before_registering_new() {
        let api = RecordingHotkeyApi::default();
        let calls = Rc::clone(&api.calls);
        let mut controller = HotkeyController::new(api);
        controller.apply(Some("Ctrl+Shift+V")).unwrap();
        controller.apply(Some("Alt+F8")).unwrap();
        assert_eq!(
            calls.borrow().as_slice(),
            ["register:Ctrl+Shift+V", "unregister", "register:Alt+F8"]
        );
        assert_eq!(controller.current().unwrap().label, "Alt+F8");
    }

    #[test]
    fn clearing_hotkey_unregisters_previous() {
        let api = RecordingHotkeyApi::default();
        let calls = Rc::clone(&api.calls);
        let mut controller = HotkeyController::new(api);
        controller.apply(Some("Ctrl+Shift+V")).unwrap();
        controller.apply(None).unwrap();
        assert_eq!(
            calls.borrow().as_slice(),
            ["register:Ctrl+Shift+V", "unregister"]
        );
        assert_eq!(controller.current(), None);
    }

    #[test]
    fn invalid_hotkey_does_not_change_existing_registration() {
        let api = RecordingHotkeyApi::default();
        let calls = Rc::clone(&api.calls);
        let mut controller = HotkeyController::new(api);
        controller.apply(Some("Ctrl+Shift+V")).unwrap();
        let error = controller.apply(Some("Ctrl+Ctrl+V")).unwrap_err();
        assert!(matches!(error, HotkeyError::DuplicateModifier(_)));
        assert_eq!(calls.borrow().as_slice(), ["register:Ctrl+Shift+V"]);
        assert_eq!(controller.current().unwrap().label, "Ctrl+Shift+V");
    }

    #[test]
    fn duplicate_system_hotkey_is_rejected_and_previous_is_restored() {
        let api = RecordingHotkeyApi {
            conflict: Some("Alt+F8".into()),
            ..Default::default()
        };
        let calls = Rc::clone(&api.calls);
        let mut controller = HotkeyController::new(api);
        controller.apply(Some("Ctrl+Shift+V")).unwrap();
        let error = controller.apply(Some("Alt+F8")).unwrap_err();
        assert_eq!(error, HotkeyError::AlreadyRegistered);
        assert_eq!(
            calls.borrow().as_slice(),
            [
                "register:Ctrl+Shift+V",
                "unregister",
                "register:Alt+F8",
                "register:Ctrl+Shift+V"
            ]
        );
        assert_eq!(controller.current().unwrap().label, "Ctrl+Shift+V");
    }

    #[test]
    fn first_registration_conflict_leaves_no_current_hotkey() {
        let api = RecordingHotkeyApi {
            conflict: Some("Alt+F8".into()),
            ..Default::default()
        };
        let calls = Rc::clone(&api.calls);
        let mut controller = HotkeyController::new(api);
        let error = controller.apply(Some("Alt+F8")).unwrap_err();
        assert_eq!(error, HotkeyError::AlreadyRegistered);
        assert_eq!(calls.borrow().as_slice(), ["register:Alt+F8"]);
        assert_eq!(controller.current(), None);
    }

    #[test]
    fn draft_adds_validates_and_deduplicates_exclusions() {
        let mut draft = SettingsDraft::from_config(&Config::default());
        draft.add_exclusion(" Notepad.EXE ").unwrap();
        draft.add_exclusion("notepad.exe").unwrap();
        assert_eq!(draft.excluded_apps, ["notepad.exe"]);
        draft.add_exclusion("Code.EXE").unwrap();
        assert_eq!(draft.excluded_apps, ["notepad.exe", "code.exe"]);
        assert!(matches!(
            draft.add_exclusion(r"C:\apps\code.exe"),
            Err(SettingsError::InvalidExclusion(_))
        ));
        draft.remove_exclusion(0);
        assert_eq!(draft.excluded_apps, ["code.exe"]);
        draft.new_exclusion = "  Vim.EXE ".into();
        draft.add_new_exclusion().unwrap();
        assert_eq!(draft.excluded_apps, ["code.exe", "vim.exe"]);
        assert_eq!(draft.new_exclusion, "");
    }

    #[test]
    fn draft_persists_chosen_backend_and_canonical_hotkey() {
        let dir = test_dir("persist_backend");
        let path = dir.join("sev.json");
        let (mut controller, mut draft, diagnostic) = SettingsController::open(path.clone());
        assert_eq!(diagnostic, None);
        draft.backend = Backend::Tsf;
        draft.enabled = false;
        draft.toggle_hotkey = "ctrl+shift+v".into();
        draft.add_exclusion("Code.EXE").unwrap();
        let saved = controller
            .commit(&draft, |config| {
                assert_eq!(config.backend, Backend::Tsf);
                Ok(())
            })
            .unwrap();
        assert_eq!(saved.backend, Backend::Tsf);
        assert_eq!(saved.toggle_hotkey.as_deref(), Some("Ctrl+Shift+V"));
        let on_disk = sev_config::load(&path).config;
        assert_eq!(on_disk.backend, Backend::Tsf);
        assert!(!on_disk.enabled);
        assert_eq!(on_disk.toggle_hotkey.as_deref(), Some("Ctrl+Shift+V"));
        assert_eq!(on_disk.excluded_apps, ["code.exe"]);
        let (reopened, draft, diagnostic) = SettingsController::open(path);
        assert_eq!(diagnostic, None);
        assert_eq!(reopened.config().backend, Backend::Tsf);
        assert_eq!(draft.backend, Backend::Tsf);
        assert_eq!(draft.toggle_hotkey, "Ctrl+Shift+V");
    }

    #[test]
    fn settings_commit_saves_before_applying_backend() {
        let dir = test_dir("save_then_apply");
        let path = dir.join("sev.json");
        let (mut controller, mut draft, _) = SettingsController::open(path.clone());
        let ops = FakeBackendOps {
            tip_enabled: true,
            ..Default::default()
        };
        let mut manager = BackendManager::new(ops);

        draft.backend = Backend::Hook;
        controller
            .commit(&draft, |config| {
                assert_eq!(sev_config::load(&path).config.backend, Backend::Hook);
                manager.apply(config).map_err(|err| err.to_string())
            })
            .unwrap();
        assert_eq!(manager.active(), Some(Backend::Hook));

        draft.backend = Backend::Tsf;
        controller
            .commit(&draft, |config| {
                assert_eq!(
                    sev_config::load(&path).config.backend,
                    Backend::Tsf,
                    "saved config must be on disk before backend apply"
                );
                manager.apply(config).map_err(|err| err.to_string())
            })
            .unwrap();
        assert_eq!(manager.active(), Some(Backend::Tsf));
    }

    #[test]
    fn settings_apply_failure_restores_previous_config() {
        let dir = test_dir("rollback_apply");
        let path = dir.join("sev.json");
        let (mut controller, mut draft, _) = SettingsController::open(path.clone());
        controller.commit(&draft, |_| Ok(())).unwrap();

        draft.backend = Backend::Tsf;
        draft.toggle_hotkey = "Alt+F8".into();
        let mut calls = 0;
        let error = controller
            .commit(&draft, |_| {
                calls += 1;
                if calls == 1 {
                    Err("hotkey is already registered by another application".into())
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
        assert!(matches!(error, SettingsError::Apply(_)));
        assert!(error.to_string().contains("already registered"));
        assert_eq!(calls, 2, "failed apply must re-apply previous config");
        assert_eq!(controller.config().backend, Backend::Hook);
        assert_eq!(controller.config().toggle_hotkey, None);
        let disk = sev_config::load(&path).config;
        assert_eq!(disk.backend, Backend::Hook);
        assert_eq!(disk.toggle_hotkey, None);
    }

    #[test]
    fn rollback_applies_previous_config_even_when_saving_previous_fails() {
        let dir = test_dir("rollback_save_fail");
        let path = dir.join("sev.json");
        let (mut controller, mut draft, _) = SettingsController::open(path.clone());
        controller.commit(&draft, |_| Ok(())).unwrap();
        draft.backend = Backend::Tsf;
        let mut configs = Vec::new();
        let error = controller
            .commit(&draft, |config| {
                configs.push(config.backend);
                if configs.len() == 1 {
                    // Corrupt the active config so the rollback save refuses to overwrite it.
                    fs::write(&path, b"{ corrupt").unwrap();
                    Err("new config rejected".into())
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
        assert_eq!(configs, [Backend::Tsf, Backend::Hook]);
        assert!(error.to_string().contains("new config rejected"));
        assert!(
            error
                .to_string()
                .contains("restoring previous config failed")
        );
        assert_eq!(controller.config().backend, Backend::Hook);
    }

    #[test]
    fn invalid_hotkey_is_rejected_before_save() {
        let dir = test_dir("invalid_hotkey_no_save");
        let path = dir.join("sev.json");
        let (mut controller, mut draft, _) = SettingsController::open(path.clone());
        draft.toggle_hotkey = "Ctrl+Ctrl+V".into();
        let called = RefCell::new(false);
        let error = controller
            .commit(&draft, |_| {
                *called.borrow_mut() = true;
                Ok(())
            })
            .unwrap_err();
        assert!(matches!(error, SettingsError::Hotkey(_)));
        assert!(!called.into_inner());
        assert!(!path.exists());
        assert_eq!(controller.config().backend, Backend::Hook);
    }

    #[test]
    fn corrupt_existing_config_is_preserved_and_commit_errors() {
        let dir = test_dir("corrupt_config");
        let path = dir.join("sev.json");
        fs::write(&path, b"{ corrupt").unwrap();
        let (mut controller, mut draft, diagnostic) = SettingsController::open(path.clone());
        assert!(diagnostic.is_some());
        draft.enabled = false;
        let error = controller.commit(&draft, |_| Ok(())).unwrap_err();
        assert!(matches!(error, SettingsError::Save(_)));
        assert_eq!(fs::read(&path).unwrap(), b"{ corrupt");
        assert!(controller.config().enabled);
    }

    #[test]
    fn missing_config_directory_save_error_preserves_previous_memory_config() {
        let dir = test_dir("missing_dir");
        let path = dir.join("missing").join("sev.json");
        let (mut controller, mut draft, _) = SettingsController::open(path);
        draft.enabled = false;
        let error = controller.commit(&draft, |_| Ok(())).unwrap_err();
        assert!(matches!(error, SettingsError::Save(_)));
        assert!(error.to_string().contains("sev.json"));
        assert!(controller.config().enabled);
    }

    #[test]
    fn toggle_hotkey_path_updates_config_and_restarts_hook_without_overlap() {
        let dir = test_dir("toggle_hook");
        let path = dir.join("sev.json");
        let (mut controller, mut draft, _) = SettingsController::open(path.clone());
        let ops = FakeBackendOps::default();
        let events = Rc::clone(&ops.events);
        let mut manager = BackendManager::new(ops);
        controller
            .commit(&draft, |config| {
                manager.apply(config).map_err(|err| err.to_string())
            })
            .unwrap();
        assert_eq!(manager.active(), Some(Backend::Hook));
        controller
            .toggle_enabled(&mut draft, |config| {
                manager.apply(config).map_err(|err| err.to_string())
            })
            .unwrap();
        assert!(!draft.enabled);
        assert!(!sev_config::load(&path).config.enabled);
        assert_eq!(manager.active(), None);
        controller
            .toggle_enabled(&mut draft, |config| {
                manager.apply(config).map_err(|err| err.to_string())
            })
            .unwrap();
        assert!(draft.enabled);
        assert!(sev_config::load(&path).config.enabled);
        assert_eq!(manager.active(), Some(Backend::Hook));
        assert_eq!(
            events.borrow().as_slice(),
            ["start_hook", "stop_hook", "start_hook"]
        );
    }

    #[test]
    fn toggle_hotkey_path_updates_config_and_stops_tsf_without_overlap() {
        let dir = test_dir("toggle_tsf");
        let path = dir.join("sev.json");
        let (mut controller, mut draft, _) = SettingsController::open(path.clone());
        draft.backend = Backend::Tsf;
        let ops = FakeBackendOps {
            tip_enabled: true,
            ..Default::default()
        };
        let events = Rc::clone(&ops.events);
        let mut manager = BackendManager::new(ops);
        controller
            .commit(&draft, |config| {
                manager.apply(config).map_err(|err| err.to_string())
            })
            .unwrap();
        assert_eq!(manager.active(), Some(Backend::Tsf));
        controller
            .toggle_enabled(&mut draft, |config| {
                manager.apply(config).map_err(|err| err.to_string())
            })
            .unwrap();
        assert!(!sev_config::load(&path).config.enabled);
        assert_eq!(manager.active(), None);
        controller
            .toggle_enabled(&mut draft, |config| {
                manager.apply(config).map_err(|err| err.to_string())
            })
            .unwrap();
        assert!(sev_config::load(&path).config.enabled);
        assert_eq!(manager.active(), Some(Backend::Tsf));
        assert_eq!(
            events.borrow().as_slice(),
            ["start_tsf", "stop_tsf", "start_tsf"]
        );
    }

    #[test]
    fn restart_elevated_available_uses_saved_backend_not_draft() {
        let dir = test_dir("restart_available");
        let path = dir.join("sev.json");
        let (mut controller, mut draft, _) = SettingsController::open(path);
        assert!(controller.restart_elevated_available());
        draft.backend = Backend::Tsf;
        assert!(
            controller.restart_elevated_available(),
            "unsaved draft must not gate restart"
        );
        controller.commit(&draft, |_| Ok(())).unwrap();
        assert!(!controller.restart_elevated_available());
        draft.backend = Backend::Hook;
        assert!(
            !controller.restart_elevated_available(),
            "unsaved draft must not enable restart"
        );
    }

    #[test]
    fn toggle_enabled_only_commits_saved_enabled_and_preserves_unsaved_draft() {
        let dir = test_dir("toggle_preserves_draft");
        let path = dir.join("sev.json");
        sev_config::save(
            &path,
            &Config {
                enabled: true,
                backend: Backend::Hook,
                input_method: InputMethod::Telex,
                excluded_apps: vec!["notepad.exe".into()],
                toggle_hotkey: Some("Ctrl+Shift+V".into()),
                toggle_method_hotkey: None,
                start_with_windows: false,
                z_clears_tone: true,
            },
        )
        .unwrap();
        let (mut controller, mut draft, _) = SettingsController::open(path.clone());
        draft.backend = Backend::Tsf;
        draft.toggle_hotkey = "Alt+F8".into();
        draft.excluded_apps = vec!["code.exe".into()];
        draft.new_exclusion = "vim.exe".into();

        let saved = controller
            .toggle_enabled(&mut draft, |config| {
                assert_eq!(config.backend, Backend::Hook);
                assert_eq!(config.toggle_hotkey.as_deref(), Some("Ctrl+Shift+V"));
                assert_eq!(config.excluded_apps, ["notepad.exe"]);
                assert!(!config.enabled);
                Ok(())
            })
            .unwrap();
        assert!(!saved.enabled);
        let disk = sev_config::load(&path).config;
        assert!(!disk.enabled);
        assert_eq!(disk.backend, Backend::Hook);
        assert_eq!(disk.toggle_hotkey.as_deref(), Some("Ctrl+Shift+V"));
        assert_eq!(disk.excluded_apps, ["notepad.exe"]);

        assert_eq!(draft.backend, Backend::Tsf);
        assert_eq!(draft.toggle_hotkey, "Alt+F8");
        assert_eq!(draft.excluded_apps, ["code.exe"]);
        assert_eq!(draft.new_exclusion, "vim.exe");
        assert!(!draft.enabled, "only enabled is mirrored into the draft");
    }

    #[test]
    fn method_hotkey_toggle_saves_only_method_and_preserves_other_draft_edits() {
        let dir = test_dir("method_hotkey_preserves_draft");
        let path = dir.join("sev.json");
        sev_config::save(
            &path,
            &Config {
                backend: Backend::Hook,
                input_method: InputMethod::Telex,
                toggle_hotkey: Some("Ctrl+Shift+V".into()),
                toggle_method_hotkey: Some("Alt+F8".into()),
                excluded_apps: vec!["notepad.exe".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let (mut controller, mut draft, _) = SettingsController::open(path.clone());
        draft.backend = Backend::Tsf;
        draft.toggle_hotkey = "Ctrl+Alt+Q".into();
        draft.toggle_method_hotkey = "F8".into();
        draft.excluded_apps = vec!["code.exe".into()];
        draft.new_exclusion = "vim.exe".into();

        let saved = controller
            .toggle_input_method(&mut draft, |config| {
                assert_eq!(config.input_method, InputMethod::Vni);
                assert_eq!(config.backend, Backend::Hook);
                assert_eq!(config.toggle_hotkey.as_deref(), Some("Ctrl+Shift+V"));
                assert_eq!(config.toggle_method_hotkey.as_deref(), Some("Alt+F8"));
                assert_eq!(config.excluded_apps, ["notepad.exe"]);
                Ok(())
            })
            .unwrap();
        assert_eq!(saved.input_method, InputMethod::Vni);
        assert_eq!(
            sev_config::load(&path).config.input_method,
            InputMethod::Vni
        );
        assert_eq!(draft.input_method, InputMethod::Vni);
        assert_eq!(draft.backend, Backend::Tsf);
        assert_eq!(draft.toggle_hotkey, "Ctrl+Alt+Q");
        assert_eq!(draft.toggle_method_hotkey, "F8");
        assert_eq!(draft.excluded_apps, ["code.exe"]);
        assert_eq!(draft.new_exclusion, "vim.exe");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn setting_method_preserves_unsaved_draft_edits() {
        let dir = test_dir("method_preserves_draft");
        let path = dir.join("sev.json");
        let (mut controller, mut draft, _) = SettingsController::open(path.clone());
        draft.backend = Backend::Tsf;
        draft.toggle_hotkey = "Alt+F8".into();
        draft.excluded_apps = vec!["code.exe".into()];

        let saved = controller
            .set_input_method(&mut draft, InputMethod::Vni, |_| Ok(()))
            .unwrap();
        assert_eq!(saved.input_method, InputMethod::Vni);
        assert_eq!(
            sev_config::load(&path).config.input_method,
            InputMethod::Vni
        );
        assert_eq!(draft.input_method, InputMethod::Vni);
        assert_eq!(draft.backend, Backend::Tsf);
        assert_eq!(draft.toggle_hotkey, "Alt+F8");
        assert_eq!(draft.excluded_apps, ["code.exe"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn method_hotkey_toggle_rolls_back_when_apply_fails() {
        let dir = test_dir("method_toggle_apply_failure");
        let path = dir.join("sev.json");
        let (mut controller, mut draft, _) = SettingsController::open(path.clone());
        draft.backend = Backend::Tsf;
        draft.toggle_hotkey = "Alt+F8".into();
        draft.excluded_apps = vec!["code.exe".into()];

        assert!(
            controller
                .toggle_input_method(&mut draft, |_| Err("hotkey conflict".to_owned()))
                .is_err()
        );
        assert_eq!(controller.config().input_method, InputMethod::Telex);
        assert_eq!(
            sev_config::load(&path).config.input_method,
            InputMethod::Telex
        );
        assert_eq!(draft.input_method, InputMethod::Telex);
        assert_eq!(draft.backend, Backend::Tsf);
        assert_eq!(draft.toggle_hotkey, "Alt+F8");
        assert_eq!(draft.excluded_apps, ["code.exe"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_configured_hotkey_is_diagnostic_and_clears_registration() {
        let api = RecordingHotkeyApi::default();
        let calls = Rc::clone(&api.calls);
        let mut controller = HotkeyController::new(api);
        controller.apply_configured(Some("Ctrl+Shift+V")).unwrap();
        assert!(!calls.borrow().is_empty());
        let diagnostic = controller
            .apply_configured(Some("Ctrl+Ctrl+V"))
            .unwrap()
            .expect("invalid saved hotkey must produce a diagnostic");
        assert!(diagnostic.contains("invalid"));
        assert!(diagnostic.contains("Ctrl+Ctrl+V"));
        assert_eq!(controller.current(), None);
        assert_eq!(
            calls.borrow().as_slice(),
            ["register:Ctrl+Shift+V", "unregister"]
        );
        assert!(controller.apply_configured(Some("")).unwrap().is_none());
        assert_eq!(
            calls.borrow().as_slice(),
            ["register:Ctrl+Shift+V", "unregister"],
            "empty/None stays unset without extra calls"
        );
    }

    #[test]
    fn tooltip_detail_surfaces_status_notice_when_no_error() {
        let config = Config {
            backend: Backend::Tsf,
            ..Default::default()
        };
        let notice = "TSF mode selected, but the S-EV keyboard (TIP) is not enabled.";
        let detail = tooltip_detail(None, Some(notice));
        assert_eq!(detail, Some(notice));
        let tooltip = tray_tooltip(&config, detail);
        assert!(tooltip.contains("TSF mode selected"));
        assert_eq!(tooltip_detail(Some("  "), Some("notice")), Some("notice"));
        assert_eq!(tooltip_detail(Some("error"), Some("notice")), Some("error"));
    }

    #[test]
    fn portable_config_resolves_beside_exe_from_another_working_directory() {
        let exe_dir = test_dir("portable_exe");
        let cwd_dir = test_dir("portable_cwd");
        let exe = exe_dir.join("sev-tray.exe");
        let path = resolve_config_path(&exe);
        assert_eq!(path, exe_dir.join("sev.json"));

        let previous = std::env::current_dir().unwrap();
        std::env::set_current_dir(&cwd_dir).unwrap();
        let relocated = resolve_config_path(&exe);
        let (mut controller, draft, _) = SettingsController::open(relocated.clone());
        controller.commit(&draft, |_| Ok(())).unwrap();
        std::env::set_current_dir(previous).unwrap();

        assert_eq!(relocated, exe_dir.join("sev.json"));
        assert!(exe_dir.join("sev.json").is_file());
        assert!(!cwd_dir.join("sev.json").exists());
        assert_eq!(Path::new(&relocated).parent(), Some(exe_dir.as_path()));
    }
}
