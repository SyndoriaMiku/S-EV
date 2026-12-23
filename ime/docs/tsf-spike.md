# TSF machine-wide registration/activation spike (Task 1)

Updated: 2026-12-24 (human ruling supersedes the earlier HKCU-only assumption).

## Spike implementation

The x64 DLL is a no-op `ITfTextInputProcessor` with a COM class factory and an activation event
(`Local\sev-tsf-spike-activated`). It never reads or writes keyboard text. `tsf-spike` provides:

- `status` — read-only check for the probe CLSID under HKLM or legacy HKCU.
- `register <absolute path to sev_tsf.dll>` — explicit machine-wide registration.
- `unregister` — explicit machine-wide cleanup.
- `watch <milliseconds>` — waits for `Activate` and reports only a boolean event.

## Registration contract

The approved ruling is machine-wide TSF registration:

- Run `register` and `unregister` from an **elevated Visual Studio Developer PowerShell/cmd**.
- The helper never invokes UAC, `runas`, or any silent elevation path. A non-elevated token fails
  before any registry write with `E_ACCESSDENIED (0x80070005)`.
- The DLL argument must be an absolute `.dll` path, for example
  `C:\Program Files\S-EV\sev_tsf.dll`. Whatever absolute path is registered is written to
  `HKLM\Software\Classes\CLSID\{c017369c-a817-40f9-9412-2d83cd27e764}\InprocServer32` and must
  remain fixed after registration. The portable `sev.json` rule is unchanged; only TSF registration
  writes outside the application folder.
- The helper registers the TIP profile through `ITfInputProcessorProfileMgr::RegisterProfile` and
  the keyboard category through `ITfCategoryMgr::RegisterCategory`. The profile is vi-VN `0x042A`,
  profile `{b138dd05-068e-4f59-83df-1baeecb7ae38}`, disabled by default.
- The registration transaction refuses before writes when the legacy HKCU probe CLSID branch is
  present (it can shadow HKLM), and refuses to overwrite any existing probe
  CLSID/InprocServer32/TIP keys. If a later registry, profile, or category step fails, it
  best-effort unregisters the profile and category and removes every probe key created by this
  call. It never deletes unrelated keys. If registration reports `RefuseLegacyHkcu`, run the
  elevated `unregister` command first to remove the earlier failed probe state.
- `unregister` runs cleanup explicitly and idempotently. It removes the probe's machine-wide TSF
  profile/category/CLSID and the old partial HKCU CLSID branch left by the earlier failed HKCU spike.
  It still requires elevation and never silently elevates.

## Manual verification (not run by this implementation pass)

The implementation pass deliberately did **not** write HKLM, register the TIP, run an installer, or
launch Notepad. Human-approved verification remains:

1. Build from a Developer shell:
   `cargo build -p sev-tsf --target x86_64-pc-windows-msvc`.
2. Install/copy `sev_tsf.dll` to its final fixed absolute path. Do not move it afterward.
3. From an **elevated** Developer shell, run for example:
   `target\x86_64-pc-windows-msvc\debug\tsf-spike.exe register "C:\Program Files\S-EV\sev_tsf.dll"`.
   Confirm the command reports `registered`.
4. Add/select the TIP in Windows keyboard settings, run `tsf-spike.exe watch 60000`, then click
   ordinary Notepad. The expected no-text result is `activated=true`.
5. Repeat the activation observation with elevated Notepad. No typed content is logged or retained.
6. From an elevated Developer shell, run `tsf-spike.exe unregister`, then `status`; expect
   `tip_registered=false`.

## Environment and unresolved manual result

- Prior environment: Windows 10 Pro 26H2 build 26300.10251 x64; Rust 1.100.1; target
  `x86_64-pc-windows-msvc`; Visual Studio 18 Community with MSVC 14.51.36231 and Windows SDK
  10.0.26100.0.
- Ordinary/elevated Notepad activation is still **unverified** because this pass was forbidden from
  registering HKLM or launching apps. The human must run the manual matrix above before claiming
  TSF support in either process.
- The known LNK4104 warning about exported COM symbols being marked PRIVATE remains benign; COM
  exports must remain public.
