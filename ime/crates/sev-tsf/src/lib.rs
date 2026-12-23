//! Task 1 spike: a no-op x64 TSF text input processor (TIP) used only to verify
//! HKCU registration and activation. Not production code; see docs/tsf-spike.md.

use std::ffi::c_void;
use std::iter::once;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_POINTER, ERROR_SUCCESS, HINSTANCE,
    HMODULE, S_FALSE, S_OK, TRUE,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IClassFactory, IClassFactory_Impl,
};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles, GUID_TFCAT_TIP_KEYBOARD, ITfCategoryMgr,
    ITfInputProcessorProfileMgr, ITfTextInputProcessor, ITfTextInputProcessor_Impl, ITfThreadMgr,
};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, PCWSTR, Ref, Result, implement};

/// Spike-only CLSID and profile GUID (not the product's final identifiers).
const TIP_CLSID: u128 = 0xc017369c_a817_40f9_9412_2d83cd27e764;
const TIP_PROFILE: u128 = 0xb138dd05_068e_4f59_83df_1baeecb7ae38;
/// vi-VN; the profile is never enabled by default.
const LANGID_VI_VN: u16 = 0x042A;
const TIP_DESCRIPTION: &str = "S-EV TSF spike";

const DLL_PROCESS_ATTACH: u32 = 1;

/// Auto-reset event, in the current logon session, that `Activate` signals so the
/// probe can report activation without recording any typed content.
pub const ACTIVATION_EVENT: &str = r"Local\sev-tsf-spike-activated";

static MODULE: AtomicIsize = AtomicIsize::new(0);
static LIVE_OBJECTS: AtomicU32 = AtomicU32::new(0);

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

/// Runs `f` and converts a panic into `E_FAIL`, so no panic crosses the COM ABI.
fn guard(f: impl FnOnce() -> HRESULT) -> HRESULT {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(E_FAIL)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(once(0)).collect()
}

fn as_bytes(w: &[u16]) -> &[u8] {
    // SAFETY: u16 has no padding; the byte view covers exactly the same memory.
    unsafe { std::slice::from_raw_parts(w.as_ptr().cast(), w.len() * 2) }
}

fn clsid_key() -> String {
    format!(r"Software\Classes\CLSID\{}", clsid_string(TIP_CLSID))
}

/// Writes a REG_SZ value under `HKEY_CURRENT_USER`. This is the only registry write this crate makes.
fn set_hkcu_string(subkey: &str, name: &str, value: &str) -> Result<()> {
    let subkey = wide(subkey);
    let name = wide(name);
    let data = wide(value);
    // SAFETY: all buffers are NUL-terminated UTF-16 and live for the duration of the calls.
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
        .ok()?;
        let written = RegSetValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            REG_SZ,
            Some(as_bytes(&data)),
        )
        .ok();
        let _ = RegCloseKey(key);
        written
    }
}

/// Registers the spike TIP for the current user. `dll_path` is the full path of `sev_tsf.dll`.
pub fn register_user_tip(dll_path: &str) -> Result<()> {
    let clsid = clsid_key();
    let inproc = format!(r"{clsid}\InprocServer32");
    set_hkcu_string(&clsid, "", TIP_DESCRIPTION)?;
    set_hkcu_string(&inproc, "", dll_path)?;
    set_hkcu_string(&inproc, "ThreadingModel", "Apartment")?;

    let desc: Vec<u16> = TIP_DESCRIPTION.encode_utf16().collect();
    let icon: Vec<u16> = dll_path.encode_utf16().collect();
    // SAFETY: COM calls with valid, in-scope GUIDs and slices; COM is initialized by the caller.
    unsafe {
        let profiles: ITfInputProcessorProfileMgr =
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?;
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
        )?;
        let categories: ITfCategoryMgr =
            CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)?;
        categories.RegisterCategory(&tip_clsid(), &GUID_TFCAT_TIP_KEYBOARD, &tip_clsid())?;
    }
    Ok(())
}

/// Removes everything `register_user_tip` wrote.
pub fn unregister_user_tip() -> Result<()> {
    // SAFETY: as in `register_user_tip`.
    unsafe {
        let profiles: ITfInputProcessorProfileMgr =
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?;
        profiles.UnregisterProfile(&tip_clsid(), LANGID_VI_VN, &tip_profile(), 0)?;
        let categories: ITfCategoryMgr =
            CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)?;
        categories.UnregisterCategory(&tip_clsid(), &GUID_TFCAT_TIP_KEYBOARD, &tip_clsid())?;
        let subkey = wide(&clsid_key());
        RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr())).ok()?;
    }
    Ok(())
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

/// The TIP object. It does nothing to keyboard input: it only reports activation to the debugger.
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
            // SAFETY: COM passes valid `riid`/`ppvobject`; `query` writes the interface on success.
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
    guard(|| match module_path().and_then(|p| register_user_tip(&p)) {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    })
}

/// # Safety
/// Called by regsvr32 or the host.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllUnregisterServer() -> HRESULT {
    guard(|| match unregister_user_tip() {
        Ok(()) => S_OK,
        Err(e) => e.code(),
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
        let clsid = tip_clsid();
        let mut ppv: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid pointers to local values.
        let hr = unsafe { DllGetClassObject(&clsid, &IClassFactory::IID, &mut ppv) };
        assert_eq!(hr, S_OK);
        assert!(!ppv.is_null());
        // SAFETY: `ppv` was produced by a successful QueryInterface, so it owns one reference.
        let factory = unsafe { IClassFactory::from_raw(ppv) };
        // SAFETY: activation is through the tested class factory and requests the TIP interface.
        let tip: ITfTextInputProcessor = unsafe { factory.CreateInstance(None) }.unwrap();
        drop(tip);
        drop(factory);
    }
}
