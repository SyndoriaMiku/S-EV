# TSF machine-wide registration/activation spike (Task 1 audit record)

Updated: 2026-12-24. Human ruling selected machine-wide HKLM registration; this supersedes the
original HKCU-only assumption.

## Implemented registration contract

The Task 1 x64 DLL is a no-op `ITfTextInputProcessor` with a COM class factory and an activation
event (`Local\sev-tsf-spike-activated`). It never reads or writes keyboard text. The temporary
`tsf-spike` command-line source has been removed now that manual verification and cleanup are
complete. The DLL registration implementation remains in `sev-tsf` for later Task 5 integration.

The reviewed Task 1 registration implementation:

- Registers the TIP machine-wide using the HKLM CLSID/InprocServer32 registration,
  `ITfInputProcessorProfileMgr::RegisterProfile`, and
  `ITfCategoryMgr::RegisterCategory(GUID_TFCAT_TIP_KEYBOARD)`. The test profile is vi-VN `0x042A`,
  GUID `{b138dd05-068e-4f59-83df-1baeecb7ae38}`, disabled by default; its unique test CLSID is
  `{c017369c-a817-40f9-9412-2d83cd27e764}`.
- Requires an already elevated process for register and unregister. It does not invoke UAC, `runas`,
  or otherwise elevate implicitly; a non-elevated caller fails before registry writes.
- Requires an absolute existing `.dll` file and stores that absolute path in
  `HKLM\Software\Classes\CLSID\{c017369c-a817-40f9-9412-2d83cd27e764}\InprocServer32`. The DLL
  must remain at the registered path after installation. `sev.json` remains beside `sev-tray.exe`;
  only TSF registration writes outside the portable application directory.
- Refuses existing or legacy HKCU probe keys rather than overwriting them. Registry creation
  disposition is tracked. On failure, only keys created by the registration attempt are rolled
  back; cleanup errors from profile/category unregistration are surfaced by the caller.
- The no-op service only signals activation, with no typed-content access, logging, retention, or
  network behavior.

## Manual verification (complete; temporary probe removed)

The controller completed the approved manual matrix on Windows 10 Pro 26H2 build 26300.10251
(x64), using Rust 1.100.1, target `x86_64-pc-windows-msvc`, Visual Studio 18 Community/MSVC
14.51.36231, and Windows SDK 10.0.26100.0.

- Elevated machine-wide registration used the x64 debug DLL at
  `E:\Code\S-EV-ime\ime\target\x86_64-pc-windows-msvc\debug\sev_tsf.dll`; it exited 0 and the
  status check reported `tip_registered=true`.
- `vi-VN` was initially absent from the current user's language list, and the HKLM profile initially
  had `Enable=0`. With human approval the controller temporarily added `vi-VN` and the S-EV profile
  InputMethodTip. No language pack was downloaded.
- Ordinary Notepad: after the user selected `S-EV TSF spike` and clicked the editor, the activation
  watch returned `activated=true`.
- Elevated Notepad: the first UAC attempt was canceled and its watch timed out. The retry launched
  elevated Notepad successfully; after the user selected `S-EV TSF spike` and clicked the editor,
  the activation watch returned `activated=true`.
- Cleanup: elevated unregister exited 0 and the status check reported `tip_registered=false`.
  Read-only registry queries confirmed the HKLM probe CLSID and prior HKCU probe CLSID were absent.
  The temporary `vi-VN` entry was removed; `Get-WinUserLanguageList` again showed only the original
  `en-US` input methods.

Both ordinary and elevated Notepad activation are verified. The temporary probe command/file is
removed; this document is an audit record, not a setup guide. The known LNK4104 warning about
exported COM symbols being marked PRIVATE remains benign; COM exports must remain public.
