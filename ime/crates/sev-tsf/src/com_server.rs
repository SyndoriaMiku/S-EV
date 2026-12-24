//! COM class factory and DLL entry points for the S-EV TSF text service.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_POINTER, HINSTANCE, HMODULE,
    S_FALSE, S_OK, TRUE,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement};

static MODULE: AtomicIsize = AtomicIsize::new(0);
static LIVE_OBJECTS: AtomicU32 = AtomicU32::new(0);
static LOCK_COUNT: AtomicU32 = AtomicU32::new(0);

const DLL_PROCESS_ATTACH: u32 = 1;

pub(crate) struct LiveGuard;

impl LiveGuard {
    pub(crate) fn new() -> Self {
        LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
        LiveGuard
    }
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn live_objects() -> u32 {
    LIVE_OBJECTS.load(Ordering::SeqCst)
}

pub(crate) fn module_path() -> Result<String> {
    let mut buf = [0u16; 1024];
    let raw = MODULE.load(Ordering::Relaxed);
    let module = if raw == 0 {
        None
    } else {
        Some(HMODULE(raw as *mut c_void))
    };
    // SAFETY: buffer is valid for `buf.len()` UTF-16 units.
    let len = unsafe { GetModuleFileNameW(module, &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(windows::core::Error::from_thread());
    }
    Ok(String::from_utf16_lossy(&buf[..len]))
}

fn guard(f: impl FnOnce() -> HRESULT) -> HRESULT {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(E_FAIL)
}

fn guard_result<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(E_FAIL.into()))
}

#[implement(IClassFactory)]
struct Factory {
    _live: LiveGuard,
}

impl Factory {
    fn new() -> Self {
        Self {
            _live: LiveGuard::new(),
        }
    }
}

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
            let tip: IUnknown = crate::input_processor::create_tip();
            // SAFETY: COM passes valid `riid`/`ppvobject`; query writes on success.
            unsafe { tip.query(riid, ppvobject).ok() }
        })
    }

    fn LockServer(&self, flock: BOOL) -> Result<()> {
        guard_result(|| {
            if flock.as_bool() {
                LOCK_COUNT.fetch_add(1, Ordering::SeqCst);
            } else {
                let mut current = LOCK_COUNT.load(Ordering::SeqCst);
                while current > 0 {
                    match LOCK_COUNT.compare_exchange(
                        current,
                        current - 1,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    ) {
                        Ok(_) => break,
                        Err(actual) => current = actual,
                    }
                }
            }
            Ok(())
        })
    }
}

/// COM entry point: returns the class factory for the S-EV TSF CLSID only.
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
        // SAFETY: caller passes valid pointers, checked above.
        unsafe {
            *ppv = std::ptr::null_mut();
            if *rclsid != crate::registration::tip_clsid() {
                return CLASS_E_CLASSNOTAVAILABLE;
            }
            let factory: IClassFactory = Factory::new().into();
            factory.query(riid, ppv)
        }
    })
}

/// # Safety
/// Called by COM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    guard(|| {
        if LIVE_OBJECTS.load(Ordering::SeqCst) == 0 && LOCK_COUNT.load(Ordering::SeqCst) == 0 {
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
    guard(|| match crate::registration::register_machine_tip() {
        Ok(()) => S_OK,
        Err(error) => error.hr,
    })
}

/// # Safety
/// Called by regsvr32 or the host.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllUnregisterServer() -> HRESULT {
    guard(|| match crate::registration::unregister_machine_tip() {
        Ok(()) => S_OK,
        Err(error) => error.hr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_guard_in_com_boundary_returns_e_fail() {
        let hr = guard(|| panic!("test panic"));
        assert_eq!(hr, E_FAIL);
        let result: Result<()> = guard_result(|| panic!("test panic"));
        assert_eq!(result.unwrap_err().code(), E_FAIL);
    }
}
