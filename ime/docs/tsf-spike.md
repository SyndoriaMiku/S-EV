# TSF HKCU registration/activation spike (Task 1)

Updated: 2026-12-24 (registration-failure follow-up).

## Spike implementation

The initial spike DLL is a no-op `ITfTextInputProcessor` with a class factory and an activation event
(`Local\sev-tsf-spike-activated`). It never reads or writes keyboard text. `tsf-spike` has `status`,
`register`, `unregister`, and `watch <ms>` commands.

## Manual attempt and root cause

The approved `tsf-spike.exe register <dll>` attempt returned `E_FAIL` (`0x80004005`). It created
`HKCU\Software\Classes\CLSID\{c017369c-a817-40f9-9412-2d83cd27e764}` and its
`InprocServer32` child, but the corresponding HKCU `Software\Microsoft\CTF\TIP` tree was absent.
No Notepad activation was reached.

Root cause: the code wrote the HKCU CLSID first, then called
`ITfInputProcessorProfileMgr::RegisterProfile`. The profile manager stores TIP registration data
under `HKLM\SOFTWARE\Microsoft\CTF\TIP\{CLSID}`. On this machine `BUILTIN\Users` has only
`ReadKey` access to that branch; the process running the manual attempt was not elevated. The
machine-wide registration API failed, and the old code left its earlier HKCU CLSID writes behind.
The same class of issue applies to the legacy `ITfInputProcessorProfiles::Register` API. This is
not evidence that HKCU `InprocServer32` registration alone is sufficient for TSF activation.

## Follow-up code behavior

- The code now fails fast on `register_user_tip`, before any registry or TSF API call, with
  `E_ACCESSDENIED` (`0x80070005`). The approved scope forbids HKLM writes, while the verified TSF
  profile-manager API requires machine-wide TSF registration under HKLM. No supported working
  HKCU-only profile registration was found, so this intentionally does **not** claim successful
  TSF registration.
- `unregister_user_tip` now touches HKCU only: it deletes only the unique CLSID tree created by
  the earlier probe (`HKCU\Software\Classes\CLSID\{c017369c-a817-40f9-9412-2d83cd27e764}`) and
  treats a missing key as success. It does not call the TSF profile manager, so it cannot attempt
  an HKLM operation.
- The earlier attempt's partial HKCU CLSID branch can be removed safely with the updated
  `tsf-spike.exe unregister`, followed by `tsf-spike.exe status` (expect
  `hkcu_clsid_registered=false`). The agent did not run either command or mutate the registry.
- An implementation that actually registers a system TSF profile conflicts with the strict HKCU-
  only constraint and requires a separate approved scope/design decision. Do not try an HKLM fallback,
  change ACLs, or elevate registration implicitly.
- Tests cover the refusal error, CLSID formatting, unknown CLSID rejection, and factory creation
  (4 unit tests). The earlier in-memory rollback helper was removed with the unsupported COM
  registration path; testable live behavior is limited to cleanup and fail-fast refusal.

## Verification and limitations

- Manual registration failure is observed as above.
- Ordinary and elevated Notepad activation are **not tested**; registration did not complete and this
  task forbids app launch without approval.
- The current approved scope cannot produce a registered Windows TSF TIP via the verified COM profile
  API. No HKCU-only replacement has been proven. The Task 1 registration/activation gate remains
  unresolved; do not infer either ordinary or elevated activation support.
- Keep Task 7 documentation explicit about TSF install limitations, and keep the elevated-app goal
  for Hook. The controller must decide whether the future product allows machine-wide TSF install
  (not approved here) or proceeds with Hook-only for the portable HKCU-only distribution.

## Safe cleanup command

To remove only the partial HKCU CLSID tree left by the old probe implementation, run the updated
`tsf-spike.exe unregister`; verify with `tsf-spike.exe status`. The agent did not run either command
or mutate the user's registry during this follow-up.
