//! Hook backend: low-level keyboard and mouse hooks that drive the Telex engine, plus the
//! explicit `runas` relaunch helper for the tray.

use std::fmt;
use std::path::{Path, PathBuf};

pub mod edit_diff;
pub mod hook_thread;
pub mod input;

pub use edit_diff::{Edit, edit_diff};
pub use hook_thread::{HookController, HookError};
pub use input::{Engine, KeyEvent, MAX_WORD_CHARS, Origin, Step, decide_key, origin_of};

/// Shell verb for an explicitly user-requested elevated relaunch.
pub const RUNAS_VERB: &str = "runas";
/// Only the tray executable may be relaunched elevated.
pub const TRAY_EXE_NAME: &str = "sev-tray.exe";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElevationRequest {
    pub verb: &'static str,
    pub exe: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElevationError {
    NotTrayExe(PathBuf),
    Cancelled,
    Failed(u32),
}

impl ElevationError {
    /// Maps a Win32 error code; UAC cancellation (`ERROR_CANCELLED` = 1223) stays distinct.
    pub fn from_win32(code: u32) -> Self {
        if code == 1223 {
            Self::Cancelled
        } else {
            Self::Failed(code)
        }
    }
}

impl fmt::Display for ElevationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotTrayExe(path) => write!(
                f,
                "only {TRAY_EXE_NAME} can be relaunched elevated: {}",
                path.display()
            ),
            Self::Cancelled => f.write_str("elevated relaunch was cancelled in the UAC prompt"),
            Self::Failed(code) => write!(f, "elevated relaunch failed (Win32 error {code})"),
        }
    }
}

impl std::error::Error for ElevationError {}

/// Validates that `exe` is `sev-tray.exe` and prepares the `runas` request. Pure: launches nothing.
pub fn elevation_request(exe: &Path) -> Result<ElevationRequest, ElevationError> {
    hook_thread::elevation_request(exe)
}

/// Relaunches `exe` elevated with the `runas` verb. Call only from an explicit user choice;
/// cancellation returns `ElevationError::Cancelled` and leaves the current process running.
pub fn relaunch_elevated(exe: &Path) -> Result<(), ElevationError> {
    hook_thread::relaunch_elevated(exe)
}
