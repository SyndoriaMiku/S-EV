# TSF HKCU registration/activation spike (Task 1)

Date: 2026-12-24

## What was built

- `ime/Cargo.toml`: workspace scaffold; `sev-tsf` is the only member.
- `ime/crates/sev-tsf`: x64 `cdylib`/`rlib` implementing a no-op TSF TIP (`ITfTextInputProcessor`)
  with a COM class factory (`DllGetClassObject`, `DllCanUnloadNow`, `DllRegisterServer`,
  `DllUnregisterServer`, `DllMain`). Every COM entry point catches panics; activation only signals a
  session-local auto-reset event (`Local\sev-tsf-spike-activated`) and never reads or writes text.
- `ime/crates/sev-tsf/src/bin/tsf-spike.rs` (temporary): helper with
  - `status` (read-only: reports whether the spike CLSID exists under HKCU),
  - `register <full path to sev_tsf.dll>`,
  - `unregister`,
  - `watch <ms>` (waits for the TIP's `Activate` signal).
- Registration is per-user only: CLSID/InprocServer32 under
  `HKCU\Software\Classes\CLSID\{c017369c-a817-40f9-9412-2d83cd27e764}`, plus
  `ITfInputProcessorProfileMgr::RegisterProfile` (vi-VN `0x042A`, profile
  `{b138dd05-068e-4f59-83df-1baeecb7ae38}`, not enabled by default) and
  `ITfCategoryMgr::RegisterCategory(GUID_TFCAT_TIP_KEYBOARD)`. Nothing is written to HKLM.

## Environment verified

- OS: Windows 10 Pro, display version 26H2, build 26300.10251 (x64).
- Notepad: `C:\Windows\system32\notepad.exe`, file version 10.0.26100.8457.
- Rust: `rustc 1.100.1` (host `x86_64-pc-windows-msvc`); only target installed is
  `x86_64-pc-windows-msvc`.
- Visual Studio: `C:\Program Files\Microsoft Visual Studio\18\Community` found via `vswhere`;
  MSVC 14.51.36231 and Windows SDK 10.0.26100.0; linker resolved from a Developer shell
  (`vcvars64.bat`), not default PATH.
- `cargo test --workspace`: 3 passed (GUID formatting, unknown CLSID rejected, factory creates TIP).
- `cargo build -p sev-tsf --target x86_64-pc-windows-msvc`: passed; produced DLL is x64 PE
  (`machine=0x8664`).
- `tsf-spike status` (read-only): `hkcu_clsid_registered=false` before any registration.

## Unresolved manual step (not yet verified)

The spike TIP has **not** been registered on this machine and Notepad has **not** been launched:
the task's safety constraint forbids touching the user's registry and user-facing apps without
explicit approval. Therefore HKCU TIP activation in ordinary and elevated Notepad is **unverified**;
no result is claimed.

To complete the spike manually in a Developer PowerShell from `ime/`:

1. Build the DLL: `cargo build -p sev-tsf --target x86_64-pc-windows-msvc`.
2. Register (writes HKCU only):
   `.\target\x86_64-pc-windows-msvc\debug\tsf-spike.exe register (Resolve-Path .\target\x86_64-pc-windows-msvc\debug\sev_tsf.dll)`
3. In Windows Settings > Time & language > Language & region > Vietnamese > Language options >
   Keyboards, add "S-EV TSF spike" (or confirm it appears).
4. Start `tsf-spike.exe watch 60000` in one terminal. In ordinary Notepad select the spike keyboard
   (Win+Space) and click the text area; `watch` should print `activated=true`. Type a few keys only
   to confirm the app still works; the TIP does not modify text.
5. Repeat with elevated Notepad: start Notepad as Administrator (`Start-Process notepad -Verb RunAs`
   — requires user approval), select the spike keyboard, click the text area, and observe `watch`.
6. Clean up: select another keyboard, then run `tsf-spike.exe unregister`, then
   `tsf-spike.exe status` (expect `hkcu_clsid_registered=false`) and remove the keyboard from
   Settings if it remains listed.

## Resulting supported scope (pending manual confirmation)

- Plan default remains **per-user HKCU registration**; do not switch to HKLM or require machine-wide
  registration.
- If the manual step shows HKCU loads in elevated Notepad: keep per-user registration and support
  both ordinary and elevated TSF.
- If it does not: keep elevated-app support as a Hook goal (elevated tray option) and document
  TSF's elevated-process limitation in `ime/docs/limitations.md` (Task 7); do not silently use HKLM.
- The elevated process runs under the same user account, so HKCU is normally readable there, but
  TSF's loader policy for per-user TIPs in elevated processes must be proven by the manual step
  above, not assumed.

## Cleanup

`ime/crates/sev-tsf/src/bin/tsf-spike.rs` is temporary (Step 4 of the brief). It is kept for now so
the manual verification above can be executed; delete it once the results are recorded here (it is
auto-discovered, so no manifest entry needs removing). The spike library code also gets replaced by the real TSF
implementation in Task 5.
