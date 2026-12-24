//! Tray single-instance guard and explicit elevated-restart handoff.

use std::path::Path;

use sev_hook::ElevationError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlreadyRunning;

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("another S-EV tray instance is already running")
    }
}

impl std::error::Error for AlreadyRunning {}

/// Shared/exclusive instance ownership. The Windows backend holds a named mutex; tests use a
/// fake backed by an `AtomicBool`.
pub trait InstanceBackend {
    fn try_acquire(&mut self) -> Result<(), AlreadyRunning>;
    fn release(&mut self);
}

pub struct SingleInstance<B: InstanceBackend> {
    backend: B,
    held: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartOutcome {
    /// The elevated process was launched; this process must exit so it does not duplicate it.
    Launched,
    /// The request was cancelled or failed; the guard was reacquired and this process stays alive.
    StayedAlive { message: String },
    /// The guard could not be reacquired after a failed launch.
    Failed { message: String },
}

impl<B: InstanceBackend> SingleInstance<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            held: false,
        }
    }

    pub fn is_held(&self) -> bool {
        self.held
    }

    pub fn acquire(&mut self) -> Result<(), AlreadyRunning> {
        if self.held {
            return Ok(());
        }
        self.backend.try_acquire()?;
        self.held = true;
        Ok(())
    }

    pub fn acquire_or_message(&mut self) -> Result<(), String> {
        self.acquire()
            .map_err(|error| format!("S-EV tray could not start: {error}"))
    }

    pub fn release(&mut self) {
        if self.held {
            self.backend.release();
            self.held = false;
        }
    }

    pub fn restart_elevated<F>(&mut self, exe: &Path, launch: F) -> RestartOutcome
    where
        F: FnOnce(&Path) -> Result<(), ElevationError>,
    {
        if !self.held {
            return RestartOutcome::Failed {
                message: "cannot restart elevated because this process does not own the single-instance guard"
                    .to_owned(),
            };
        }
        if let Err(error) = sev_hook::elevation_request(exe) {
            return RestartOutcome::Failed {
                message: error.to_string(),
            };
        }
        self.release();
        match launch(exe) {
            Ok(()) => RestartOutcome::Launched,
            Err(error) => {
                let base = match error {
                    ElevationError::Cancelled => {
                        "Administrator restart was cancelled. S-EV is still running without Administrator privileges."
                            .to_owned()
                    }
                    other => format!(
                        "{other}. S-EV is still running without Administrator privileges."
                    ),
                };
                match self.acquire() {
                    Ok(()) => RestartOutcome::StayedAlive { message: base },
                    Err(_) => RestartOutcome::Failed {
                        message: format!(
                            "{base} Another S-EV instance took over while restarting."
                        ),
                    },
                }
            }
        }
    }
}

impl<B: InstanceBackend> Drop for SingleInstance<B> {
    fn drop(&mut self) {
        self.release();
    }
}

pub struct WindowsInstanceBackend {
    handle: Option<windows::Win32::Foundation::HANDLE>,
}

impl WindowsInstanceBackend {
    pub const MUTEX_NAME: &'static str = "Local\\S-EV-tray-single-instance";

    pub fn new() -> Self {
        Self { handle: None }
    }
}

impl Default for WindowsInstanceBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl InstanceBackend for WindowsInstanceBackend {
    fn try_acquire(&mut self) -> Result<(), AlreadyRunning> {
        use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
        use windows::Win32::System::Threading::CreateMutexW;
        use windows::core::PCWSTR;

        if self.handle.is_some() {
            return Err(AlreadyRunning);
        }
        let name: Vec<u16> = Self::MUTEX_NAME.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `name` is a valid null-terminated UTF-16 string for the duration of the call.
        let handle = match unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) } {
            Ok(handle) => handle,
            // Access denied is what an ordinary tray sees when an elevated tray already owns the
            // mutex with a higher integrity label; any failure must not create a duplicate.
            Err(_) => return Err(AlreadyRunning),
        };
        // SAFETY: reads the calling thread's last error immediately after CreateMutexW.
        let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if already_exists {
            // SAFETY: `handle` was just returned by CreateMutexW and is not stored elsewhere.
            let _ = unsafe { CloseHandle(handle) };
            return Err(AlreadyRunning);
        }
        self.handle = Some(handle);
        Ok(())
    }

    fn release(&mut self) {
        if let Some(handle) = self.handle.take() {
            // SAFETY: `handle` is owned by this backend and closed exactly once.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
        }
    }
}

pub type TrayInstance = SingleInstance<WindowsInstanceBackend>;

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::Path;
    use std::rc::Rc;

    use sev_hook::ElevationError;

    use super::{
        AlreadyRunning, InstanceBackend, RestartOutcome, SingleInstance, WindowsInstanceBackend,
    };

    struct FakeBackend {
        held: Rc<Cell<bool>>,
        fail_acquire: Rc<Cell<bool>>,
        calls: Rc<Cell<usize>>,
    }

    impl FakeBackend {
        #[allow(clippy::type_complexity)]
        fn new() -> (Self, Rc<Cell<bool>>, Rc<Cell<bool>>, Rc<Cell<usize>>) {
            let held = Rc::new(Cell::new(false));
            let fail = Rc::new(Cell::new(false));
            let calls = Rc::new(Cell::new(0));
            (
                Self {
                    held: Rc::clone(&held),
                    fail_acquire: Rc::clone(&fail),
                    calls: Rc::clone(&calls),
                },
                held,
                fail,
                calls,
            )
        }
    }

    impl InstanceBackend for FakeBackend {
        fn try_acquire(&mut self) -> Result<(), AlreadyRunning> {
            self.calls.set(self.calls.get() + 1);
            if self.fail_acquire.get() || self.held.get() {
                return Err(AlreadyRunning);
            }
            self.held.set(true);
            Ok(())
        }

        fn release(&mut self) {
            assert!(self.held.get(), "releasing unheld fake instance");
            self.held.set(false);
        }
    }

    fn exe() -> std::path::PathBuf {
        std::env::temp_dir().join("sev-tray.exe")
    }

    #[test]
    fn second_instance_is_rejected_until_first_releases() {
        let (backend, held, _, _) = FakeBackend::new();
        let mut first = SingleInstance::new(backend);
        first.acquire().unwrap();
        let other = FakeBackend {
            held: Rc::clone(&held),
            fail_acquire: Rc::new(Cell::new(false)),
            calls: Rc::new(Cell::new(0)),
        };
        let mut second = SingleInstance::new(other);
        assert!(second.acquire().is_err());
        assert!(first.is_held());
        first.release();
        assert!(!held.get());
        second.acquire().unwrap();
        assert!(second.is_held());
    }

    #[test]
    fn dropping_releases_the_instance_guard() {
        let (backend, held, _, _) = FakeBackend::new();
        {
            let mut instance = SingleInstance::new(backend);
            instance.acquire().unwrap();
            assert!(held.get());
        }
        assert!(!held.get());
    }

    #[test]
    fn acquire_or_message_reports_second_instance_instead_of_silent_success() {
        let (backend, _, fail, _) = FakeBackend::new();
        fail.set(true);
        let mut instance = SingleInstance::new(backend);
        let error = instance.acquire_or_message().unwrap_err();
        assert!(error.contains("another S-EV tray instance is already running"));
        assert!(!instance.is_held());
    }

    #[test]
    fn restart_is_refused_when_guard_is_not_held() {
        let (backend, _, _, _) = FakeBackend::new();
        let mut instance = SingleInstance::new(backend);
        let launched = Cell::new(false);
        let outcome = instance.restart_elevated(&exe(), |_| {
            launched.set(true);
            Ok(())
        });
        match outcome {
            RestartOutcome::Failed { message } => {
                assert!(message.contains("single-instance guard"));
                assert!(message.contains("cannot restart"));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(!launched.get());
        assert!(!instance.is_held());
    }

    #[test]
    fn restart_releases_guard_before_launching_and_exits_after_success() {
        let (backend, held, _, _) = FakeBackend::new();
        let mut instance = SingleInstance::new(backend);
        instance.acquire().unwrap();
        let outcome = instance.restart_elevated(&exe(), |path| {
            assert_eq!(path, exe().as_path());
            assert!(!held.get(), "guard must be released before runas launch");
            Ok(())
        });
        assert_eq!(outcome, RestartOutcome::Launched);
        assert!(!instance.is_held());
        assert!(
            !held.get(),
            "elevated process can acquire after successful launch"
        );
    }

    #[test]
    fn uac_cancellation_reacquires_guard_and_keeps_ordinary_tray_alive() {
        let (backend, held, _, calls) = FakeBackend::new();
        let mut instance = SingleInstance::new(backend);
        instance.acquire().unwrap();
        assert_eq!(calls.get(), 1);
        let outcome = instance.restart_elevated(&exe(), |_| {
            assert!(!held.get());
            Err(ElevationError::Cancelled)
        });
        match outcome {
            RestartOutcome::StayedAlive { message } => {
                assert!(message.contains("cancelled"));
                assert!(message.contains("still running"));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(instance.is_held());
        assert!(held.get());
        assert_eq!(calls.get(), 2, "guard reacquired after cancellation");
    }

    #[test]
    fn non_cancel_launch_error_also_reacquires_guard_and_reports_clear_message() {
        let (backend, held, _, _) = FakeBackend::new();
        let mut instance = SingleInstance::new(backend);
        instance.acquire().unwrap();
        let outcome = instance.restart_elevated(&exe(), |_| Err(ElevationError::Failed(5)));
        match outcome {
            RestartOutcome::StayedAlive { message } => {
                assert!(message.contains("Win32 error 5"));
                assert!(message.contains("still running"));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(instance.is_held());
        assert!(held.get());
    }

    #[test]
    fn reacquire_failure_reports_that_another_instance_took_over() {
        let (backend, held, fail, _) = FakeBackend::new();
        let mut instance = SingleInstance::new(backend);
        instance.acquire().unwrap();
        let outcome = instance.restart_elevated(&exe(), |_| {
            fail.set(true);
            Err(ElevationError::Cancelled)
        });
        match outcome {
            RestartOutcome::Failed { message } => {
                assert!(message.contains("cancelled"));
                assert!(message.contains("Another S-EV instance"));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(!instance.is_held());
        assert!(!held.get());
    }

    #[test]
    fn invalid_exe_is_rejected_before_guard_release_or_launch() {
        let (backend, held, _, _) = FakeBackend::new();
        let mut instance = SingleInstance::new(backend);
        instance.acquire().unwrap();
        let launched = Cell::new(false);
        let outcome = instance.restart_elevated(Path::new("notepad.exe"), |_| {
            launched.set(true);
            Ok(())
        });
        assert!(matches!(outcome, RestartOutcome::Failed { .. }));
        assert!(!launched.get());
        assert!(instance.is_held());
        assert!(held.get());
    }

    #[test]
    fn windows_mutex_name_is_session_local_and_tray_specific() {
        assert!(WindowsInstanceBackend::MUTEX_NAME.starts_with("Local\\"));
        assert!(WindowsInstanceBackend::MUTEX_NAME.contains("S-EV-tray"));
    }
}
