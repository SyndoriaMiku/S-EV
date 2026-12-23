//! Task 1 spike: a no-op x64 TSF text input processor (TIP) used only to verify
//! registration and activation. Not production code; see docs/tsf-spike.md.

use std::ffi::c_void;
use std::fmt;
use std::iter::once;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_ACCESSDENIED, E_FAIL, E_POINTER,
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, HINSTANCE, HMODULE, S_FALSE, S_OK,
    TRUE,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegDeleteTreeW, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
use windows::Win32::UI::TextServices::{
    ITfTextInputProcessor, ITfTextInputProcessor_Impl, ITfThreadMgr,
};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, PCWSTR, Ref, Result, implement};

/// Spike-only CLSID (not the product's final identifier).
const TIP_CLSID: u128 = 0xc017369c_a817_40f9_9412_2d83cd27e764;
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

fn guard(f: impl FnOnce() -> HRESULT) -> HRESULT {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(E_FAIL)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(once(0)).collect()
}

fn clsid_key() -> String {
    format!(r"Software\Classes\CLSID\{}", clsid_string(TIP_CLSID))
}

/// Refuses before any registry or TSF API call. TSF's profile registration API writes
/// machine-wide profile metadata under HKLM, outside the approved HKCU-only scope.
pub fn register_user_tip(_dll_path: &str) -> SpikeResult<()> {
    Err(RegError {
        step: "RegisterProfile (requires machine-wide TSF registration)",
        hr: E_ACCESSDENIED,
    })
}

/// Removes partial state left by the earlier probe version. This touches only the probe's
/// unique HKCU CLSID tree; missing keys are harmless and repeated cleanup is safe.
pub fn unregister_user_tip() -> SpikeResult<()> {
    let subkey = wide(&clsid_key());
    // SAFETY: NUL-terminated path under HKCU, using the spike's unique CLSID only.
    let code = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr())) };
    if code == ERROR_SUCCESS || code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND {
        Ok(())
    } else {
        Err(RegError {
            step: "DeleteHKCUClsid",
            hr: HRESULT::from_win32(code.0),
        })
    }
}

/// Reports whether the spike CLSID key exists under HKCU. It does not show activation state.
pub fn user_tip_registered() -> bool {
    let subkey = wide(&clsid_key());
    let mut key = HKEY::default();
    // SAFETY: valid NUL-terminated subkey; the key handle is closed on success.
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        ) == ERROR_SUCCESS
        {
            let _ = RegCloseKey(key);
            true
        } else {
            false
        }
    }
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
            let _ = windows::Win32::Foundation::CloseHandle(event);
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
            if *rclsid != GUID::from_u128(TIP_CLSID) {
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
        let clsid = GUID::from_u128(TIP_CLSID);
        let mut ppv: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid pointers to local values.
        let hr = unsafe { DllGetClassObject(&clsid, &IClassFactory::IID, &mut ppv) };
        assert_eq!(hr, S_OK);
        assert!(!ppv.is_null());
        // SAFETY: `ppv` owns the reference returned by QueryInterface.
        let factory = unsafe { IClassFactory::from_raw(ppv) };
        // SAFETY: requests the TIP interface through the class factory.
        let tip: ITfTextInputProcessor = unsafe { factory.CreateInstance(None) }.unwrap();
        drop(tip);
        drop(factory);
    }

    #[test]
    fn registration_refuses_without_registry_mutation() {
        let err = register_user_tip(r"C:\S-EV\sev_tsf.dll").unwrap_err();
        assert_eq!(
            err.step,
            "RegisterProfile (requires machine-wide TSF registration)"
        );
        assert_eq!(err.hr, E_ACCESSDENIED);
        assert_eq!(
            err.to_string(),
            "RegisterProfile (requires machine-wide TSF registration) failed (0x80070005)"
        );
    }
}
