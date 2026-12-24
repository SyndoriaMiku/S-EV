//! Self-update from GitHub Releases: check the latest release, download its portable zip,
//! and hand replacement to a detached helper while the tray exits.

use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption,
};
use windows::core::{PCWSTR, w};

const RELEASE_API: &str = "https://api.github.com/repos/SyndoriaMiku/S-EV/releases/latest";
const USER_AGENT: &str = concat!("S-EV/", env!("CARGO_PKG_VERSION"));
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    UpToDate(String),
    Restarting,
    Error(String),
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle came from WinHttpOpen/Connect/OpenRequest and is closed once.
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn winhttp_error(step: &str) -> String {
    // SAFETY: reads the calling thread's last error.
    let code = unsafe { GetLastError() };
    format!("{step} (Windows error {})", code.0)
}

fn http_get(url: &str) -> Result<Vec<u8>, String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "Chỉ hỗ trợ liên kết HTTPS.".to_owned())?;
    let (host, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    let host_w = wide(host);
    let path_w = wide(path);
    let agent_w = wide(USER_AGENT);
    // SAFETY: all pointers reference live NUL-terminated buffers; handles are guarded and closed.
    unsafe {
        let session = WinHttpOpen(
            PCWSTR(agent_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(winhttp_error("Không mở được WinHTTP"));
        }
        let session = Handle(session);
        let connection = WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443, 0);
        if connection.is_null() {
            return Err(winhttp_error("Không kết nối được tới GitHub"));
        }
        let connection = Handle(connection);
        let request = WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            None,
            None,
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            return Err(winhttp_error("Không tạo được yêu cầu HTTP"));
        }
        let request = Handle(request);
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS.to_le_bytes();
        let _ = WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy),
        );
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|_| winhttp_error("Không gửi được yêu cầu HTTP"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|_| winhttp_error("Không nhận được phản hồi HTTP"))?;
        let mut status = 0u32;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|_| winhttp_error("Không đọc được mã HTTP"))?;
        if status != 200 {
            return Err(format!("GitHub trả về HTTP {status}."));
        }
        let mut body = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let mut available = 0u32;
            WinHttpQueryDataAvailable(request.0, &mut available)
                .map_err(|_| winhttp_error("Không đọc được dữ liệu HTTP"))?;
            if available == 0 {
                break;
            }
            let want = available.min(buffer.len() as u32);
            let mut read = 0u32;
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), want, &mut read)
                .map_err(|_| winhttp_error("Không đọc được dữ liệu HTTP"))?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read as usize]);
        }
        Ok(body)
    }
}

fn parse_version(raw: &str) -> Option<Vec<u64>> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let parts: Vec<u64> = core
        .split('.')
        .map(|part| part.parse().ok())
        .collect::<Option<Vec<_>>>()?;
    (!parts.is_empty()).then_some(parts)
}

fn is_newer(remote: &str, current: &str) -> Option<bool> {
    let mut remote_parts = parse_version(remote)?;
    let mut current_parts = parse_version(current)?;
    let length = remote_parts.len().max(current_parts.len());
    remote_parts.resize(length, 0);
    current_parts.resize(length, 0);
    Some(remote_parts > current_parts)
}

fn select_asset(release: &serde_json::Value) -> Option<(String, String)> {
    let assets = release.get("assets")?.as_array()?;
    let mut fallback = None;
    for asset in assets {
        let name = asset.get("name")?.as_str()?;
        let url = asset.get("browser_download_url")?.as_str()?;
        if !name.to_ascii_lowercase().ends_with(".zip") {
            continue;
        }
        if name.to_ascii_lowercase().contains("portable") {
            return Some((name.to_owned(), url.to_owned()));
        }
        if fallback.is_none() {
            fallback = Some((name.to_owned(), url.to_owned()));
        }
    }
    fallback
}

fn ps_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

fn find_exe_dir(dir: &Path, depth: usize) -> Option<PathBuf> {
    if dir.join("sev-tray.exe").is_file() {
        return Some(dir.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() && path.file_name().is_some_and(|name| name != "__MACOSX") {
            if let Some(found) = find_exe_dir(&path, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn extract_zip(zip: &Path, destination: &Path) -> Result<(), String> {
    let script = format!(
        "Expand-Archive -LiteralPath {} -DestinationPath {} -Force",
        ps_quote(zip),
        ps_quote(destination)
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
        .map_err(|err| format!("Không chạy được PowerShell: {err}"))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if detail.is_empty() {
            "Không giải nén được bản cập nhật.".to_owned()
        } else {
            format!("Không giải nén được bản cập nhật: {detail}")
        });
    }
    Ok(())
}

fn spawn_helper(source: &Path, destination: &Path) -> Result<(), String> {
    let dir = source
        .parent()
        .ok_or_else(|| "Thiếu thư mục tạm cập nhật.".to_owned())?;
    let script_path = dir.join("apply-update.ps1");
    let script = r#"param([int]$ProcessId,[string]$Source,[string]$Dest)
for ($i = 0; $i -lt 100; $i++) {
  if (-not (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)) { break }
  Start-Sleep -Milliseconds 200
}
Start-Sleep -Milliseconds 300
$newExe = Join-Path $Source 'sev-tray.exe'
$dstExe = Join-Path $Dest 'sev-tray.exe'
if (Test-Path -LiteralPath $newExe) {
  try { Copy-Item -LiteralPath $newExe -Destination $dstExe -Force -ErrorAction Stop } catch {}
}
$newDll = Join-Path $Source 'sev_tsf.dll'
$dstDll = Join-Path $Dest 'sev_tsf.dll'
if (Test-Path -LiteralPath $newDll) {
  try {
    Copy-Item -LiteralPath $newDll -Destination $dstDll -Force -ErrorAction Stop
  } catch {
    try {
      Move-Item -LiteralPath $dstDll -Destination "$dstDll.old" -Force -ErrorAction Stop
      Copy-Item -LiteralPath $newDll -Destination $dstDll -Force -ErrorAction Stop
    } catch {}
  }
}
if (Test-Path -LiteralPath $dstExe) {
  Start-Process -FilePath $dstExe -WorkingDirectory $Dest
}
"#;
    std::fs::write(&script_path, script)
        .map_err(|err| format!("Không ghi được script cập nhật: {err}"))?;
    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
            script_path.to_string_lossy().as_ref(),
            "-ProcessId",
            &std::process::id().to_string(),
            "-Source",
            source.to_string_lossy().as_ref(),
            "-Dest",
            destination.to_string_lossy().as_ref(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|err| format!("Không chạy được trình cập nhật: {err}"))?;
    Ok(())
}

fn update(current_version: &str, exe: &Path) -> Result<UpdateOutcome, String> {
    let body = http_get(RELEASE_API)?;
    let release: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|err| format!("Không đọc được GitHub release: {err}"))?;
    let tag = release
        .get("tag_name")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "GitHub release không có tag phiên bản.".to_owned())?;
    match is_newer(tag, current_version) {
        Some(false) => return Ok(UpdateOutcome::UpToDate(tag.to_owned())),
        Some(true) => {}
        None => return Err(format!("Không so sánh được phiên bản {tag}.")),
    }
    let (asset_name, url) = select_asset(&release)
        .ok_or_else(|| "Bản phát hành mới không có file zip portable.".to_owned())?;
    let bytes = http_get(&url)?;
    let temp = std::env::temp_dir().join(format!("sev-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).map_err(|err| format!("Không tạo được thư mục tạm: {err}"))?;
    let zip_path = temp.join(&asset_name);
    std::fs::write(&zip_path, bytes)
        .map_err(|err| format!("Không lưu được bản cập nhật: {err}"))?;
    let extract_dir = temp.join("extracted");
    std::fs::create_dir_all(&extract_dir)
        .map_err(|err| format!("Không tạo được thư mục giải nén: {err}"))?;
    extract_zip(&zip_path, &extract_dir)?;
    let source = find_exe_dir(&extract_dir, 3)
        .ok_or_else(|| "Gói cập nhật không chứa sev-tray.exe.".to_owned())?;
    let destination = exe
        .parent()
        .ok_or_else(|| "Không xác định được thư mục cài đặt.".to_owned())?;
    spawn_helper(&source, destination)?;
    Ok(UpdateOutcome::Restarting)
}

/// Runs the update flow; intended to be called from a background thread.
pub fn run(current_version: &str, exe: &Path) -> UpdateOutcome {
    match update(current_version, exe) {
        Ok(outcome) => outcome,
        Err(error) => UpdateOutcome::Error(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_release_versions() {
        assert_eq!(is_newer("v0.1.0", "0.1.0"), Some(false));
        assert_eq!(is_newer("v0.1.1", "0.1.0"), Some(true));
        assert_eq!(is_newer("0.10.0", "0.9.9"), Some(true));
        assert_eq!(is_newer("v1.0", "0.9.9"), Some(true));
        assert_eq!(is_newer("nightly", "0.1.0"), None);
    }

    #[test]
    fn picks_portable_zip_asset() {
        let release = serde_json::json!({
            "tag_name": "v0.2.0",
            "assets": [
                {"name": "notes.txt", "browser_download_url": "https://example.com/notes"},
                {"name": "S-EV-0.2.0-windows-x64-portable.zip", "browser_download_url": "https://example.com/portable.zip"}
            ]
        });
        assert_eq!(
            select_asset(&release),
            Some((
                "S-EV-0.2.0-windows-x64-portable.zip".to_owned(),
                "https://example.com/portable.zip".to_owned()
            ))
        );
    }
}
