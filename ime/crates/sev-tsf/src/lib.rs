//! Task 1 spike: a no-op x64 TSF text input processor (TIP) used only to verify
//! registration and activation. Not production code; see docs/tsf-spike.md.

use std::ffi::c_void;
use std::fmt;
use std::iter::once;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, CloseHandle, E_ACCESSDENIED, E_FAIL,
    E_INVALIDARG, E_POINTER, E_UNEXPECTED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND,
    ERROR_SUCCESS, HANDLE, HINSTANCE, HMODULE, S_FALSE, S_OK, TRUE, WIN32_ERROR,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IClassFactory, IClassFactory_Impl,
};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_CREATE_KEY_DISPOSITION,
    REG_CREATED_NEW_KEY, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetCurrentProcess, OpenEventW, OpenProcessToken, SetEvent,
};
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles, GUID_TFCAT_TIP_KEYBOARD, ITfCategoryMgr,
    ITfInputProcessorProfileMgr, ITfTextInputProcessor, ITfTextInputProcessor_Impl, ITfThreadMgr,
};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, PCWSTR, Ref, Result, implement};

/// Spike-only CLSID and profile GUID; never the product's final identifiers.
const TIP_CLSID: u128 = 0xc017369c_a817_40f9_9412_2d83cd27e764;
const TIP_PROFILE: u128 = 0xb138dd05_068e_4f59_83df_1baeecb7ae38;
/// vi-VN; the profile is never enabled by default.
const LANGID_VI_VN: u16 = 0x042A;
const TIP_DESCRIPTION: &str = "S-EV TSF spike";
const DLL_PROCESS_ATTACH: u32 = 1;

static MODULE: AtomicIsize = AtomicIsize::new(0);
static LIVE_OBJECTS: AtomicU32 = AtomicU32::new(0);

/// Auto-reset event, in the current logon session, that `Activate` signals so the
/// probe can report activation without recording any typed content.
pub const ACTIVATION_EVENT: &str = r"Local\sev-tsf-spike-activated";

/// A failed registration step: which step failed and its HRESULT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegError {
    pub step: &'static str,
    pub hr: HRESULT,
}

impl fmt::Display for RegError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed (0x{:08X})", self.step, self.hr.0 as u32)
    }
}

impl std::error::Error for RegError {}

pub type SpikeResult<T> = std::result::Result<T, RegError>;

fn tip_clsid() -> GUID {
    GUID::from_u128(TIP_CLSID)
}

fn tip_profile() -> GUID {
    GUID::from_u128(TIP_PROFILE)
}

/// `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`, the form used under `CLSID\`.
fn clsid_string(v: u128) -> String {
    format!(
        "{{{:08x}-{:04x}-{:04x}-{:04x}-{:012x}}}",
        v >> 96,
        (v >> 80) & 0xffff,
        (v >> 64) & 0xffff,
        (v >> 48) & 0xffff,
        v & 0xffff_ffff_ffff
    )
}

fn clsid_registry_subkey() -> String {
    format!(r"Software\Classes\CLSID\{}", clsid_string(TIP_CLSID))
}

fn tip_registry_subkey() -> String {
    format!(r"Software\Microsoft\CTF\TIP\{}", clsid_string(TIP_CLSID))
}

fn guard(f: impl FnOnce() -> HRESULT) -> HRESULT {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(E_FAIL)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(once(0)).collect()
}

fn as_bytes(w: &[u16]) -> &[u8] {
    // SAFETY: u16 has no padding; the byte view covers the same memory.
    unsafe { std::slice::from_raw_parts(w.as_ptr().cast(), w.len() * 2) }
}

fn win32(step: &'static str, code: WIN32_ERROR) -> SpikeResult<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(RegError {
            step,
            hr: HRESULT::from_win32(code.0),
        })
    }
}

fn com<T>(step: &'static str, r: Result<T>) -> SpikeResult<T> {
    r.map_err(|e| RegError { step, hr: e.code() })
}

/// The path installed in HKLM must be a fixed absolute `.dll` path; a relative path or
/// moving the DLL after registration would break every TSF client.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RegistrationPlan {
    dll_path: String,
    clsid_key: String,
    inproc_key: String,
    tip_key: String,
}

fn plan_machine_registration(dll_path: &str) -> SpikeResult<RegistrationPlan> {
    let path = Path::new(dll_path);
    let is_dll = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"));
    if dll_path.trim().is_empty() || !path.is_absolute() || !is_dll || !path.is_file() {
        return Err(RegError {
            step: "ValidateDllPath",
            hr: E_INVALIDARG,
        });
    }
    let clsid_key = clsid_registry_subkey();
    Ok(RegistrationPlan {
        dll_path: dll_path.to_owned(),
        inproc_key: format!(r"{clsid_key}\InprocServer32"),
        clsid_key,
        tip_key: tip_registry_subkey(),
    })
}

/// Checks the current token; never prompts for elevation and never changes the token.
fn is_process_elevated() -> Result<bool> {
    let mut token = HANDLE::default();
    // SAFETY: GetCurrentProcess is a pseudo-handle; OpenProcessToken writes one handle.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0;
        let queried = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        );
        let _ = CloseHandle(token);
        queried?;
        Ok(elevation.TokenIsElevated != 0)
    }
}

fn ensure_elevated(elevated: bool) -> SpikeResult<()> {
    if elevated {
        Ok(())
    } else {
        Err(RegError {
            step: "ElevationRequired",
            hr: E_ACCESSDENIED,
        })
    }
}

/// One narrow layer over HKLM and TSF COM. FakeSystem backs unit tests without
/// mutating either registry hive; RealSystem is the only implementation that does I/O.
trait RegistrationSystem {
    fn key_exists_hklm(&mut self, subkey: &str) -> SpikeResult<bool>;
    fn key_exists_hkcu(&mut self, subkey: &str) -> SpikeResult<bool>;
    /// Creates `subkey`; returns `true` only if this call created it.
    fn create_hklm_key(&mut self, subkey: &str) -> SpikeResult<bool>;
    fn set_hklm_string(&mut self, subkey: &str, name: &str, value: &str) -> SpikeResult<()>;
    fn delete_hklm_tree(&mut self, subkey: &str) -> SpikeResult<()>;
    fn delete_hkcu_tree(&mut self, subkey: &str) -> SpikeResult<()>;
    fn register_profile(&mut self, dll_path: &str) -> SpikeResult<()>;
    fn register_category(&mut self) -> SpikeResult<()>;
    fn unregister_profile(&mut self) -> SpikeResult<()>;
    fn unregister_category(&mut self) -> SpikeResult<()>;
}

struct RealSystem;

impl RealSystem {
    fn key_exists(hive: HKEY, subkey: &str, step: &'static str) -> SpikeResult<bool> {
        let subkey_w = wide(subkey);
        let mut key = HKEY::default();
        // SAFETY: valid NUL-terminated subkey; the handle is closed on success.
        unsafe {
            let opened = RegOpenKeyExW(hive, PCWSTR(subkey_w.as_ptr()), None, KEY_READ, &mut key);
            if opened == ERROR_SUCCESS {
                let _ = RegCloseKey(key);
                Ok(true)
            } else if opened == ERROR_FILE_NOT_FOUND || opened == ERROR_PATH_NOT_FOUND {
                Ok(false)
            } else {
                win32(step, opened)?;
                Ok(false)
            }
        }
    }

    fn delete_tree(hive: HKEY, subkey: &str) -> SpikeResult<()> {
        let subkey_w = wide(subkey);
        // SAFETY: NUL-terminated subkey path under the supplied hive.
        let code = unsafe { RegDeleteTreeW(hive, PCWSTR(subkey_w.as_ptr())) };
        if code == ERROR_SUCCESS || code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND {
            Ok(())
        } else {
            win32("DeleteKey", code)
        }
    }

    fn create_profile_manager(&self) -> SpikeResult<ITfInputProcessorProfileMgr> {
        // SAFETY: COM is initialized by the caller; CLSID is valid.
        com("CreateProfileManager", unsafe {
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)
        })
    }

    fn create_category_manager(&self) -> SpikeResult<ITfCategoryMgr> {
        // SAFETY: COM is initialized by the caller; CLSID is valid.
        com("CreateCategoryManager", unsafe {
            CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)
        })
    }
}

impl RegistrationSystem for RealSystem {
    fn key_exists_hklm(&mut self, subkey: &str) -> SpikeResult<bool> {
        Self::key_exists(HKEY_LOCAL_MACHINE, subkey, "OpenHklmKey")
    }

    fn key_exists_hkcu(&mut self, subkey: &str) -> SpikeResult<bool> {
        Self::key_exists(HKEY_CURRENT_USER, subkey, "OpenHkcuKey")
    }

    fn create_hklm_key(&mut self, subkey: &str) -> SpikeResult<bool> {
        let subkey_w = wide(subkey);
        let mut key = HKEY::default();
        let mut disposition = REG_CREATE_KEY_DISPOSITION::default();
        // SAFETY: NUL-terminated key path under HKLM; the handle is closed before return.
        unsafe {
            win32(
                "CreateHklmKey",
                RegCreateKeyExW(
                    HKEY_LOCAL_MACHINE,
                    PCWSTR(subkey_w.as_ptr()),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_WRITE,
                    None,
                    &mut key,
                    Some(&mut disposition as *mut _),
                ),
            )?;
            let _ = RegCloseKey(key);
        }
        Ok(disposition == REG_CREATED_NEW_KEY)
    }

    fn set_hklm_string(&mut self, subkey: &str, name: &str, value: &str) -> SpikeResult<()> {
        let subkey_w = wide(subkey);
        let name_w = wide(name);
        let data = wide(value);
        let mut key = HKEY::default();
        // SAFETY: all buffers are NUL-terminated UTF-16 and live through the calls.
        unsafe {
            win32(
                "CreateHklmKey",
                RegCreateKeyExW(
                    HKEY_LOCAL_MACHINE,
                    PCWSTR(subkey_w.as_ptr()),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_WRITE,
                    None,
                    &mut key,
                    None,
                ),
            )?;
            let written = win32(
                "SetHklmValue",
                RegSetValueExW(
                    key,
                    PCWSTR(name_w.as_ptr()),
                    None,
                    REG_SZ,
                    Some(as_bytes(&data)),
                ),
            );
            let _ = RegCloseKey(key);
            written
        }
    }

    fn delete_hklm_tree(&mut self, subkey: &str) -> SpikeResult<()> {
        Self::delete_tree(HKEY_LOCAL_MACHINE, subkey)
    }

    fn delete_hkcu_tree(&mut self, subkey: &str) -> SpikeResult<()> {
        Self::delete_tree(HKEY_CURRENT_USER, subkey)
    }

    fn register_profile(&mut self, dll_path: &str) -> SpikeResult<()> {
        let desc: Vec<u16> = TIP_DESCRIPTION.encode_utf16().collect();
        let icon: Vec<u16> = dll_path.encode_utf16().collect();
        let profiles = self.create_profile_manager()?;
        // SAFETY: GUIDs and slices outlive the call; COM is initialized.
        com("RegisterProfile", unsafe {
            profiles.RegisterProfile(
                &tip_clsid(),
                LANGID_VI_VN,
                &tip_profile(),
                &desc,
                &icon,
                0,
                HKL::default(),
                0,
                false,
                0,
            )
        })
    }

    fn register_category(&mut self) -> SpikeResult<()> {
        let categories = self.create_category_manager()?;
        // SAFETY: GUID pointers outlive the call; COM is initialized.
        com("RegisterCategory", unsafe {
            categories.RegisterCategory(&tip_clsid(), &GUID_TFCAT_TIP_KEYBOARD, &tip_clsid())
        })
    }

    fn unregister_profile(&mut self) -> SpikeResult<()> {
        let profiles = self.create_profile_manager()?;
        // SAFETY: GUID pointers outlive the call; COM is initialized.
        com("UnregisterProfile", unsafe {
            profiles.UnregisterProfile(&tip_clsid(), LANGID_VI_VN, &tip_profile(), 0)
        })
    }

    fn unregister_category(&mut self) -> SpikeResult<()> {
        let categories = self.create_category_manager()?;
        // SAFETY: GUID pointers outlive the call; COM is initialized.
        com("UnregisterCategory", unsafe {
            categories.UnregisterCategory(&tip_clsid(), &GUID_TFCAT_TIP_KEYBOARD, &tip_clsid())
        })
    }
}

/// Machine-wide registration. Refuses before any write when not elevated or when any
/// probe key already exists. On failure, best-effort undo removes the TSF registrations
/// and every key this call created. `elevated` is injected only for unit tests; the real
/// entry point reads the process token.
fn register_with<S: RegistrationSystem>(
    system: &mut S,
    elevated: bool,
    dll_path: &str,
) -> SpikeResult<()> {
    ensure_elevated(elevated)?;
    let plan = plan_machine_registration(dll_path)?;

    if system.key_exists_hkcu(&plan.clsid_key)? {
        return Err(RegError {
            step: "RefuseLegacyHkcu",
            hr: E_UNEXPECTED,
        });
    }
    let clsid_existed = system.key_exists_hklm(&plan.clsid_key)?;
    let inproc_existed = system.key_exists_hklm(&plan.inproc_key)?;
    let tip_existed = system.key_exists_hklm(&plan.tip_key)?;
    if clsid_existed || inproc_existed || tip_existed {
        return Err(RegError {
            step: "RefuseOverwrite",
            hr: E_UNEXPECTED,
        });
    }
    let mut created_tip = false;
    let mut created_clsid = false;
    let mut profile_attempted = false;
    let mut category_attempted = false;

    let result = (|| {
        if !system.create_hklm_key(&plan.clsid_key)? {
            return Err(RegError {
                step: "RefuseOverwrite",
                hr: E_UNEXPECTED,
            });
        }
        created_clsid = true;
        if !system.create_hklm_key(&plan.inproc_key)? {
            return Err(RegError {
                step: "RefuseOverwrite",
                hr: E_UNEXPECTED,
            });
        }
        system.set_hklm_string(&plan.clsid_key, "", TIP_DESCRIPTION)?;
        system.set_hklm_string(&plan.inproc_key, "", &plan.dll_path)?;
        system.set_hklm_string(&plan.inproc_key, "ThreadingModel", "Apartment")?;
        // RegisterProfile writes under this key. Create it ourselves so its disposition
        // proves whether this call may delete it during rollback.
        if !system.create_hklm_key(&plan.tip_key)? {
            return Err(RegError {
                step: "RefuseOverwrite",
                hr: E_UNEXPECTED,
            });
        }
        created_tip = true;
        profile_attempted = true;
        system.register_profile(&plan.dll_path)?;
        category_attempted = true;
        system.register_category()?;
        Ok(())
    })();

    if let Err(error) = result {
        if category_attempted {
            let _ = system.unregister_category();
        }
        if profile_attempted {
            let _ = system.unregister_profile();
        }
        if created_tip {
            let _ = system.delete_hklm_tree(&plan.tip_key);
        }
        if created_clsid {
            let _ = system.delete_hklm_tree(&plan.clsid_key);
        }
        return Err(error);
    }
    Ok(())
}

/// Runs every cleanup step even if an earlier one fails. The first failure is returned so
/// the command cannot print success when unregistering a profile or category failed.
fn unregister_with<S: RegistrationSystem>(system: &mut S, elevated: bool) -> SpikeResult<()> {
    ensure_elevated(elevated)?;
    let results = [
        system.unregister_category(),
        system.unregister_profile(),
        system.delete_hklm_tree(&tip_registry_subkey()),
        system.delete_hklm_tree(&clsid_registry_subkey()),
        system.delete_hkcu_tree(&clsid_registry_subkey()),
    ];
    let mut first_error = None;
    for result in results {
        if let Err(error) = result {
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Registers the spike TIP machine-wide (HKLM\Software\Classes\CLSID and TSF profile/
/// category). Must be run from an elevated Developer shell; never elevates implicitly.
/// `dll_path` must be an absolute fixed installed path that will not move afterwards.
pub fn register_user_tip(dll_path: &str) -> SpikeResult<()> {
    let elevated = com("ElevationCheck", is_process_elevated())?;
    register_with(&mut RealSystem, elevated, dll_path)
}

/// Removes the machine-wide CLSID/TSF profile/category and any legacy HKCU probe CLSID
/// tree. Must be run from an elevated Developer shell; never elevates implicitly.
pub fn unregister_user_tip() -> SpikeResult<()> {
    let elevated = com("ElevationCheck", is_process_elevated())?;
    unregister_with(&mut RealSystem, elevated)
}

/// Reports whether the machine-wide or legacy per-user CLSID key exists. It does not
/// prove the profile is enabled or that activation works.
pub fn tip_registered() -> bool {
    let hklm = RealSystem
        .key_exists_hklm(&clsid_registry_subkey())
        .unwrap_or(false);
    let hkcu = RealSystem::key_exists(HKEY_CURRENT_USER, &clsid_registry_subkey(), "OpenHkcuKey")
        .unwrap_or(false);
    hklm || hkcu
}

fn module_path() -> Result<String> {
    let mut buf = [0u16; 1024];
    let module = HMODULE(MODULE.load(Ordering::Relaxed) as *mut c_void);
    // SAFETY: buffer is valid for `buf.len()` UTF-16 units.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(windows::core::Error::from_thread());
    }
    Ok(String::from_utf16_lossy(&buf[..len]))
}

fn signal_activation() {
    let name = wide(ACTIVATION_EVENT);
    // SAFETY: NUL-terminated event name; a missing event just means no probe is watching.
    unsafe {
        if let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) {
            let _ = SetEvent(event);
            let _ = CloseHandle(event);
        }
    }
}

/// The TIP object. It does nothing to keyboard input: it only signals activation.
#[implement(ITfTextInputProcessor)]
struct Tip;

impl Tip {
    fn new() -> Self {
        LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
        Tip
    }
}

impl Drop for Tip {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ITfTextInputProcessor_Impl for Tip_Impl {
    fn Activate(&self, _ptim: Ref<ITfThreadMgr>, _tid: u32) -> Result<()> {
        guard_result(|| {
            signal_activation();
            Ok(())
        })
    }

    fn Deactivate(&self) -> Result<()> {
        guard_result(|| Ok(()))
    }
}

fn guard_result<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(E_FAIL.into()))
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if punkouter.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        if ppvobject.is_null() {
            return Err(E_POINTER.into());
        }
        guard_result(|| {
            let tip: IUnknown = Tip::new().into();
            // SAFETY: COM passes valid `riid`/`ppvobject`; query writes on success.
            unsafe { tip.query(riid, ppvobject).ok() }
        })
    }

    fn LockServer(&self, _flock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// COM entry point: returns a class factory for the spike CLSID only.
///
/// # Safety
/// Called by COM with valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    guard(|| {
        if ppv.is_null() || rclsid.is_null() || riid.is_null() {
            return E_POINTER;
        }
        // SAFETY: caller passes valid pointers (checked above).
        unsafe {
            *ppv = std::ptr::null_mut();
            if *rclsid != tip_clsid() {
                return CLASS_E_CLASSNOTAVAILABLE;
            }
            let factory: IClassFactory = Factory.into();
            factory.query(riid, ppv)
        }
    })
}

/// # Safety
/// Called by COM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    guard(|| {
        if LIVE_OBJECTS.load(Ordering::SeqCst) == 0 {
            S_OK
        } else {
            S_FALSE
        }
    })
}

/// # Safety
/// Called by the loader.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(
    hinst: HINSTANCE,
    reason: u32,
    _reserved: *mut c_void,
) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(hinst.0 as isize, Ordering::Relaxed);
    }
    TRUE
}

/// # Safety
/// Called by regsvr32 or the host.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllRegisterServer() -> HRESULT {
    guard(|| {
        let path = match module_path() {
            Ok(path) => path,
            Err(error) => return error.code(),
        };
        match register_user_tip(&path) {
            Ok(()) => S_OK,
            Err(error) => error.hr,
        }
    })
}

/// # Safety
/// Called by regsvr32 or the host.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllUnregisterServer() -> HRESULT {
    guard(|| match unregister_user_tip() {
        Ok(()) => S_OK,
        Err(e) => e.hr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    const ABS_DLL: &str = r"C:\Windows\System32\ole32.dll";

    #[derive(Default)]
    struct FakeSystem {
        keys: BTreeSet<String>,
        values: BTreeMap<(String, String), String>,
        hkcu_keys: BTreeSet<String>,
        raced_in_on_create: Option<String>,
        calls: Vec<String>,
        fail: Option<&'static str>,
    }

    impl FakeSystem {
        fn check(&self, label: &str) -> SpikeResult<()> {
            if self.fail == Some(label) {
                Err(RegError {
                    step: "FakeFailure",
                    hr: E_FAIL,
                })
            } else {
                Ok(())
            }
        }
    }

    impl RegistrationSystem for FakeSystem {
        fn key_exists_hklm(&mut self, subkey: &str) -> SpikeResult<bool> {
            self.calls.push(format!("key_exists_hklm:{subkey}"));
            self.check("key_exists")?;
            Ok(self.keys.contains(subkey))
        }

        fn key_exists_hkcu(&mut self, subkey: &str) -> SpikeResult<bool> {
            self.calls.push(format!("key_exists_hkcu:{subkey}"));
            self.check("key_exists")?;
            Ok(self.hkcu_keys.contains(subkey))
        }

        fn create_hklm_key(&mut self, subkey: &str) -> SpikeResult<bool> {
            let step = if subkey == clsid_registry_subkey() {
                "create_clsid"
            } else {
                "create_inproc"
            };
            self.calls.push(format!("{step}:{subkey}"));
            self.check(step)?;
            if self.raced_in_on_create.as_deref() == Some(subkey) {
                self.keys.insert(subkey.to_owned());
                return Ok(false);
            }
            Ok(self.keys.insert(subkey.to_owned()))
        }

        fn set_hklm_string(&mut self, subkey: &str, name: &str, value: &str) -> SpikeResult<()> {
            let step = match (subkey == clsid_registry_subkey(), name) {
                (true, "") => "set_description",
                (false, "") => "set_dll",
                _ => "set_threading",
            };
            self.calls.push(format!("{step}:{name}"));
            self.check(step)?;
            self.values
                .insert((subkey.to_owned(), name.to_owned()), value.to_owned());
            Ok(())
        }

        fn delete_hklm_tree(&mut self, subkey: &str) -> SpikeResult<()> {
            let step = if subkey == tip_registry_subkey() {
                "delete_tip"
            } else {
                "delete_clsid"
            };
            self.calls.push(format!("{step}:{subkey}"));
            self.check(step)?;
            let prefix = format!(r"{subkey}\");
            self.keys.retain(|k| k != subkey && !k.starts_with(&prefix));
            self.values
                .retain(|(k, _), _| k != subkey && !k.starts_with(&prefix));
            Ok(())
        }

        fn delete_hkcu_tree(&mut self, subkey: &str) -> SpikeResult<()> {
            self.calls.push(format!("delete_hkcu:{subkey}"));
            self.check("delete_hkcu")?;
            self.hkcu_keys.remove(subkey);
            Ok(())
        }

        fn register_profile(&mut self, _dll_path: &str) -> SpikeResult<()> {
            self.calls.push("register_profile".into());
            self.keys.insert(tip_registry_subkey());
            self.check("register_profile")
        }

        fn register_category(&mut self) -> SpikeResult<()> {
            self.calls.push("register_category".into());
            self.check("register_category")
        }

        fn unregister_profile(&mut self) -> SpikeResult<()> {
            self.calls.push("unregister_profile".into());
            self.check("unregister_profile")
        }

        fn unregister_category(&mut self) -> SpikeResult<()> {
            self.calls.push("unregister_category".into());
            self.check("unregister_category")
        }
    }

    fn inproc_key() -> String {
        format!(r"{}\InprocServer32", clsid_registry_subkey())
    }

    fn value<'a>(system: &'a FakeSystem, subkey: &str, name: &str) -> Option<&'a str> {
        system
            .values
            .get(&(subkey.to_owned(), name.to_owned()))
            .map(String::as_str)
    }

    #[test]
    fn clsid_string_matches_registry_form() {
        assert_eq!(
            clsid_string(TIP_CLSID),
            "{c017369c-a817-40f9-9412-2d83cd27e764}"
        );
    }

    #[test]
    fn unknown_clsid_is_not_available() {
        let other = GUID::from_u128(1);
        let mut ppv: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid pointers to local values.
        let hr = unsafe { DllGetClassObject(&other, &IClassFactory::IID, &mut ppv) };
        assert_eq!(hr, CLASS_E_CLASSNOTAVAILABLE);
        assert!(ppv.is_null());
    }

    #[test]
    fn spike_clsid_yields_factory_that_creates_tip() {
        let clsid = tip_clsid();
        let mut ppv: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid pointers to local values.
        let hr = unsafe { DllGetClassObject(&clsid, &IClassFactory::IID, &mut ppv) };
        assert_eq!(hr, S_OK);
        assert!(!ppv.is_null());
        // SAFETY: `ppv` owns one reference from QueryInterface.
        let factory = unsafe { IClassFactory::from_raw(ppv) };
        // SAFETY: creates the TIP through the tested class factory.
        let tip: ITfTextInputProcessor = unsafe { factory.CreateInstance(None) }.unwrap();
        drop(tip);
        drop(factory);
    }

    #[test]
    fn factory_rejects_null_output_pointer() {
        let clsid = tip_clsid();
        let mut ppv: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid pointers to local values.
        let hr = unsafe { DllGetClassObject(&clsid, &IClassFactory::IID, &mut ppv) };
        assert_eq!(hr, S_OK);
        assert!(!ppv.is_null());
        // SAFETY: `ppv` owns one reference from QueryInterface.
        let factory = unsafe { IClassFactory::from_raw(ppv) };
        let raw = Interface::as_raw(&factory);
        // SAFETY: calls the class factory entry point with a null out pointer; it must reject
        // with E_POINTER without dereferencing that pointer.
        let hr = unsafe {
            (IClassFactory::vtable(&factory).CreateInstance)(
                raw,
                std::ptr::null_mut(),
                &ITfTextInputProcessor::IID,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(hr, E_POINTER);
        drop(factory);
    }

    #[test]
    fn registration_plan_rejects_missing_dll_file_before_any_write() {
        let missing = r"C:\Windows\System32\sev_does_not_exist_918273.dll";
        let err = plan_machine_registration(missing).unwrap_err();
        assert_eq!(err.step, "ValidateDllPath");
        assert_eq!(err.hr, E_INVALIDARG);
        let mut system = FakeSystem::default();
        let _ = register_with(&mut system, true, missing).unwrap_err();
        assert!(system.calls.is_empty());
        assert!(system.keys.is_empty());
        assert!(plan_machine_registration(ABS_DLL).is_ok());
    }

    #[test]
    fn registration_refuses_existing_tip_key_without_deleting_it() {
        let mut system = FakeSystem::default();
        system.keys.insert(tip_registry_subkey());
        let err = register_with(&mut system, true, ABS_DLL).unwrap_err();
        assert_eq!(err.step, "RefuseOverwrite");
        assert!(system.keys.contains(&tip_registry_subkey()));
        assert!(!system.keys.contains(&clsid_registry_subkey()));
    }

    #[test]
    fn rollback_does_not_delete_racy_tip_key_created_after_preflight() {
        let mut system = FakeSystem {
            raced_in_on_create: Some(tip_registry_subkey()),
            ..Default::default()
        };
        let err = register_with(&mut system, true, ABS_DLL).unwrap_err();
        assert_eq!(err.step, "RefuseOverwrite");
        assert!(system.keys.contains(&tip_registry_subkey()));
        assert!(!system.keys.contains(&clsid_registry_subkey()));
        assert!(
            !system
                .calls
                .iter()
                .any(|call| call == &format!("delete_tip:{}", tip_registry_subkey()))
        );
    }

    #[test]
    fn elevation_guard_rejects_non_elevated_registration() {
        let err = ensure_elevated(false).unwrap_err();
        assert_eq!(err.step, "ElevationRequired");
        assert_eq!(err.hr, E_ACCESSDENIED);
    }

    #[test]
    fn error_display_includes_step_and_hex_hresult() {
        let err = RegError {
            step: "RegisterProfile",
            hr: E_ACCESSDENIED,
        };
        assert_eq!(err.to_string(), "RegisterProfile failed (0x80070005)");
    }

    #[test]
    fn registration_plan_accepts_existing_absolute_dll_and_rejects_relative() {
        let relative = plan_machine_registration(r"relative\sev_tsf.dll").unwrap_err();
        assert_eq!(relative.step, "ValidateDllPath");
        let plan = plan_machine_registration(ABS_DLL).unwrap();
        assert_eq!(plan.dll_path, ABS_DLL);
        assert_eq!(plan.clsid_key, clsid_registry_subkey());
        assert_eq!(plan.inproc_key, inproc_key());
        assert_eq!(plan.tip_key, tip_registry_subkey());
    }

    #[test]
    fn registration_fails_before_writes_when_not_elevated() {
        let mut system = FakeSystem::default();
        let err = register_with(&mut system, false, ABS_DLL).unwrap_err();
        assert_eq!(err.step, "ElevationRequired");
        assert!(system.calls.is_empty());
        assert!(system.keys.is_empty());
    }

    #[test]
    fn registration_refuses_existing_probe_keys_without_overwriting() {
        let mut system = FakeSystem::default();
        system.keys.insert(tip_registry_subkey());
        let err = register_with(&mut system, true, ABS_DLL).unwrap_err();
        assert_eq!(err.step, "RefuseOverwrite");
        assert_eq!(system.keys.len(), 1);
        assert!(system.values.is_empty());
    }

    #[test]
    fn registration_refuses_legacy_hkcu_probe_state() {
        let mut system = FakeSystem::default();
        system.hkcu_keys.insert(clsid_registry_subkey());
        let err = register_with(&mut system, true, ABS_DLL).unwrap_err();
        assert_eq!(err.step, "RefuseLegacyHkcu");
        assert_eq!(
            system.calls,
            [format!("key_exists_hkcu:{}", clsid_registry_subkey())]
        );
    }

    #[test]
    fn registration_success_writes_machine_wide_clsid_profile_and_category() {
        let mut system = FakeSystem::default();
        register_with(&mut system, true, ABS_DLL).unwrap();
        assert_eq!(
            value(&system, &clsid_registry_subkey(), ""),
            Some(TIP_DESCRIPTION)
        );
        assert_eq!(value(&system, &inproc_key(), ""), Some(ABS_DLL));
        assert_eq!(
            value(&system, &inproc_key(), "ThreadingModel"),
            Some("Apartment")
        );
        assert!(system.keys.contains(&tip_registry_subkey()));
        assert!(system.hkcu_keys.is_empty());
        assert_eq!(
            system.calls,
            [
                format!("key_exists_hkcu:{}", clsid_registry_subkey()),
                format!("key_exists_hklm:{}", clsid_registry_subkey()),
                format!("key_exists_hklm:{}", inproc_key()),
                format!("key_exists_hklm:{}", tip_registry_subkey()),
                format!("create_clsid:{}", clsid_registry_subkey()),
                format!("create_inproc:{}", inproc_key()),
                "set_description:".to_owned(),
                "set_dll:".to_owned(),
                "set_threading:ThreadingModel".to_owned(),
                format!("create_inproc:{}", tip_registry_subkey()),
                "register_profile".to_owned(),
                "register_category".to_owned(),
            ]
        );
    }

    #[test]
    fn registration_rolls_back_all_probe_state_on_category_failure() {
        let mut system = FakeSystem {
            fail: Some("register_category"),
            ..Default::default()
        };
        let err = register_with(&mut system, true, ABS_DLL).unwrap_err();
        assert_eq!(err.step, "FakeFailure");
        assert!(system.keys.is_empty());
        assert!(system.values.is_empty());
        assert_eq!(
            &system.calls[10..],
            [
                "register_profile".to_owned(),
                "register_category".to_owned(),
                "unregister_category".to_owned(),
                "unregister_profile".to_owned(),
                format!("delete_tip:{}", tip_registry_subkey()),
                format!("delete_clsid:{}", clsid_registry_subkey()),
            ]
        );
    }

    #[test]
    fn registration_rolls_back_partial_profile_and_clsid_on_profile_failure() {
        let mut system = FakeSystem {
            fail: Some("register_profile"),
            ..Default::default()
        };
        let err = register_with(&mut system, true, ABS_DLL).unwrap_err();
        assert_eq!(err.step, "FakeFailure");
        assert!(system.keys.is_empty());
        assert!(system.values.is_empty());
        assert_eq!(
            &system.calls[9..],
            [
                "create_inproc:Software\\Microsoft\\CTF\\TIP\\{c017369c-a817-40f9-9412-2d83cd27e764}".to_owned(),
                "register_profile".to_owned(),
                "unregister_profile".to_owned(),
                format!("delete_tip:{}", tip_registry_subkey()),
                format!("delete_clsid:{}", clsid_registry_subkey()),
            ]
        );
    }

    #[test]
    fn registration_rolls_back_clsid_only_on_set_value_failure() {
        let mut system = FakeSystem {
            fail: Some("set_dll"),
            ..Default::default()
        };
        let err = register_with(&mut system, true, ABS_DLL).unwrap_err();
        assert_eq!(err.step, "FakeFailure");
        assert!(system.keys.is_empty());
        assert!(system.values.is_empty());
        assert_eq!(
            &system.calls[6..],
            [
                "set_description:".to_owned(),
                "set_dll:".to_owned(),
                format!("delete_clsid:{}", clsid_registry_subkey()),
            ]
        );
    }

    #[test]
    fn unregister_refuses_before_writes_when_not_elevated() {
        let mut system = FakeSystem::default();
        let err = unregister_with(&mut system, false).unwrap_err();
        assert_eq!(err.step, "ElevationRequired");
        assert!(system.calls.is_empty());
    }

    #[test]
    fn unregister_reports_tsf_errors_after_running_all_cleanup_steps() {
        for failure in ["unregister_category", "unregister_profile"] {
            let mut system = FakeSystem {
                fail: Some(failure),
                ..Default::default()
            };
            system.keys.insert(clsid_registry_subkey());
            system.keys.insert(tip_registry_subkey());
            system.hkcu_keys.insert(clsid_registry_subkey());
            let err = unregister_with(&mut system, true).unwrap_err();
            assert_eq!(err.step, "FakeFailure");
            assert!(system.keys.is_empty());
            assert!(system.hkcu_keys.is_empty());
            assert_eq!(
                system.calls,
                [
                    "unregister_category".to_owned(),
                    "unregister_profile".to_owned(),
                    format!("delete_tip:{}", tip_registry_subkey()),
                    format!("delete_clsid:{}", clsid_registry_subkey()),
                    format!("delete_hkcu:{}", clsid_registry_subkey()),
                ]
            );
        }
    }

    #[test]
    fn unregister_reports_first_registry_error_after_running_cleanup() {
        let mut system = FakeSystem {
            fail: Some("delete_clsid"),
            ..Default::default()
        };
        let err = unregister_with(&mut system, true).unwrap_err();
        assert_eq!(err.step, "FakeFailure");
        assert_eq!(
            &system.calls[3..],
            [
                format!("delete_clsid:{}", clsid_registry_subkey()),
                format!("delete_hkcu:{}", clsid_registry_subkey()),
            ]
        );
    }
}
