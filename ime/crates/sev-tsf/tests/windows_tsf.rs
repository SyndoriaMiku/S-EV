//! Automated Windows TSF checks. No HKLM writes, UAC prompts, or user-app automation occur here.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use sev_config::{Backend, Config};
use sev_tsf::{
    CompositionHost, DllCanUnloadNow, DllGetClassObject, KeyInput, KeyIntent, MAX_WORD_CHARS,
    RegistrationSystem, TextService, TsfError, config_allows, live_objects, process_basename,
    register_machine_tip_with, unregister_machine_tip_with,
};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, E_ACCESSDENIED, E_INVALIDARG, E_POINTER, HWND, LPARAM, S_FALSE,
    S_OK, WPARAM,
};
use windows::Win32::System::Com::IClassFactory;
use windows::Win32::UI::TextServices::{
    IEnumTfDocumentMgrs, IEnumTfFunctionProviders, ITfCompartmentMgr, ITfContext, ITfDocumentMgr,
    ITfFunctionProvider, ITfKeyEventSink, ITfKeystrokeMgr, ITfKeystrokeMgr_Impl,
    ITfTextInputProcessor, ITfTextInputProcessorEx, ITfThreadMgr, ITfThreadMgr_Impl,
    TF_PRESERVEDKEY,
};
use windows::core::{BOOL, BSTR, GUID, IUnknown, Interface, Ref, implement};

static SERIAL: Mutex<()> = Mutex::new(());

const ABS_DLL: &str = r"C:\Windows\System32\ole32.dll";

#[derive(Default)]
struct FakeSystem {
    calls: Vec<String>,
    keys: BTreeMap<String, bool>,
    values: BTreeMap<(String, String), String>,
    fail: Option<&'static str>,
}

impl FakeSystem {
    fn check(&self, step: &str) -> Result<(), TsfError> {
        if self.fail == Some(step) {
            Err(TsfError {
                step: "FakeFailure",
                hr: windows::Win32::Foundation::E_FAIL,
            })
        } else {
            Ok(())
        }
    }
}

impl RegistrationSystem for FakeSystem {
    fn key_exists_hklm(&mut self, subkey: &str) -> Result<bool, TsfError> {
        self.calls.push(format!("exists_hklm:{subkey}"));
        self.check("exists")?;
        Ok(*self.keys.get(&format!("hklm:{subkey}")).unwrap_or(&false))
    }

    fn key_exists_hkcu(&mut self, subkey: &str) -> Result<bool, TsfError> {
        self.calls.push(format!("exists_hkcu:{subkey}"));
        self.check("exists")?;
        Ok(false)
    }

    fn create_hklm_key(&mut self, subkey: &str) -> Result<bool, TsfError> {
        self.calls.push(format!("create:{subkey}"));
        self.check("create")?;
        Ok(self.keys.insert(format!("hklm:{subkey}"), true).is_none())
    }

    fn set_hklm_string(&mut self, subkey: &str, name: &str, value: &str) -> Result<(), TsfError> {
        self.calls.push(format!("set:{subkey}:{name}"));
        self.check("set")?;
        self.values
            .insert((subkey.to_owned(), name.to_owned()), value.to_owned());
        Ok(())
    }

    fn delete_hklm_tree(&mut self, subkey: &str) -> Result<(), TsfError> {
        self.calls.push(format!("delete_hklm:{subkey}"));
        self.check("delete")?;
        let prefix = format!("hklm:{subkey}");
        self.keys
            .retain(|key, _| key != &prefix && !key.starts_with(&(prefix.clone() + "\\")));
        self.values
            .retain(|(key, _), _| key != subkey && !key.starts_with(&(subkey.to_owned() + "\\")));
        Ok(())
    }

    fn delete_hkcu_tree(&mut self, subkey: &str) -> Result<(), TsfError> {
        self.calls.push(format!("delete_hkcu:{subkey}"));
        self.check("delete_hkcu")?;
        Ok(())
    }

    fn register_profile(&mut self, _dll_path: &str) -> Result<(), TsfError> {
        self.calls.push("register_profile".into());
        self.check("register_profile")
    }

    fn register_category(&mut self) -> Result<(), TsfError> {
        self.calls.push("register_category".into());
        self.check("register_category")
    }

    fn unregister_profile(&mut self) -> Result<(), TsfError> {
        self.calls.push("unregister_profile".into());
        self.check("unregister_profile")
    }

    fn unregister_category(&mut self) -> Result<(), TsfError> {
        self.calls.push("unregister_category".into());
        self.check("unregister_category")
    }
}

#[test]
fn non_elevated_registration_and_unregistration_fail_before_any_write() {
    let mut system = FakeSystem::default();
    let err = register_machine_tip_with(&mut system, false, ABS_DLL).unwrap_err();
    assert_eq!(err.step, "ElevationRequired");
    assert_eq!(err.hr, E_ACCESSDENIED);
    assert!(
        system.calls.is_empty(),
        "no registry/TSF calls before elevation guard"
    );

    let err = unregister_machine_tip_with(&mut system, false).unwrap_err();
    assert_eq!(err.step, "ElevationRequired");
    assert_eq!(err.hr, E_ACCESSDENIED);
    assert!(system.calls.is_empty());
}

#[test]
fn elevated_registration_follows_machine_wide_sequence_and_rolls_back_on_failure() {
    let mut system = FakeSystem::default();
    register_machine_tip_with(&mut system, true, ABS_DLL).unwrap();
    assert!(system.calls.iter().any(|c| c == "register_profile"));
    assert!(system.calls.iter().any(|c| c == "register_category"));
    assert!(
        system.values.values().any(|value| value == ABS_DLL),
        "HKLM InprocServer32 stores the fixed absolute DLL path"
    );
    assert!(system.calls[0].starts_with("exists_hkcu:"));

    let mut failing = FakeSystem {
        fail: Some("register_profile"),
        ..Default::default()
    };
    let err = register_machine_tip_with(&mut failing, true, ABS_DLL).unwrap_err();
    assert_eq!(err.step, "FakeFailure");
    assert!(failing.calls.iter().any(|c| c == "unregister_profile"));
    assert!(failing.keys.values().all(|exists| !exists));

    let mut missing = FakeSystem::default();
    let err = register_machine_tip_with(&mut missing, true, r"C:\Nope\missing.dll").unwrap_err();
    assert_eq!(err.step, "ValidateDllPath");
    assert_eq!(err.hr, E_INVALIDARG);
    assert!(missing.calls.is_empty());
}

#[derive(Default)]
struct FakeThreadMgrState {
    advised: Vec<(u32, bool)>,
    unadvised: Vec<u32>,
}

#[implement(ITfThreadMgr, ITfKeystrokeMgr)]
struct FakeThreadMgr {
    state: Arc<Mutex<FakeThreadMgrState>>,
}

impl ITfThreadMgr_Impl for FakeThreadMgr_Impl {
    fn Activate(&self) -> windows::core::Result<u32> {
        Ok(1)
    }
    fn Deactivate(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn CreateDocumentMgr(&self) -> windows::core::Result<ITfDocumentMgr> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    fn EnumDocumentMgrs(&self) -> windows::core::Result<IEnumTfDocumentMgrs> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    fn GetFocus(&self) -> windows::core::Result<ITfDocumentMgr> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    fn SetFocus(&self, _pdimfocus: Ref<ITfDocumentMgr>) -> windows::core::Result<()> {
        Ok(())
    }
    fn AssociateFocus(
        &self,
        _hwnd: HWND,
        _pdimnew: Ref<ITfDocumentMgr>,
    ) -> windows::core::Result<ITfDocumentMgr> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    fn IsThreadFocus(&self) -> windows::core::Result<BOOL> {
        Ok(BOOL(1))
    }
    fn GetFunctionProvider(
        &self,
        _clsid: *const GUID,
    ) -> windows::core::Result<ITfFunctionProvider> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    fn EnumFunctionProviders(&self) -> windows::core::Result<IEnumTfFunctionProviders> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    fn GetGlobalCompartment(&self) -> windows::core::Result<ITfCompartmentMgr> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
}

impl ITfKeystrokeMgr_Impl for FakeThreadMgr_Impl {
    fn AdviseKeyEventSink(
        &self,
        tid: u32,
        _psink: Ref<ITfKeyEventSink>,
        fforeground: BOOL,
    ) -> windows::core::Result<()> {
        self.state
            .lock()
            .unwrap()
            .advised
            .push((tid, fforeground.as_bool()));
        Ok(())
    }

    fn UnadviseKeyEventSink(&self, tid: u32) -> windows::core::Result<()> {
        self.state.lock().unwrap().unadvised.push(tid);
        Ok(())
    }

    fn GetForeground(&self) -> windows::core::Result<GUID> {
        Ok(GUID::from_u128(0))
    }

    fn TestKeyDown(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows::core::Result<BOOL> {
        Ok(BOOL(0))
    }

    fn TestKeyUp(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows::core::Result<BOOL> {
        Ok(BOOL(0))
    }

    fn KeyDown(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows::core::Result<BOOL> {
        Ok(BOOL(0))
    }

    fn KeyUp(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows::core::Result<BOOL> {
        Ok(BOOL(0))
    }

    fn GetPreservedKey(
        &self,
        _pic: Ref<ITfContext>,
        _pprekey: *const TF_PRESERVEDKEY,
    ) -> windows::core::Result<GUID> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }

    fn IsPreservedKey(
        &self,
        _rguid: *const GUID,
        _pprekey: *const TF_PRESERVEDKEY,
    ) -> windows::core::Result<BOOL> {
        Ok(BOOL(0))
    }

    fn PreserveKey(
        &self,
        _tid: u32,
        _rguid: *const GUID,
        _prekey: *const TF_PRESERVEDKEY,
        _pchdesc: &windows::core::PCWSTR,
        _cchdesc: u32,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn UnpreserveKey(
        &self,
        _rguid: *const GUID,
        _pprekey: *const TF_PRESERVEDKEY,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn SetPreservedKeyDescription(
        &self,
        _rguid: *const GUID,
        _pchdesc: &windows::core::PCWSTR,
        _cchdesc: u32,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn GetPreservedKeyDescription(&self, _rguid: *const GUID) -> windows::core::Result<BSTR> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }

    fn SimulatePreservedKey(
        &self,
        _pic: Ref<ITfContext>,
        _rguid: *const GUID,
    ) -> windows::core::Result<BOOL> {
        Ok(BOOL(0))
    }
}

fn create_factory() -> (IClassFactory, *mut c_void) {
    let mut ppv: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid pointers to local values; the returned factory owns one reference.
    let hr = unsafe {
        DllGetClassObject(
            &GUID::from_u128(0x8f6c5e20_4e9a_4e7b_9f1c_3d2a1b7c9e01),
            &IClassFactory::IID,
            &mut ppv,
        )
    };
    assert_eq!(hr, S_OK);
    assert!(!ppv.is_null());
    // SAFETY: ppv owns one interface reference returned by DllGetClassObject.
    let factory = unsafe { IClassFactory::from_raw(ppv) };
    (factory, ppv)
}

#[test]
fn com_factory_and_tip_interfaces_support_activation_and_deactivation() {
    let _serial = SERIAL.lock().unwrap();
    assert_eq!(live_objects(), 0);
    let (factory, _) = create_factory();
    assert_eq!(live_objects(), 1);

    // SAFETY: factory is a live COM object on this thread.
    let tip: IUnknown = unsafe { factory.CreateInstance(None) }.unwrap();
    assert_eq!(live_objects(), 2);
    let ex: ITfTextInputProcessorEx = tip.cast().unwrap();
    let key: ITfKeyEventSink = tip.cast().unwrap();

    let state = Arc::new(Mutex::new(FakeThreadMgrState::default()));
    let fake = FakeThreadMgr {
        state: Arc::clone(&state),
    };
    let tim: ITfThreadMgr = fake.into();

    // SAFETY: fake thread manager is a live COM object on this thread.
    unsafe { ex.ActivateEx(&tim, 0x1234, 0) }.unwrap();
    {
        let state = state.lock().unwrap();
        assert_eq!(state.advised, vec![(0x1234, true)]);
    }
    // SAFETY: deactivates the same TIP instance.
    unsafe { ex.Deactivate() }.unwrap();
    assert_eq!(state.lock().unwrap().unadvised, vec![0x1234]);

    drop(ex);
    drop(key);
    drop(tim);
    drop(tip);
    drop(factory);
    assert_eq!(live_objects(), 0);
    // SAFETY: no additional parameters; pure loader query.
    assert_eq!(unsafe { DllCanUnloadNow() }, S_OK);
}

#[test]
fn com_factory_rejects_unknown_clsid_and_bad_pointers_without_panicking() {
    let _serial = SERIAL.lock().unwrap();
    let mut ppv: *mut c_void = std::ptr::null_mut();
    let unknown = GUID::from_u128(1);
    // SAFETY: valid local pointers; unknown CLSID returns CLASS_E_CLASSNOTAVAILABLE.
    let hr = unsafe { DllGetClassObject(&unknown, &IClassFactory::IID, &mut ppv) };
    assert_eq!(hr, CLASS_E_CLASSNOTAVAILABLE);
    assert!(ppv.is_null());

    let clsid = GUID::from_u128(0x8f6c5e20_4e9a_4e7b_9f1c_3d2a1b7c9e01);
    // SAFETY: null output pointer is rejected before dereference.
    let hr = unsafe { DllGetClassObject(&clsid, &IClassFactory::IID, std::ptr::null_mut()) };
    assert_eq!(hr, E_POINTER);

    let (factory, _) = create_factory();
    let raw = windows::core::Interface::as_raw(&factory);
    // SAFETY: calls CreateInstance with null output pointer, which must return E_POINTER.
    let hr = unsafe {
        (IClassFactory::vtable(&factory).CreateInstance)(
            raw,
            std::ptr::null_mut(),
            &ITfTextInputProcessorEx::IID,
            std::ptr::null_mut(),
        )
    };
    assert_eq!(hr, E_POINTER);
    drop(factory);
    assert_eq!(live_objects(), 0);
}

#[test]
fn lock_server_keeps_the_com_server_alive_until_unlocked() {
    let _serial = SERIAL.lock().unwrap();
    let (factory, _) = create_factory();
    // SAFETY: locks the in-process server; no other lock is outstanding.
    unsafe { factory.LockServer(true) }.unwrap();
    drop(factory);
    // SAFETY: pure loader query.
    assert_eq!(unsafe { DllCanUnloadNow() }, S_FALSE);

    let (factory, _) = create_factory();
    // SAFETY: releases the lock requested above.
    unsafe { factory.LockServer(false) }.unwrap();
    drop(factory);
    // SAFETY: pure loader query.
    assert_eq!(unsafe { DllCanUnloadNow() }, S_OK);
    assert_eq!(live_objects(), 0);
}

#[derive(Default)]
struct FakeHost {
    composition: String,
    suggestion: String,
    set_calls: Vec<String>,
    end_calls: u32,
    fail_next: bool,
}

impl CompositionHost for FakeHost {
    fn set_text(&mut self, text: &str) -> Result<(), ()> {
        self.set_calls.push(text.to_owned());
        if self.fail_next {
            self.fail_next = false;
            return Err(());
        }
        self.composition = text.to_owned();
        Ok(())
    }

    fn end(&mut self) -> Result<(), ()> {
        self.end_calls += 1;
        if self.fail_next {
            self.fail_next = false;
            return Err(());
        }
        self.composition.clear();
        Ok(())
    }
}

fn letter(c: char) -> KeyInput {
    KeyInput {
        active: true,
        chord: false,
        modifier_only: false,
        translated: Some(c),
        backspace: false,
    }
}

fn backspace() -> KeyInput {
    KeyInput {
        active: true,
        chord: false,
        modifier_only: false,
        translated: None,
        backspace: true,
    }
}

fn type_raw(service: &mut TextService, host: &mut FakeHost, raw: &str) {
    for c in raw.chars() {
        let intent = service.classify(letter(c));
        assert!(
            matches!(intent, KeyIntent::Letter(_)),
            "letter {c:?} should be consumed, got {intent:?}"
        );
        assert_eq!(service.apply_key(intent, host), Ok(true));
    }
}

#[test]
fn key_filtering_passes_through_boundaries_modifiers_disabled_and_excluded_apps() {
    let service = TextService::default();
    assert_eq!(service.classify(letter('a')), KeyIntent::Letter('a'));
    assert_eq!(service.classify(letter('A')), KeyIntent::Letter('A'));
    assert_eq!(service.classify(letter(' ')), KeyIntent::End);
    assert_eq!(service.classify(letter('1')), KeyIntent::End);
    assert_eq!(service.classify(letter('é')), KeyIntent::End);
    assert_eq!(service.classify(backspace()), KeyIntent::Pass);

    let mut chord = letter('a');
    chord.chord = true;
    assert_eq!(service.classify(chord), KeyIntent::End);

    let shift = KeyInput {
        active: true,
        chord: false,
        modifier_only: true,
        translated: None,
        backspace: false,
    };
    assert_eq!(service.classify(shift), KeyIntent::Pass);

    let mut disabled = letter('a');
    disabled.active = false;
    assert_eq!(service.classify(disabled), KeyIntent::End);

    let tsf = Config {
        backend: Backend::Tsf,
        ..Default::default()
    };
    assert!(config_allows(&tsf, Some("notepad.exe")));
    assert!(!config_allows(&Config::default(), Some("notepad.exe")));
    assert!(!config_allows(
        &Config {
            enabled: false,
            backend: Backend::Tsf,
            ..Default::default()
        },
        Some("notepad.exe")
    ));
    assert!(!config_allows(
        &Config {
            backend: Backend::Tsf,
            excluded_apps: vec!["code.exe".into()],
            ..Default::default()
        },
        Some("CODE.EXE")
    ));
    assert!(!config_allows(&tsf, None));
    assert_eq!(
        process_basename(r"C:\Windows\System32\NOTEPAD.EXE"),
        "notepad.exe"
    );
}

#[test]
fn telex_composition_edits_and_backspace_edit_exactly_once() {
    let mut service = TextService::default();
    let mut host = FakeHost::default();
    type_raw(&mut service, &mut host, "tieengs");
    assert_eq!(host.composition, "tiếng");
    assert!(service.has_composition());
    assert_eq!(service.shown(), "tiếng");

    assert_eq!(service.classify(backspace()), KeyIntent::Backspace);
    let before = host.set_calls.len();
    assert_eq!(service.apply_key(KeyIntent::Backspace, &mut host), Ok(true));
    assert_eq!(host.set_calls.len(), before + 1, "one Backspace edit only");
    assert_eq!(host.composition, sev_core::transform("tieeng"));

    // Backspace all the way down to an empty word: one end, then pass-through.
    loop {
        let intent = service.classify(backspace());
        if intent == KeyIntent::Pass {
            break;
        }
        assert_eq!(intent, KeyIntent::Backspace);
        assert_eq!(service.apply_key(intent, &mut host), Ok(true));
    }
    assert_eq!(host.end_calls, 1);
    assert!(!service.has_composition());
    assert_eq!(host.composition, "");
    let edits_after_end = host.set_calls.len();
    assert_eq!(
        service.apply_key(KeyIntent::Backspace, &mut host),
        Ok(false)
    );
    assert_eq!(host.set_calls.len(), edits_after_end);
}

#[test]
fn word_boundary_ends_composition_and_next_letter_starts_fresh() {
    let mut service = TextService::default();
    let mut host = FakeHost::default();
    type_raw(&mut service, &mut host, "hoaf");
    assert_eq!(host.composition, "hòa");

    let boundary = service.classify(letter(' '));
    assert_eq!(boundary, KeyIntent::End);
    assert_eq!(service.apply_key(boundary, &mut host), Ok(false));
    assert_eq!(host.end_calls, 1);
    assert!(!service.has_composition());
    assert_eq!(host.composition, "");

    let next = service.classify(letter('a'));
    assert_eq!(next, KeyIntent::Letter('a'));
    assert_eq!(service.apply_key(next, &mut host), Ok(true));
    assert_eq!(host.composition, "a");
    assert_eq!(service.shown(), "a");
}

#[test]
fn terminated_composition_and_focus_reset_forget_all_owned_state() {
    let mut service = TextService::default();
    let mut host = FakeHost {
        suggestion: "app autocomplete".into(),
        ..Default::default()
    };
    type_raw(&mut service, &mut host, "hoaf");
    service.on_terminated();
    assert!(!service.has_composition());
    assert_eq!(service.classify(backspace()), KeyIntent::Pass);
    assert_eq!(
        service.apply_key(KeyIntent::Backspace, &mut host),
        Ok(false)
    );
    assert_eq!(host.end_calls, 0, "termination is not a second end");

    let fresh = service.classify(letter('a'));
    assert_eq!(fresh, KeyIntent::Letter('a'));
    assert_eq!(service.apply_key(fresh, &mut host), Ok(true));
    assert_eq!(host.composition, "a");
    assert_eq!(host.suggestion, "app autocomplete");

    service.end_word(&mut host).unwrap();
    assert_eq!(host.end_calls, 1);
    assert!(!service.has_composition());
    assert_eq!(host.suggestion, "app autocomplete");
}

#[test]
fn candidate_suggestion_is_never_touched_by_composition_edits() {
    let mut service = TextService::default();
    let mut host = FakeHost {
        suggestion: "inline suggestion".into(),
        ..Default::default()
    };
    type_raw(&mut service, &mut host, "thuowngf");
    assert_eq!(host.composition, "thường");
    assert_eq!(host.suggestion, "inline suggestion");
    assert!(
        host.set_calls
            .iter()
            .all(|text| !text.contains("inline suggestion"))
    );
    let end = service.classify(letter(' '));
    assert_eq!(service.apply_key(end, &mut host), Ok(false));
    assert_eq!(host.suggestion, "inline suggestion");
}

#[test]
fn host_failure_resets_service_and_long_words_end_at_the_cap() {
    let mut service = TextService::default();
    let mut host = FakeHost::default();
    type_raw(&mut service, &mut host, "a");
    host.fail_next = true;
    let intent = service.classify(letter('a'));
    assert_eq!(service.apply_key(intent, &mut host), Err(()));
    assert!(!service.has_composition());
    let fresh = service.classify(letter('a'));
    assert_eq!(fresh, KeyIntent::Letter('a'));
    assert_eq!(service.apply_key(fresh, &mut host), Ok(true));
    assert_eq!(host.composition, "a");

    let mut long = TextService::default();
    let mut long_host = FakeHost::default();
    for _ in 0..MAX_WORD_CHARS {
        let intent = long.classify(letter('b'));
        assert_eq!(long.apply_key(intent, &mut long_host), Ok(true));
    }
    assert_eq!(long.classify(letter('b')), KeyIntent::End);
}

#[test]
fn base_activation_and_inactive_key_sink_boundaries_are_safe() {
    let _serial = SERIAL.lock().unwrap();
    let (factory, _) = create_factory();
    // SAFETY: factory is live on this thread.
    let tip: IUnknown = unsafe { factory.CreateInstance(None) }.unwrap();
    let base: ITfTextInputProcessor = tip.cast().unwrap();
    let key: ITfKeyEventSink = tip.cast().unwrap();

    // Inactive key sink calls pass through safely.
    let no_context: Option<&ITfContext> = None;
    // SAFETY: null context is rejected by the service without touching app text.
    assert_eq!(
        unsafe { key.OnTestKeyDown(no_context, WPARAM(0x41), LPARAM(0)) }.unwrap(),
        BOOL(0)
    );
    // SAFETY: null context, inactive TIP; must not panic or consume.
    assert_eq!(
        unsafe { key.OnKeyDown(no_context, WPARAM(0x41), LPARAM(0)) }.unwrap(),
        BOOL(0)
    );
    // SAFETY: focus callback on inactive TIP is a no-op.
    unsafe { key.OnSetFocus(true) }.unwrap();

    let state = Arc::new(Mutex::new(FakeThreadMgrState::default()));
    let tim: ITfThreadMgr = FakeThreadMgr {
        state: Arc::clone(&state),
    }
    .into();
    // SAFETY: fake thread manager is a live COM object on this thread.
    unsafe { base.Activate(&tim, 9) }.unwrap();
    assert_eq!(state.lock().unwrap().advised, vec![(9, true)]);
    // SAFETY: deactivates the same TIP instance.
    unsafe { base.Deactivate() }.unwrap();
    assert_eq!(state.lock().unwrap().unadvised, vec![9]);

    drop(tip);
    drop(base);
    drop(key);
    drop(tim);
    drop(factory);
    assert_eq!(live_objects(), 0);
}
