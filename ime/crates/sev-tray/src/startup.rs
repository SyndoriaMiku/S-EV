//! Windows auto-start registration (current-user Run key).

use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_WRITE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW,
    RegSetValueExW,
};
use windows::core::PCWSTR;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "S-EV";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Command line stored in the Run key. `--silent` documents that startup is tray-only.
pub fn command_line(exe: &Path) -> String {
    format!("\"{}\" --silent", exe.display())
}

/// Adds or removes the current-user auto-start entry.
pub fn apply(enabled: bool, exe: &Path) -> Result<(), String> {
    let subkey = wide(RUN_KEY);
    let value = wide(RUN_VALUE);
    let mut key = windows::Win32::System::Registry::HKEY::default();
    // SAFETY: all strings are valid NUL-terminated UTF-16; the key is closed below.
    let created = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            PCWSTR::null(),
            windows::Win32::System::Registry::REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
    };
    if created != ERROR_SUCCESS {
        return Err(format!(
            "could not open Run key (Win32 error {})",
            created.0
        ));
    }
    let result = if enabled {
        let command = wide(&command_line(exe));
        let bytes =
            unsafe { std::slice::from_raw_parts(command.as_ptr().cast::<u8>(), command.len() * 2) };
        let written =
            unsafe { RegSetValueExW(key, PCWSTR(value.as_ptr()), None, REG_SZ, Some(bytes)) };
        if written == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!(
                "could not save auto-start (Win32 error {})",
                written.0
            ))
        }
    } else {
        let deleted = unsafe { RegDeleteValueW(key, PCWSTR(value.as_ptr())) };
        if deleted == ERROR_SUCCESS || deleted == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!(
                "could not remove auto-start (Win32 error {})",
                deleted.0
            ))
        }
    };
    // SAFETY: key came from a successful RegCreateKeyExW above.
    let _ = unsafe { RegCloseKey(key) };
    result
}

#[cfg(test)]
mod tests {
    use super::command_line;
    use std::path::Path;

    #[test]
    fn command_line_quotes_the_exe_and_adds_silent() {
        let exe = Path::new(r"C:\Tools\S-EV final\sev-tray.exe");
        assert_eq!(
            command_line(exe),
            "\"C:\\Tools\\S-EV final\\sev-tray.exe\" --silent"
        );
    }
}
