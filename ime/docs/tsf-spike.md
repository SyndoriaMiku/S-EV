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

## Manual verification (completed 2026-12-24)

The approved manual matrix was run against the x64 debug DLL at this fixed absolute path:
`E:\Code\S-EV-ime\ime\target\x86_64-pc-windows-msvc\debug\sev_tsf.dll`.

1. Elevated `tsf-spike.exe register "E:\Code\S-EV-ime\ime\target\x86_64-pc-windows-msvc\debug\sev_tsf.dll"`
   returned exit 0; `status` reported `tip_registered=true`.
2. `vi-VN` was initially absent from the current user's language list and the HKLM profile had
   `Enable=0`. With approval, the controller temporarily added `vi-VN` and the S-EV profile
   InputMethodTip; no language-pack download occurred.
3. Ordinary Notepad activation: after selecting `S-EV TSF spike` and clicking the editor,
   `watch 300000` returned `activated=true`.
4. Elevated Notepad activation: the first UAC attempt was canceled and its watch timed out. On the
   retry, elevated Notepad launched successfully; after selecting `S-EV TSF spike` and clicking
   the editor, `watch 300000` returned `activated=true`.
5. Cleanup: elevated `tsf-spike.exe unregister` returned exit 0 and `status` reported
   `tip_registered=false`. Read-only registry queries confirmed both the HKLM probe CLSID and old
   HKCU probe CLSID were absent. The temporary `vi-VN` entry was removed; the language list returned
   to the original `en-US` input methods.

This probe never reads or writes keyboard text; activation is the only runtime observation.

## Verified environment and result

- Windows 10 Pro 26H2 build 26300.10251 x64; Rust 1.100.1; target
  `x86_64-pc-windows-msvc`; Visual Studio 18 Community with MSVC 14.51.36231 and Windows SDK
  10.0.26100.0.
- TSF activation was verified in both ordinary and elevated Notepad after elevated machine-wide
  registration. The first canceled UAC attempt is recorded as an expected user-cancellation event,
  not a registration failure.
- Machine-wide registration and temporary language/profile state were fully cleaned up after the
  matrix. No manual acceptance gap remains for Task 1 activation.
- The known LNK4104 warning about exported COM symbols being marked PRIVATE remains benign; COM
  exports must remain public.
