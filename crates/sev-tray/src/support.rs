use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sev_config::Config;

static NEXT_BUNDLE_ID: AtomicU64 = AtomicU64::new(0);

use crate::tsf_admin::TsfState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsSummary {
    pub version: String,
    pub build: String,
    pub architecture: String,
}

pub fn report(
    config: &Config,
    tsf: TsfState,
    error: Option<&str>,
    status: Option<&str>,
    os: &OsSummary,
) -> String {
    format!(
        "S-EV support report\n\
         app_version: {}\n\
         os_version: {}\n\
         os_build: {}\n\
         architecture: {}\n\
         backend: {}\n\
         input_method: {}\n\
         enabled: {}\n\
         toggle_hotkey_configured: {}\n\
         toggle_method_hotkey_configured: {}\n\
         tsf_registered: {}\n\
         tsf_enabled: {}\n\
         error: {}\n\
         status: {}\n",
        env!("CARGO_PKG_VERSION"),
        sanitize_field(&os.version),
        sanitize_field(&os.build),
        sanitize_field(&os.architecture),
        match config.backend {
            sev_config::Backend::Hook => "hook",
            sev_config::Backend::Tsf => "tsf",
        },
        match config.input_method {
            sev_config::InputMethod::Telex => "telex",
            sev_config::InputMethod::Vni => "vni",
        },
        config.enabled,
        config.toggle_hotkey.is_some(),
        config.toggle_method_hotkey.is_some(),
        tsf.registered,
        tsf.enabled,
        error
            .map(sanitize_field)
            .unwrap_or_else(|| "none".to_owned()),
        status
            .map(sanitize_field)
            .unwrap_or_else(|| "none".to_owned()),
    )
}

fn sanitize_field(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    if lower.contains("hotkey") {
        return "hotkey-related error (details redacted)".to_owned();
    }
    if lower.contains("invalid excluded app name") {
        return "invalid app exclusion (details redacted)".to_owned();
    }
    if value.starts_with("Đã chọn ") {
        return "Đã chọn ứng dụng để loại trừ.".to_owned();
    }
    let end = value
        .char_indices()
        .find_map(|(index, _ch)| {
            let bytes = value.as_bytes();
            let windows_drive = index + 2 < bytes.len()
                && bytes[index].is_ascii_alphabetic()
                && bytes[index + 1] == b':'
                && matches!(bytes[index + 2], b'\\' | b'/');
            let unc_path = value[index..].starts_with(r"\\");
            (windows_drive || unc_path).then_some(index)
        })
        .unwrap_or(value.len());
    value[..end]
        .split_whitespace()
        .filter(|word| {
            let lower = word.to_ascii_lowercase();
            if lower.contains(".exe") {
                return false;
            }
            let parts: Vec<_> = word.split('+').collect();
            !(parts.len() > 1
                && matches!(
                    parts[0]
                        .trim_end_matches([':', ',', ';', '.', ')', ']'])
                        .to_ascii_lowercase()
                        .as_str(),
                    "ctrl" | "control" | "alt" | "shift" | "win" | "windows"
                ))
        })
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|ch| !ch.is_control())
        .take(512)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn ps_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

fn registry_string(name: &str) -> Option<String> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
    };
    use windows::core::{PCWSTR, w};

    let value: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut buffer = vec![0u16; 512];
    let mut bytes = (buffer.len() * std::mem::size_of::<u16>()) as u32;
    // SAFETY: NUL-terminated static subkey and live value/buffer pointers remain valid for the call.
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if result != ERROR_SUCCESS {
        return None;
    }
    let length = (bytes as usize / std::mem::size_of::<u16>()).min(buffer.len());
    Some(
        String::from_utf16_lossy(&buffer[..length])
            .trim_end_matches('\0')
            .to_owned(),
    )
}

fn os_summary() -> Result<OsSummary, String> {
    let build = registry_string("CurrentBuildNumber")
        .or_else(|| registry_string("CurrentBuild"))
        .ok_or_else(|| "Không đọc được build Windows từ registry.".to_owned())?;
    let build_number = build.parse::<u32>().unwrap_or_default();
    let product = registry_string("ProductName").unwrap_or_else(|| "Windows".to_owned());
    let edition = product
        .strip_prefix("Windows 10")
        .or_else(|| product.strip_prefix("Windows 11"))
        .unwrap_or(&product)
        .trim();
    let release = registry_string("DisplayVersion")
        .or_else(|| registry_string("ReleaseId"))
        .unwrap_or_default();
    let windows_name = if build_number >= 22_000 {
        "Windows 11"
    } else {
        "Windows 10"
    };
    Ok(OsSummary {
        version: [windows_name, edition, release.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        build,
        architecture: std::env::consts::ARCH.to_owned(),
    })
}

pub fn create_bundle(exe: &Path, report: &str) -> Result<PathBuf, String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let parent = exe
        .parent()
        .ok_or_else(|| "Không xác định được thư mục sev-tray.exe.".to_owned())?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| format!("Không lấy được thời gian hệ thống: {error}"))?
        .as_millis();
    let bundle_id = NEXT_BUNDLE_ID.fetch_add(1, Ordering::Relaxed);
    let archive = parent.join(format!(
        "S-EV-support-{timestamp}-{}-{bundle_id}.zip",
        std::process::id()
    ));
    let temp_dir = std::env::temp_dir().join(format!(
        "sev-support-{}-{timestamp}-{bundle_id}",
        std::process::id()
    ));
    std::fs::create_dir(&temp_dir)
        .map_err(|error| format!("Không tạo được thư mục tạm: {error}"))?;
    let report_path = temp_dir.join("support-report.txt");
    let staged_zip = temp_dir.join("support-report.zip");
    let result = (|| {
        std::fs::write(&report_path, report)
            .map_err(|error| format!("Không ghi được báo cáo: {error}"))?;
        let script = format!(
            "Compress-Archive -LiteralPath {} -DestinationPath {} -CompressionLevel Optimal -Force",
            ps_quote(&report_path),
            ps_quote(&staged_zip)
        );
        let output = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|error| format!("Không chạy được trình nén gói hỗ trợ: {error}"))?;
        if !output.status.success()
            || !staged_zip.is_file()
            || staged_zip.metadata().map_or(true, |m| m.len() == 0)
        {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(if detail.is_empty() {
                "Không tạo được file ZIP hỗ trợ.".to_owned()
            } else {
                format!("Không tạo được file ZIP hỗ trợ: {detail}")
            });
        }
        std::fs::rename(&staged_zip, &archive)
            .map_err(|error| format!("Không lưu được file ZIP hỗ trợ: {error}"))?;
        Ok(archive.clone())
    })();
    let _ = std::fs::remove_dir_all(&temp_dir);
    result
}

pub fn open_bundle_folder(bundle: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let parent = bundle
        .parent()
        .ok_or_else(|| "Không xác định được thư mục gói hỗ trợ.".to_owned())?;
    Command::new("explorer.exe")
        .arg(parent)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Đã tạo gói hỗ trợ nhưng không mở được Explorer: {error}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleResult {
    pub path: PathBuf,
    pub folder_opened: bool,
}

pub fn run(
    exe: &Path,
    config: &Config,
    tsf: TsfState,
    error: Option<&str>,
    status: Option<&str>,
) -> Result<BundleResult, String> {
    let os = os_summary()?;
    let report = report(config, tsf, error, status, &os);
    let path = create_bundle(exe, &report)?;
    let folder_opened = open_bundle_folder(&path).is_ok();
    Ok(BundleResult {
        path,
        folder_opened,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sev_config::{Backend, InputMethod};

    #[test]
    fn os_summary_reports_actual_windows_10_or_11_build_not_compatibility_version() {
        let summary = os_summary().unwrap();
        assert!(
            summary.version.starts_with("Windows 10") || summary.version.starts_with("Windows 11"),
            "unexpected Windows version: {summary:?}"
        );
        assert_ne!(
            summary.build, "9200",
            "6.2 is the legacy compatibility version"
        );
    }

    #[test]
    fn os_summary_reads_windows_version_and_architecture() {
        let summary = os_summary().unwrap();
        assert!(!summary.version.is_empty());
        assert!(!summary.build.is_empty());
        assert_eq!(summary.architecture, std::env::consts::ARCH);
    }

    #[test]
    fn powershell_path_literal_escapes_single_quotes() {
        assert_eq!(
            ps_quote(Path::new(r"C:\Users\O'Brien\S-EV")),
            r"'C:\Users\O''Brien\S-EV'"
        );
    }

    #[test]
    fn report_contains_only_allowlisted_app_and_os_facts() {
        let config = Config {
            enabled: false,
            backend: Backend::Tsf,
            input_method: InputMethod::Vni,
            toggle_hotkey: Some("Ctrl+SecretHotkey".to_owned()),
            toggle_method_hotkey: Some("Alt+SecretMethodHotkey".to_owned()),
            excluded_apps: vec!["private-app-secret.exe".to_owned()],
            ..Config::default()
        };
        let safe_report = report(
            &config,
            TsfState {
                registered: true,
                enabled: false,
            },
            Some(r"cannot load C:\Users\Alice\private-path.dll"),
            Some("TSF not enabled; picked private-app-secret.exe; conflict Alt+F8"),
            &OsSummary {
                version: "Windows 11".into(),
                build: "26100".into(),
                architecture: "x86_64".into(),
            },
        );

        for field in [
            "S-EV",
            env!("CARGO_PKG_VERSION"),
            "Windows 11",
            "26100",
            "x86_64",
            "backend: tsf",
            "input_method: vni",
            "enabled: false",
            "toggle_hotkey_configured: true",
            "toggle_method_hotkey_configured: true",
            "tsf_registered: true",
            "tsf_enabled: false",
            "TSF not enabled",
            "cannot load",
        ] {
            assert!(
                safe_report.contains(field),
                "report missing {field:?}: {safe_report}"
            );
        }
        for private in [
            "SecretHotkey",
            "SecretMethodHotkey",
            "private-app-secret.exe",
            "Alice",
            "private-path.dll",
            "private-app-secret.exe",
            "Alt+F8",
            "sev.json",
        ] {
            assert!(
                !safe_report.contains(private),
                "report leaked {private:?}: {safe_report}"
            );
        }
    }

    #[test]
    fn repeated_support_bundles_do_not_overwrite_existing_archives() {
        let dir = std::env::temp_dir().join(format!("sev-support-repeat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("sev-tray.exe");
        let first = create_bundle(&exe, "first").unwrap();
        let second = create_bundle(&exe, "second").unwrap();
        let third = create_bundle(&exe, "third").unwrap();
        assert_ne!(first, second);
        assert_ne!(second, third);
        assert!(std::fs::metadata(first).unwrap().len() > 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn report_redacts_dynamic_picker_name_and_hotkey_error_value() {
        let safe_report = report(
            &Config::default(),
            TsfState::default(),
            Some("unsupported hotkey key: SecretHotkeyValue"),
            Some("Đã chọn private-window-title. Bấm Thêm để xác nhận."),
            &OsSummary {
                version: "Windows 11".into(),
                build: "26100".into(),
                architecture: "x86_64".into(),
            },
        );
        assert!(safe_report.contains("hotkey-related error (details redacted)"));
        assert!(safe_report.contains("Đã chọn ứng dụng để loại trừ."));
        assert!(!safe_report.contains("SecretHotkeyValue"));
        assert!(!safe_report.contains("private-window-title"));

        let exclusion_report = report(
            &Config::default(),
            TsfState::default(),
            Some("invalid excluded app name: private-window-title"),
            None,
            &OsSummary {
                version: "Windows 11".into(),
                build: "26100".into(),
                architecture: "x86_64".into(),
            },
        );
        assert!(exclusion_report.contains("invalid app exclusion (details redacted)"));
        assert!(!exclusion_report.contains("private-window-title"));
    }

    #[test]
    fn support_bundle_has_exactly_one_report_and_is_next_to_exe() {
        let dir = std::env::temp_dir().join(format!("sev-support-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("sev-tray.exe");
        let path = create_bundle(&exe, "safe test report").unwrap();
        assert_eq!(path.parent(), Some(dir.as_path()));
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("S-EV-support-")
        );
        let inspected_report = dir.join("inspected-report.txt");
        let script = format!(
            "Add-Type -AssemblyName System.IO.Compression.FileSystem; $zip = [IO.Compression.ZipFile]::OpenRead({}); try {{ if ($zip.Entries.Count -ne 1 -or $zip.Entries[0].FullName -ne 'support-report.txt') {{ exit 2 }}; $reader = [IO.StreamReader]::new($zip.Entries[0].Open()); try {{ [IO.File]::WriteAllText({}, $reader.ReadToEnd()) }} finally {{ $reader.Dispose() }} }} finally {{ $zip.Dispose() }}",
            ps_quote(&path),
            ps_quote(&inspected_report)
        );
        let output = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(inspected_report).unwrap(),
            "safe test report"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
