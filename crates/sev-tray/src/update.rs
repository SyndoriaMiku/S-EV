//! Self-update from GitHub Releases: check the latest release, download its portable zip,
//! and hand replacement to a detached helper while the tray exits.

use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;
use sha2::{Digest, Sha256};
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
const MAX_HTTP_BODY_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    UpToDate(String),
    Restarting,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperResult {
    Success {
        version: String,
    },
    Failed {
        version: String,
        message: String,
        recovery_dir: Option<PathBuf>,
    },
}

#[derive(Deserialize)]
struct RawHelperResult {
    ok: bool,
    version: String,
    #[serde(default)]
    message: String,
    recovery_dir: Option<PathBuf>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn verify_digest(bytes: &[u8], digest: Option<&str>) -> Result<(), String> {
    let digest = digest
        .ok_or_else(|| "GitHub release không cung cấp SHA-256 cho gói cập nhật.".to_owned())?;
    let expected = digest
        .strip_prefix("sha256:")
        .filter(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| "SHA-256 của gói cập nhật không hợp lệ.".to_owned())?;
    if sha256_hex(bytes).eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err("SHA-256 của gói cập nhật không khớp; đã hủy cập nhật.".to_owned())
    }
}

fn parse_helper_result(text: &str) -> Result<HelperResult, String> {
    let raw: RawHelperResult = serde_json::from_str(text)
        .map_err(|error| format!("Kết quả cập nhật không hợp lệ: {error}"))?;
    if raw.ok {
        Ok(HelperResult::Success {
            version: raw.version,
        })
    } else {
        Ok(HelperResult::Failed {
            version: raw.version,
            message: raw.message,
            recovery_dir: raw.recovery_dir,
        })
    }
}

fn result_path(exe: &Path) -> PathBuf {
    let install = exe.as_os_str().to_string_lossy();
    std::env::temp_dir().join(format!(
        "sev-update-{}.result",
        sha256_hex(install.as_bytes())
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReplacementPlan {
    version: String,
    source_dir: PathBuf,
    destination_dir: PathBuf,
    backup_dir: PathBuf,
    result_file: PathBuf,
    exe_sha256: String,
    dll_sha256: String,
}

fn replacement_plan(
    source_dir: &Path,
    destination_dir: &Path,
    version: &str,
) -> Result<ReplacementPlan, String> {
    let exe = source_dir.join("sev-tray.exe");
    let dll = source_dir.join("sev_tsf.dll");
    let hash_file = |path: &Path| -> Result<String, String> {
        let metadata = std::fs::metadata(path)
            .map_err(|error| format!("Thiếu file cập nhật {}: {error}", path.display()))?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(format!(
                "File cập nhật rỗng hoặc không hợp lệ: {}",
                path.display()
            ));
        }
        let bytes = std::fs::read(path)
            .map_err(|error| format!("Không đọc được file cập nhật {}: {error}", path.display()))?;
        Ok(sha256_hex(&bytes))
    };
    let exe_sha256 = hash_file(&exe)?;
    let dll_sha256 = hash_file(&dll)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| format!("Không lấy được thời gian cập nhật: {error}"))?
        .as_millis();
    let backup_dir =
        destination_dir.join(format!(".sev-update-backup-{}-{nonce}", std::process::id()));
    let result_file = result_path(&destination_dir.join("sev-tray.exe"));
    Ok(ReplacementPlan {
        version: version.to_owned(),
        source_dir: source_dir.to_path_buf(),
        destination_dir: destination_dir.to_path_buf(),
        backup_dir,
        result_file,
        exe_sha256,
        dll_sha256,
    })
}

fn helper_args(plan: &ReplacementPlan, process_id: u32) -> Vec<std::ffi::OsString> {
    [
        ("-ProcessId", process_id.to_string()),
        ("-Source", plan.source_dir.display().to_string()),
        ("-Dest", plan.destination_dir.display().to_string()),
        ("-Backup", plan.backup_dir.display().to_string()),
        ("-Result", plan.result_file.display().to_string()),
        ("-Version", plan.version.clone()),
        ("-ExeHash", plan.exe_sha256.clone()),
        ("-DllHash", plan.dll_sha256.clone()),
    ]
    .into_iter()
    .flat_map(|(name, value)| [name.into(), value.into()])
    .collect()
}

/// Reads and removes one detached update-helper result for this installation.
pub fn take_result(exe: &Path) -> Result<Option<HelperResult>, String> {
    let path = result_path(exe);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Không đọc được kết quả cập nhật: {error}")),
    };
    let result = parse_helper_result(&text);
    std::fs::remove_file(&path)
        .map_err(|error| format!("Không xóa được kết quả cập nhật: {error}"))?;
    result.map(Some)
}

pub fn result_notice(result: &HelperResult) -> (String, bool) {
    match result {
        HelperResult::Success { version } => {
            (format!("Đã cập nhật thành công lên {version}."), false)
        }
        HelperResult::Failed {
            version,
            message,
            recovery_dir,
        } => {
            let recovery = recovery_dir
                .as_ref()
                .map(|path| format!(" Thư mục khôi phục: {}", path.display()))
                .unwrap_or_default();
            (
                format!("Cập nhật lên {version} thất bại: {message}.{recovery}"),
                true,
            )
        }
    }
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
            if body.len().saturating_add(read as usize) > MAX_HTTP_BODY_BYTES {
                return Err("Phản hồi cập nhật vượt quá giới hạn 128 MiB.".to_owned());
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

fn select_asset(release: &serde_json::Value) -> Option<(String, String, Option<String>)> {
    let assets = release.get("assets")?.as_array()?;
    let mut fallback = None;
    for asset in assets {
        let name = asset.get("name")?.as_str()?;
        let url = asset.get("browser_download_url")?.as_str()?;
        if !name.to_ascii_lowercase().ends_with(".zip") {
            continue;
        }
        let digest = asset
            .get("digest")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        if name.to_ascii_lowercase().contains("portable") {
            return Some((name.to_owned(), url.to_owned(), digest));
        }
        if fallback.is_none() {
            fallback = Some((name.to_owned(), url.to_owned(), digest));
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

const REPLACEMENT_HELPER: &str = r#"param([int]$ProcessId,[string]$Source,[string]$Dest,[string]$Backup,[string]$Result,[string]$Version,[string]$ExeHash,[string]$DllHash)
$ErrorActionPreference = 'Stop'
function Write-Result([bool]$Ok,[string]$Message,[string]$RecoveryDir) {
  $obj = @{ ok=$Ok; version=$Version; message=$Message; recovery_dir=$RecoveryDir }
  $tmp = "$Result.tmp"
  $json = $obj | ConvertTo-Json -Compress
  [IO.File]::WriteAllText($tmp, $json, [Text.UTF8Encoding]::new($false))
  Move-Item -LiteralPath $tmp -Destination $Result -Force -ErrorAction Stop
}
$deadline = (Get-Date).AddSeconds(60)
while ((Get-Date) -lt $deadline -and (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)) {
  Start-Sleep -Milliseconds 200
}
if (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue) {
  try { Write-Result $false 'Tray process did not exit within 60 seconds.' $null } catch {}
  exit 1
}
$newExe = Join-Path $Source 'sev-tray.exe'
$newDll = Join-Path $Source 'sev_tsf.dll'
$dstExe = Join-Path $Dest 'sev-tray.exe'
$dstDll = Join-Path $Dest 'sev_tsf.dll'
$backupExe = Join-Path $Backup 'sev-tray.exe.copy'
$backupDll = Join-Path $Backup 'sev_tsf.dll.copy'
$oldExe = Join-Path $Backup 'sev-tray.exe.original'
$oldDll = Join-Path $Backup 'sev_tsf.dll.original'
$tmpExe = Join-Path $Dest '.sev-tray.exe.update.tmp'
$tmpDll = Join-Path $Dest '.sev_tsf.dll.update.tmp'
$exeMoved = $false
$dllMoved = $false
$rollbackErrors = @()
try {
  if (-not (Test-Path -LiteralPath $dstExe -PathType Leaf) -or -not (Test-Path -LiteralPath $dstDll -PathType Leaf)) { throw 'Installed EXE or DLL is missing.' }
  if (-not (Test-Path -LiteralPath $newExe -PathType Leaf) -or -not (Test-Path -LiteralPath $newDll -PathType Leaf)) { throw 'Staged EXE or DLL is missing.' }
  New-Item -ItemType Directory -Force -Path $Backup | Out-Null
  Copy-Item -LiteralPath $dstExe -Destination $backupExe -Force -ErrorAction Stop
  Copy-Item -LiteralPath $dstDll -Destination $backupDll -Force -ErrorAction Stop
  Copy-Item -LiteralPath $newExe -Destination $tmpExe -Force -ErrorAction Stop
  Copy-Item -LiteralPath $newDll -Destination $tmpDll -Force -ErrorAction Stop
  if ((Get-FileHash -LiteralPath $tmpExe -Algorithm SHA256).Hash.ToLowerInvariant() -ne $ExeHash.ToLowerInvariant()) { throw 'Staged EXE hash mismatch.' }
  if ((Get-FileHash -LiteralPath $tmpDll -Algorithm SHA256).Hash.ToLowerInvariant() -ne $DllHash.ToLowerInvariant()) { throw 'Staged DLL hash mismatch.' }
  Move-Item -LiteralPath $dstExe -Destination $oldExe -Force -ErrorAction Stop
  $exeMoved = $true
  Move-Item -LiteralPath $tmpExe -Destination $dstExe -Force -ErrorAction Stop
  Move-Item -LiteralPath $dstDll -Destination $oldDll -Force -ErrorAction Stop
  $dllMoved = $true
  Move-Item -LiteralPath $tmpDll -Destination $dstDll -Force -ErrorAction Stop
  if ((Get-FileHash -LiteralPath $dstExe -Algorithm SHA256).Hash.ToLowerInvariant() -ne $ExeHash.ToLowerInvariant()) { throw 'Installed EXE verification failed.' }
  if ((Get-FileHash -LiteralPath $dstDll -Algorithm SHA256).Hash.ToLowerInvariant() -ne $DllHash.ToLowerInvariant()) { throw 'Installed DLL verification failed.' }
  Write-Result $true '' $null
  Start-Process -FilePath $dstExe -WorkingDirectory $Dest -ErrorAction Stop | Out-Null
  Remove-Item -LiteralPath $Backup -Recurse -Force -ErrorAction SilentlyContinue
  exit 0
} catch {
  $failure = $_.Exception.Message
  Remove-Item -LiteralPath $tmpExe,$tmpDll -Force -ErrorAction SilentlyContinue
  if ($exeMoved) {
    try {
      if (Test-Path -LiteralPath $dstExe) { Remove-Item -LiteralPath $dstExe -Force -ErrorAction Stop }
      Move-Item -LiteralPath $oldExe -Destination $dstExe -Force -ErrorAction Stop
    } catch {
      try { Copy-Item -LiteralPath $backupExe -Destination $dstExe -Force -ErrorAction Stop }
      catch { $rollbackErrors += "EXE restore: $($_.Exception.Message)" }
    }
  }
  if ($dllMoved) {
    try {
      if (Test-Path -LiteralPath $dstDll) { Remove-Item -LiteralPath $dstDll -Force -ErrorAction Stop }
      Move-Item -LiteralPath $oldDll -Destination $dstDll -Force -ErrorAction Stop
    } catch {
      try { Copy-Item -LiteralPath $backupDll -Destination $dstDll -Force -ErrorAction Stop }
      catch { $rollbackErrors += "DLL restore: $($_.Exception.Message)" }
    }
  }
  $recovery = if ($rollbackErrors.Count -gt 0) { $Backup } else { $null }
  $message = if ($rollbackErrors.Count -gt 0) { "$failure Rollback failed: $($rollbackErrors -join '; ')" } else { $failure }
  try { Write-Result $false $message $recovery } catch {}
  if ($rollbackErrors.Count -eq 0 -and (Test-Path -LiteralPath $dstExe -PathType Leaf)) {
    try { Start-Process -FilePath $dstExe -WorkingDirectory $Dest -ErrorAction Stop | Out-Null }
    catch {
      $recovery = $Backup
      $message = "$failure Restored pair could not relaunch: $($_.Exception.Message)"
      try { Write-Result $false $message $recovery } catch {}
      $rollbackErrors += $_.Exception.Message
    }
  }
  if ($rollbackErrors.Count -eq 0) { Remove-Item -LiteralPath $Backup -Recurse -Force -ErrorAction SilentlyContinue }
  exit 1
}
"#;

fn replacement_helper_script() -> &'static str {
    REPLACEMENT_HELPER
}

fn spawn_helper(plan: &ReplacementPlan) -> Result<(), String> {
    let script_path = plan.source_dir.join("apply-update.ps1");
    let script = replacement_helper_script();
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
        ])
        .args(helper_args(plan, std::process::id()))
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
    let (asset_name, url, digest) = select_asset(&release)
        .ok_or_else(|| "Bản phát hành mới không có file zip portable.".to_owned())?;
    let bytes = http_get(&url)?;
    verify_digest(&bytes, digest.as_deref())?;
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
    let plan = replacement_plan(&source, destination, tag)?;
    spawn_helper(&plan)?;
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
    fn verifies_required_sha256_release_digest() {
        let bytes = b"portable zip bytes";
        let digest = format!("sha256:{}", sha256_hex(bytes));
        assert_eq!(verify_digest(bytes, Some(&digest)), Ok(()));
        assert!(verify_digest(bytes, None).is_err());
        assert!(verify_digest(bytes, Some("sha256:bad")).is_err());
        assert!(
            verify_digest(
                bytes,
                Some("sha256:0000000000000000000000000000000000000000000000000000000000000000")
            )
            .is_err()
        );
    }

    #[test]
    fn parses_update_helper_success_and_failure_results() {
        assert_eq!(
            parse_helper_result(r#"{"ok":true,"version":"v0.2.1","message":""}"#),
            Ok(HelperResult::Success {
                version: "v0.2.1".into()
            })
        );
        assert_eq!(
            parse_helper_result(
                r#"{"ok":false,"version":"v0.2.1","message":"rollback failed","recovery_dir":"C:\\temp\\backup"}"#
            ),
            Ok(HelperResult::Failed {
                version: "v0.2.1".into(),
                message: "rollback failed".into(),
                recovery_dir: Some(PathBuf::from(r"C:\temp\backup")),
            })
        );
        assert!(parse_helper_result("not json").is_err());
    }

    #[test]
    fn consumes_helper_result_once_from_install_folder() {
        let dir = std::env::temp_dir().join(format!("sev-update-result-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("sev-tray.exe");
        let path = result_path(&exe);
        std::fs::write(
            &path,
            r#"{"ok":false,"version":"v0.2.1","message":"copy failed","recovery_dir":"C:\\temp\\backup"}"#,
        )
        .unwrap();
        assert!(matches!(
            take_result(&exe),
            Ok(Some(HelperResult::Failed { .. }))
        ));
        assert_eq!(take_result(&exe), Ok(None));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn helper_failure_becomes_visible_startup_notice() {
        let result = HelperResult::Failed {
            version: "v0.2.1".into(),
            message: "rollback failed".into(),
            recovery_dir: Some(PathBuf::from(r"C:\temp\backup")),
        };
        let (notice, is_error) = result_notice(&result);
        assert!(is_error);
        assert!(notice.contains("v0.2.1"));
        assert!(notice.contains("rollback failed"));
        assert!(notice.contains(r"C:\temp\backup"));
        assert!(
            !result_notice(&HelperResult::Success {
                version: "v0.2.1".into()
            })
            .1
        );
    }

    #[test]
    fn update_result_path_is_stable_for_one_installation_and_distinct_between_installs() {
        let first = result_path(Path::new(r"C:\Tools\One\sev-tray.exe"));
        assert_eq!(first, result_path(Path::new(r"C:\Tools\One\sev-tray.exe")));
        assert_ne!(first, result_path(Path::new(r"C:\Tools\Two\sev-tray.exe")));
    }

    #[test]
    fn replacement_plan_requires_nonempty_exe_and_dll() {
        let dir = std::env::temp_dir().join(format!("sev-stage-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let destination = dir.join("install");
        std::fs::create_dir_all(&destination).unwrap();
        assert!(replacement_plan(&dir, &destination, "v0.2.1").is_err());
        std::fs::write(dir.join("sev-tray.exe"), b"exe").unwrap();
        assert!(replacement_plan(&dir, &destination, "v0.2.1").is_err());
        std::fs::write(dir.join("sev_tsf.dll"), b"dll").unwrap();
        let plan = replacement_plan(&dir, &destination, "v0.2.1").unwrap();
        assert_eq!(plan.version, "v0.2.1");
        assert_eq!(plan.exe_sha256, sha256_hex(b"exe"));
        assert_eq!(plan.dll_sha256, sha256_hex(b"dll"));
        assert!(plan.result_file.starts_with(std::env::temp_dir()));
        assert!(plan.backup_dir.starts_with(&destination));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn helper_arguments_include_both_hashes_and_result_file() {
        let plan = ReplacementPlan {
            version: "v0.2.1".into(),
            source_dir: PathBuf::from(r"C:\temp\stage"),
            destination_dir: PathBuf::from(r"C:\Tools\S-EV"),
            backup_dir: PathBuf::from(r"C:\temp\backup"),
            result_file: PathBuf::from(r"C:\temp\sev.result"),
            exe_sha256: "exe-hash".into(),
            dll_sha256: "dll-hash".into(),
        };
        let args = helper_args(&plan, 42);
        let args: Vec<_> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.windows(2).any(|pair| pair == ["-ExeHash", "exe-hash"]));
        assert!(args.windows(2).any(|pair| pair == ["-DllHash", "dll-hash"]));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-Result", r"C:\temp\sev.result"])
        );
        assert!(args.windows(2).any(|pair| pair == ["-ProcessId", "42"]));
    }

    #[test]
    fn replacement_helper_verifies_pair_and_rolls_back_on_any_failure() {
        let script = replacement_helper_script();
        assert!(script.contains("Get-FileHash -LiteralPath $dstExe"));
        assert!(script.contains("Get-FileHash -LiteralPath $dstDll"));
        assert!(script.contains("Copy-Item -LiteralPath $backupExe -Destination $dstExe"));
        assert!(script.contains("Copy-Item -LiteralPath $backupDll -Destination $dstDll"));
        assert!(script.contains("Write-Result $false"));
        assert!(script.contains("Rollback failed"));
        let failure_path = script.split("$failure =").nth(1).unwrap();
        assert!(
            failure_path.find("Write-Result $false").unwrap()
                < failure_path
                    .find("Start-Process -FilePath $dstExe")
                    .unwrap(),
            "write the failure result before relaunch so the new tray cannot race past it"
        );
    }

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
                {"name": "S-EV-0.2.0-windows-x64-portable.zip", "browser_download_url": "https://example.com/portable.zip", "digest": "sha256:deadbeef"}
            ]
        });
        assert_eq!(
            select_asset(&release),
            Some((
                "S-EV-0.2.0-windows-x64-portable.zip".to_owned(),
                "https://example.com/portable.zip".to_owned(),
                Some("sha256:deadbeef".to_owned())
            ))
        );
    }
}
