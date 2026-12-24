//! Locates EVKey's `setting.tree` for exclusion-list compatibility.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::core::PCWSTR;

const EVKEY_CLSID_KEY: &str =
    r"Software\Classes\CLSID\{0BAD015B-A9AA-41E4-B817-803DD9E81A2A}\InprocServer32";

fn registry_string(root: HKEY, subkey: &str) -> Option<String> {
    let wide: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
    let mut buffer = [0u16; 1024];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the subkey is NUL-terminated, the buffer is writable for `size` bytes,
    // and the default value name is requested with a null PCWSTR.
    let result = unsafe {
        RegGetValueW(
            root,
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            Some(&mut size),
        )
    };
    if result != ERROR_SUCCESS {
        return None;
    }
    let length = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..length]))
}

fn push_candidate(candidates: &mut Vec<PathBuf>, path: PathBuf) {
    if !candidates.iter().any(|existing| existing == &path) {
        candidates.push(path);
    }
}

/// Finds EVKey's `setting.tree` from environment overrides, its registered DLL path, and
/// standard install folders. Returns `None` when EVKey is not installed or the file is absent.
pub fn find_setting_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(explicit) = std::env::var("EVKEY_SETTING") {
        if !explicit.trim().is_empty() {
            push_candidate(&mut candidates, PathBuf::from(explicit));
        }
    }
    for variable in ["EVKEY_DIR", "EVKEY_PATH"] {
        if let Ok(directory) = std::env::var(variable) {
            if !directory.trim().is_empty() {
                push_candidate(&mut candidates, Path::new(&directory).join("setting.tree"));
            }
        }
    }
    if let Some(dll) = registry_string(HKEY_LOCAL_MACHINE, EVKEY_CLSID_KEY)
        .or_else(|| registry_string(HKEY_CURRENT_USER, EVKEY_CLSID_KEY))
    {
        if let Some(directory) = Path::new(&dll).parent() {
            push_candidate(&mut candidates, directory.join("setting.tree"));
        }
    }
    for variable in [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "LOCALAPPDATA",
        "APPDATA",
    ] {
        if let Ok(directory) = std::env::var(variable) {
            push_candidate(
                &mut candidates,
                Path::new(&directory).join("EVKey").join("setting.tree"),
            );
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(directory) = exe.parent() {
            push_candidate(&mut candidates, directory.join("setting.tree"));
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}
