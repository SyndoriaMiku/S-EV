//! Explicit elevated TSF registration/unregistration for the tray UI.

use std::fmt;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, GetLastError, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{PCSTR, PCWSTR};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TsfAdminAction {
    Register,
    Unregister,
}

impl TsfAdminAction {
    pub fn flag(self) -> &'static str {
        match self {
            Self::Register => "--tsf-register",
            Self::Unregister => "--tsf-unregister",
        }
    }

    pub fn parse_arg(arg: &str) -> Option<Self> {
        match arg {
            "--tsf-register" => Some(Self::Register),
            "--tsf-unregister" => Some(Self::Unregister),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TsfState {
    pub registered: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TsfAdminError {
    InvalidExe(PathBuf),
    Cancelled,
    LaunchFailed(u32),
    Timeout,
    HelperFailed(u32),
    MissingDll(PathBuf),
    LoadDll(String),
    MissingExport(&'static str),
    ComInit(i32),
    DllCall(i32),
}

impl fmt::Display for TsfAdminError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidExe(path) => write!(
                f,
                "only sev-tray.exe can run TSF admin helpers: {}",
                path.display()
            ),
            Self::Cancelled => f.write_str("TSF administration was cancelled in the UAC prompt"),
            Self::LaunchFailed(code) => write!(
                f,
                "TSF administrator helper could not start (Win32 error {code})"
            ),
            Self::Timeout => f.write_str("TSF administrator helper timed out"),
            Self::HelperFailed(code) => {
                write!(f, "TSF administrator helper failed (exit code {code})")
            }
            Self::MissingDll(path) => write!(
                f,
                "sev_tsf.dll was not found beside sev-tray.exe: {}",
                path.display()
            ),
            Self::LoadDll(message) => write!(f, "could not load sev_tsf.dll: {message}"),
            Self::MissingExport(name) => write!(f, "sev_tsf.dll does not export {name}"),
            Self::ComInit(code) => write!(
                f,
                "COM initialization failed before TSF helper call (HRESULT 0x{:08X})",
                *code as u32
            ),
            Self::DllCall(code) => {
                write!(f, "TSF DLL call failed (HRESULT 0x{:08X})", *code as u32)
            }
        }
    }
}

impl std::error::Error for TsfAdminError {}

pub trait TsfAdminOps {
    fn state(&mut self) -> TsfState;
    fn run_elevated(&mut self, action: TsfAdminAction) -> Result<(), TsfAdminError>;
}

pub fn state_label(state: TsfState) -> &'static str {
    match (state.registered, state.enabled) {
        (false, _) => "not registered",
        (true, false) => "registered, not enabled in Windows keyboard settings",
        (true, true) => "registered and enabled in Windows keyboard settings",
    }
}

pub fn success_message(action: TsfAdminAction, state: TsfState) -> String {
    match action {
        TsfAdminAction::Register if state.registered => {
            "TSF registered. Open Windows keyboard settings, add/enable S-EV Vietnamese under English (United States), then switch to S-EV."
                .to_owned()
        }
        TsfAdminAction::Register => {
            "TSF registration command finished, but the S-EV TSF registration was not detected. Check that sev_tsf.dll is beside sev-tray.exe and try again."
                .to_owned()
        }
        TsfAdminAction::Unregister if !state.registered => {
            "TSF unregistered. Close or restart apps that loaded S-EV; if S-EV is still active in a running app, switch away from it or restart Windows."
                .to_owned()
        }
        TsfAdminAction::Unregister => {
            "TSF unregistration command finished, but the S-EV TSF registration still appears present. Re-run unregistration elevated and check for errors."
                .to_owned()
        }
    }
}

pub fn perform_action<O: TsfAdminOps>(
    ops: &mut O,
    action: TsfAdminAction,
) -> Result<String, String> {
    ops.run_elevated(action)
        .map_err(|error| error.to_string())?;
    Ok(success_message(action, ops.state()))
}

pub fn sibling_dll_path(exe: &Path) -> PathBuf {
    exe.with_file_name("sev_tsf.dll")
}

pub struct SystemTsfAdmin {
    exe: PathBuf,
}

impl SystemTsfAdmin {
    pub fn new(exe: PathBuf) -> Self {
        Self { exe }
    }
}

impl TsfAdminOps for SystemTsfAdmin {
    fn state(&mut self) -> TsfState {
        TsfState {
            registered: sev_tsf::tip_registered(),
            enabled: sev_tsf::tip_enabled(),
        }
    }

    fn run_elevated(&mut self, action: TsfAdminAction) -> Result<(), TsfAdminError> {
        if !self
            .exe
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("sev-tray.exe"))
        {
            return Err(TsfAdminError::InvalidExe(self.exe.clone()));
        }
        let file: Vec<u16> = self.exe.as_os_str().encode_wide().chain(Some(0)).collect();
        let verb: Vec<u16> = "runas\0".encode_utf16().collect();
        let parameters: Vec<u16> = action.flag().encode_utf16().chain(Some(0)).collect();
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(parameters.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        // SAFETY: all UTF-16 strings outlive the call and `info` is fully initialized.
        if let Err(error) = unsafe { ShellExecuteExW(&mut info) } {
            let code = error.code().0 as u32;
            return Err(if code == 1223 {
                TsfAdminError::Cancelled
            } else {
                TsfAdminError::LaunchFailed(code)
            });
        }
        let process = info.hProcess;
        if process.0.is_null() {
            // SAFETY: reads the calling thread's last error code.
            return Err(TsfAdminError::LaunchFailed(unsafe { GetLastError() }.0));
        }
        // SAFETY: `process` is an owned handle from ShellExecuteExW.
        let wait = unsafe { WaitForSingleObject(process, 120_000) };
        if wait != WAIT_OBJECT_0 {
            // SAFETY: closes the handle we own.
            let _ = unsafe { CloseHandle(process) };
            return Err(if wait == WAIT_TIMEOUT {
                TsfAdminError::Timeout
            } else {
                // SAFETY: reads the calling thread's last error code.
                TsfAdminError::LaunchFailed(unsafe { GetLastError() }.0)
            });
        }
        let mut exit_code = 0u32;
        // SAFETY: `process` is valid and `exit_code` is writable.
        let read = unsafe { GetExitCodeProcess(process, &mut exit_code) };
        // SAFETY: closes the handle we own.
        let _ = unsafe { CloseHandle(process) };
        read.map_err(|error| TsfAdminError::LaunchFailed(error.code().0 as u32))?;
        if exit_code == 0 {
            Ok(())
        } else {
            Err(TsfAdminError::HelperFailed(exit_code))
        }
    }
}

pub fn run_tsf_helper(action: TsfAdminAction) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("could not locate sev-tray.exe: {error}"))?;
    let dll = sibling_dll_path(&exe);
    if !dll.is_file() {
        return Err(TsfAdminError::MissingDll(dll).to_string());
    }
    let wide: Vec<u16> = dll.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: the DLL path is NUL-terminated and lives for the call.
    let module = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }.map_err(|error| {
        TsfAdminError::LoadDll(format!("{}: {error}", dll.display())).to_string()
    })?;
    let export_name = match action {
        TsfAdminAction::Register => "DllRegisterServer",
        TsfAdminAction::Unregister => "DllUnregisterServer",
    };
    let mut export_bytes = export_name.as_bytes().to_vec();
    export_bytes.push(0);
    // SAFETY: module is loaded and export_bytes is a NUL-terminated ANSI name.
    let function = unsafe { GetProcAddress(module, PCSTR(export_bytes.as_ptr())) };
    let Some(function) = function else {
        // SAFETY: unloads the module we loaded.
        let _ = unsafe { FreeLibrary(module) };
        return Err(TsfAdminError::MissingExport(export_name).to_string());
    };
    // DllRegisterServer/DllUnregisterServer use TSF COM objects, so COM must be initialized
    // on this helper thread just as regsvr32 does before calling the DLL export.
    // SAFETY: paired with CoUninitialize below when successful.
    let com_initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if com_initialized.is_err() {
        // SAFETY: unloads the module we loaded.
        let _ = unsafe { FreeLibrary(module) };
        return Err(TsfAdminError::ComInit(com_initialized.0).to_string());
    }
    // SAFETY: the export has the standard `HRESULT (STDAPICALLTYPE *)()` signature.
    // Read as HRESULT (i32): a negative HRESULT zero-extended into the isize return value
    // would otherwise look positive on x64.
    let hr = unsafe { function() } as i32;
    // SAFETY: balances the successful CoInitializeEx above on this thread.
    unsafe { CoUninitialize() };
    // SAFETY: unloads the module we loaded.
    let _ = unsafe { FreeLibrary(module) };
    if hr >= 0 {
        Ok(())
    } else {
        Err(TsfAdminError::DllCall(hr).to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;

    use super::{
        TsfAdminAction, TsfAdminError, TsfAdminOps, TsfState, perform_action, sibling_dll_path,
        state_label, success_message,
    };

    struct FakeOps {
        state: TsfState,
        result: Result<(), TsfAdminError>,
        log: Rc<RefCell<Vec<String>>>,
    }

    impl TsfAdminOps for FakeOps {
        fn state(&mut self) -> TsfState {
            self.log.borrow_mut().push("state".to_owned());
            self.state
        }

        fn run_elevated(&mut self, action: TsfAdminAction) -> Result<(), TsfAdminError> {
            self.log.borrow_mut().push(action.flag().to_owned());
            self.result.clone()
        }
    }

    #[test]
    fn action_flags_round_trip() {
        assert_eq!(TsfAdminAction::Register.flag(), "--tsf-register");
        assert_eq!(TsfAdminAction::Unregister.flag(), "--tsf-unregister");
        assert_eq!(
            TsfAdminAction::parse_arg("--tsf-register"),
            Some(TsfAdminAction::Register)
        );
        assert_eq!(
            TsfAdminAction::parse_arg("--tsf-unregister"),
            Some(TsfAdminAction::Unregister)
        );
        assert_eq!(TsfAdminAction::parse_arg("--other"), None);
    }

    #[test]
    fn state_labels_cover_registration_and_enablement() {
        assert_eq!(state_label(TsfState::default()), "not registered");
        assert_eq!(
            state_label(TsfState {
                registered: true,
                enabled: false
            }),
            "registered, not enabled in Windows keyboard settings"
        );
        assert_eq!(
            state_label(TsfState {
                registered: true,
                enabled: true
            }),
            "registered and enabled in Windows keyboard settings"
        );
    }

    #[test]
    fn register_success_requires_detected_registration() {
        let registered = success_message(
            TsfAdminAction::Register,
            TsfState {
                registered: true,
                enabled: false,
            },
        );
        assert!(registered.contains("registered"));
        assert!(registered.contains("Windows keyboard settings"));

        let missing = success_message(TsfAdminAction::Register, TsfState::default());
        assert!(missing.contains("not detected"));
    }

    #[test]
    fn unregister_success_requires_absent_registration() {
        let removed = success_message(TsfAdminAction::Unregister, TsfState::default());
        assert!(removed.contains("unregistered"));

        let still_there = success_message(
            TsfAdminAction::Unregister,
            TsfState {
                registered: true,
                enabled: false,
            },
        );
        assert!(still_there.contains("still appears present"));
    }

    #[test]
    fn perform_action_runs_then_refreshes_state_and_returns_message() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut ops = FakeOps {
            state: TsfState {
                registered: true,
                enabled: false,
            },
            result: Ok(()),
            log: Rc::clone(&log),
        };
        let message = perform_action(&mut ops, TsfAdminAction::Register).unwrap();
        assert!(message.contains("registered"));
        assert_eq!(*log.borrow(), vec!["--tsf-register", "state"]);
    }

    #[test]
    fn perform_action_propagates_cancel_error() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut ops = FakeOps {
            state: TsfState::default(),
            result: Err(TsfAdminError::Cancelled),
            log: Rc::clone(&log),
        };
        let error = perform_action(&mut ops, TsfAdminAction::Unregister).unwrap_err();
        assert!(error.contains("cancelled"));
        assert_eq!(*log.borrow(), vec!["--tsf-unregister"]);
    }

    #[test]
    fn sibling_dll_is_next_to_exe() {
        assert_eq!(
            sibling_dll_path(Path::new(r"C:\Tools\S-EV\sev-tray.exe")),
            Path::new(r"C:\Tools\S-EV\sev_tsf.dll")
        );
    }

    #[test]
    fn error_messages_name_the_operation_and_code() {
        let error = TsfAdminError::DllCall(0x8007_0005u32 as i32);
        assert!(error.to_string().contains("0x80070005"));
        let missing =
            TsfAdminError::MissingDll(Path::new(r"C:\Tools\S-EV\sev_tsf.dll").to_path_buf());
        assert!(missing.to_string().contains("sev_tsf.dll"));
    }
}
