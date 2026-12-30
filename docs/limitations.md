# S-EV Limitations and Open Verification Items

Updated: 2026-12-25. This document records known platform limits, design
constraints, and manual checks that remain. Nothing here claims end-to-end
support for an app/backend combination that was not manually exercised.

Verification already performed:

- Task 1 spike (debug probe DLL with a temporary test CLSID, not the production
  TSF text service) verified machine-wide HKLM registration, TIP activation in
  ordinary and elevated Notepad, and elevated unregistration. Only activation
  was observed; the probe never read or wrote keyboard text.
- Automated workspace tests cover Telex and VNI engine/config behavior, Hook
  method-aware key decisions, TSF COM state/registration logic with fakes,
  and tray backend/hotkey/settings/single-instance logic. They do not inject
  keys into user apps, write HKLM, show UAC, or load the DLL into real TSF
  clients. VNI Hook/TSF end-to-end typing and the physical global method hotkey
  still need manual verification.
- Task 7 verified the release x64 `S-EV.exe` and `sev_tsf.dll` are x64 PE
  files and that `cargo test --workspace` and
  `cargo clippy --workspace --all-targets -- -D warnings` pass.
- Live follow-up (2026-12-24, physical keyboard): Hook passed ordinary and
  elevated Notepad checks (`tieengs` → `tiếng`, `thuowngf` → `thường`,
  `hoaf` → `hòa`, `thuys` → `thúy`, `khoer` → `khỏe`, `dd` → `đ`), Backspace
  exactly once (`abc` → `ab`), and physical Ctrl+A pass-through. This check
  also found and fixed a live-only `ImmIsIME` false positive for the US layout.
- Live TSF follow-up registered the production DLL machine-wide and exposed
  three fixes: the `en-US` substitute layout is now passed to `RegisterProfile`
  (so the entry appears under English (United States) as S-EV Vietnamese),
  key events are advised through `ITfKeystrokeMgr::AdviseKeyEventSink` on the
  TIP object itself, and the tray helper initializes COM before calling the DLL
  export. Real TSF typing was then verified in a Win32 edit control:
  `ddoanj` → `đoạn`, `sess` → `ses`, `session` → `sesion`, `hoaf` → `hòa`,
  `tieengs` → `tiếng`, `thuowngf` → `thường`, `toans` → `toán`.
  Synthetic key injection did not reach the TSF key sink in the Windows 11
  Notepad host before the Notepad automation could be completed, so Notepad TSF
  typing remains a manual check.
- Live follow-up fixes to the shared Telex engine (both backends): repeating
  the active tone key now cancels the tone and types that key literally
  (`sé` + `s` → `ses`), and closed syllables place the tone on the last vowel
  (`ddoanj` → `đoạn`, `toans` → `toán`, `hoangf` → `hoàng`, `thuyr` → `thủy`).
  EVKey `setting.tree` compatibility was added as a one-time import for the app
  exclusion list: parse `special_cases` (`vn=2`), `blacklist`, `off_vn`,
  `on_vn` and add those apps to S-EV; S-EV does not write EVKey's file. The
  parser was checked against the 99 apps in `original/setting.tree`.
- Live follow-up switched the engine to simple Telex: standalone `w` stays `w`
  (`w`, `tw`, `new` unchanged) while `aw`/`ow`/`uw` still produce `ă`/`ơ`/`ư`.
  Hook was checked in Chrome textarea, contenteditable and address-bar fields:
  `tieengs` → `tiếng`, Backspace → `tiêng`; `ddoanj` → `đoạn`, Backspace →
  `đoan`; Chrome also handled the `aaa`/`tiếng`/`thuowngf` replacements.
  The reported Edge/Chrome Backspace double-delete was later traced to noisy
  key bounce: one OpenCode Backspace press produced a down/up/down sequence
  4 ms apart. A 30 ms same-key release debounce drops the duplicate; a bounced
  Backspace deletes once while deliberate presses 80 ms apart still delete twice.
- Live UI checks: tray icon assets render E (blue) / V (orange) and update with
  the saved enabled state; single left click toggles E/V; double click opens
  the full settings window; right click opens the focused compact panel and a
  second right click hides it; the hotkey card checkboxes/key box and the
  System auto-start toggle were exercised. Auto-start writes
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\S-EV` with
  `"S-EV.exe" --silent` and removes it when disabled.
- Live UI follow-up: removed the footer config path and extra helper copy,
  simplified **Thông tin** to name/version/update, added the press-and-drag
  window picker (**Kéo chọn cửa sổ**, tested by dragging onto Notepad and saving
  `notepad.exe`), and kept EVKey compatibility as a one-time **Nhập từ EVKey**
  import. The update button was checked against GitHub's Release API.
- Compact tray panel follow-up: right-click now shows the panel as a borderless
  tool window (`WS_EX_TOOLWINDOW`, no taskbar button/Alt-Tab entry), brings it to
  the foreground even when another app was active, and hides it when clicking
  outside or pressing Esc. Double-click still restores the normal settings
  window in the taskbar.
- Updater follow-up requires the GitHub ZIP SHA-256, stages and hashes both
  binaries, backs up the installed pair on the same volume, and rolls back on
  replacement failure. The detached helper writes a one-time result consumed by
  the next tray start. A disposable-install check verified a new pair installs
  and a forced DLL move failure restores the old EXE/DLL pair.
- Support export creates a local ZIP with exactly one allowlisted, sanitized
  report; it is never uploaded. Automated tests check private-field exclusion,
  Windows metadata, and archive contents. The About button was not clicked
  manually end-to-end; archive creation and helper operations were exercised
  independently.

## Hook backend (`backend: "hook"`)

### Input synthesis and app-owned UI

- Hook consumes the physical key, computes a text diff, and replays it with
  `SendInput` as Backspace key events and UTF-16 Unicode key events. Each edit
  is sent as one ordered, tagged batch (`dwExtraInfo`); S-EV ignores its own
  injected input so Backspace is not processed twice.
- Physical key-downs arriving less than 30 ms after the same key's key-up are
  ignored as key bounce. Key-repeat downs have no intervening key-up and are
  unaffected.
- Hook cannot see the app's caret, selection, or inline suggestion/autocomplete
  state. For browsers loading Chromium modules (`chrome.dll`, `chrome_elf.dll`,
  `msedge.dll`, `msedge_elf.dll`), the known fallback list (Chrome, Edge,
  Firefox, Brave, Opera, Vivaldi, Chromium, Sogou Explorer) and Excel, edits
  that delete characters first inject a transient Unicode middle dot
  (`U+00B7`) and add one Backspace so an inline suggestion selection is replaced
  and removed instead of consuming a real Backspace. This mirrors EVKey's
  suggestion fix; other apps with app-owned selections still have the Hook
  limitation. There is no composition range to isolate.
- Apps that use raw input, read keyboard state directly, run games with
  anti-cheat, or reject synthetic input may ignore, duplicate, or flag S-EV's
  `SendInput` events. Text may be dropped, delayed, or inserted out of order if
  the target app processes input asynchronously.
- Narrow edit diffs (common-prefix reuse) reduce flicker/full rewrites but do
  not remove the delete-then-reinsert behavior. Apps with input masks, undo
  grouping, or custom edit controls may react differently.

### Keyboard layouts and other IMEs

- Hook checks the foreground window's keyboard layout and only translates keys
  when the layout's primary language is English (`0x09`) or Vietnamese
  (`0x2A`). Any other layout makes Hook pass keys through and clear its word
  state. Language switching is not handled as a word boundary translation.
  Do not run another TSF IME (such as EVKey) while using Hook: on Windows 11
  `ImmIsIME` returned TRUE for the standard US layout (`0x04090409`) on the
  development machine, so Hook does not use that API and cannot detect a
  second TSF TIP registered under English (United States).
- Keys are translated with `ToUnicodeEx` using the foreground thread's layout.
  Modifier/chord checks read async key state (`GetAsyncKeyState`, plus
  `LLKHF_ALTDOWN` for Alt) and build an explicit 256-byte keyboard-state buffer
  for Shift/Ctrl/Alt/CapsLock/AltGr instead of trusting the hook thread's
  `GetKeyboardState`. Non-character keys (dead keys, AltGr-only combinations,
  non-ASCII output) are not Telex input and reset/pass through. Chords with
  Ctrl, Alt, or Win are never swallowed and end the current word; Windows
  shortcuts remain with Windows. S-EV does not intercept the toggle hotkey in
  Hook; it uses `RegisterHotKey`.
- Only ASCII letters and Backspace drive Telex; digits, punctuation, spaces,
  Enter, Tab, Esc, navigation keys, and Delete end the word. Words are capped
  at 64 characters; the next key ends the word and passes through.
- Telex accepts modifier keys in flexible order; `z` clears an active tone and
  otherwise types `z` literally, unless `z_clears_tone` is `false`, in which
  case `z` always types `z`.

### Elevation and UIPI

- A normal, non-elevated tray cannot send input to an elevated/Administrator
  window because of UIPI. Keys go to that window unchanged (no S-EV
  conversion). S-EV does not use `uiAccess` (it requires signing and installing
  under Program Files).
- For Hook in elevated apps, the tray must run elevated: **Restart as
  Administrator** in settings requires the saved backend to be `hook` and
  shows a UAC prompt. It is not automatic, does not persist, and must be done
  on each launch. Elevated-tray typing into elevated apps is still a manual
  check item.
- During the elevated restart the tray pauses/unregisters its hotkey, stops
  Hook, and releases its single-instance guard so the elevated process can
  acquire it. If UAC is cancelled or launch fails, the ordinary tray restores
  its services and stays running when it still holds the guard; if the guard
  was lost to another tray, services remain stopped and the old tray exits to
  avoid two trays. If hotkey restoration fails after a UAC cancel, the error is
  shown and the backend stays stopped (deferred minor issue; relaunch the tray
  to recover).

### Delivery, timing, and state limits

- Windows can silently remove a low-level hook whose callback exceeds the
  system low-level hook timeout; there is no direct notification API. The hook
  thread runs a periodic watchdog (every 30 seconds) that uninstalls and
  reinstalls the keyboard/mouse hooks on the same thread. If the uninstall
  reports the handle was already gone, or reinstall fails, the watchdog reports
  a notice that the tray shows in its status and tooltip and retries later.
  Periodic re-arming has a brief gap where keys pass through untouched, and
  detection/recovery is periodic rather than immediate; live timeout removal
  has not been manually exercised.
- Hook callbacks never wait on locks. If engine/config state is busy, or the
  foreground snapshot is missing, unreadable, mismatched, or older than 1
  second, the key passes through and S-EV marks a pending reset; the state is
  cleared before the next event. A foreground worker samples the foreground
  window/process about every 200 ms. Very fast window/app switches can
  therefore pass a key through or reset a word instead of converting it.
- `SendInput` returns how many events Windows accepted. A fully accepted edit
  commits the new visible word. If none are accepted, S-EV clears the word and
  lets the physical key pass through. If only part of the batch is accepted,
  S-EV clears the word and swallows the key; it does not replay the original
  key on top of a partial edit. No automatic retry/repair is performed.
- Foreign injected input (injected events without S-EV's tag, e.g. macros or
  accessibility tools) is treated as a word boundary and passes through. Mouse
  button-downs (left/right/middle/X) reset the word. Clicking or moving focus
  ends the word.
- Exclusion and activity checks use the foreground `.exe` basename. Exclusion
  entries are stored trimmed/lowercased with ASCII lowercasing; only basenames
  without `/` or `\` are accepted. If the foreground process cannot be queried,
  S-EV treats input as inactive. Foreground identity can change between the
  callback and the injected edit; Hook has no per-app ownership token.

## TSF backend (`backend: "tsf"`)

### Machine-wide registration and fixed path

- TSF requires machine-wide HKLM registration, which needs an already elevated
  process. There is no HKCU fallback and no implicit UAC prompt. Registration
  fails before writing if a legacy HKCU S-EV CLSID key exists or if S-EV HKLM
  keys already exist; it never overwrites them.
- Registration stores the absolute path of the loaded `sev_tsf.dll` in
  `HKLM\Software\Classes\CLSID\{8f6c5e20-4e9a-4e7b-9f1c-3d2a1b7c9e01}\InprocServer32`
  and registers TSF profile `{a3d9c8e4-2b7f-4c61-9d25-7e8f1a6b4c02}` (`en-US`,
  LANGID `0x0409`, display name `S-EV Vietnamese`, registered disabled) plus
  the `GUID_TFCAT_TIP_KEYBOARD` category. Like EVKey, the keyboard entry lives
  under English (United States), so no `vi-VN` language/keyboard is required.
  Moving, renaming, or deleting the DLL after registration leaves every TSF
  client pointing at a missing path; update or remove the registration first.
- Tray settings have explicit **Register TSF (Administrator)** and **Unregister
  TSF (Administrator)** buttons. They launch an elevated helper (`S-EV.exe
  --tsf-register`/`--tsf-unregister`) that loads the sibling `sev_tsf.dll` and
  calls `DllRegisterServer`/`DllUnregisterServer`; UAC cancellation leaves the
  tray running. There is still no installer or auto-start. Manual elevated
  `regsvr32` and `regsvr32 /u` remain alternatives, and the tray's elevated
  helper path with the production release DLL has not been live-exercised;
  Task 1 used a temporary probe DLL. Unregistration runs every cleanup step
  (category, profile, TIP key, CLSID tree, legacy HKCU CLSID) and surfaces the
  first failure. It does not edit the user's Windows language/keyboard list or
  delete `sev.json`.
- Registration uses rollback for keys/profile/category created by the failing
  attempt: profile and category unregistration run when attempted, and only
  keys proven newly created by that attempt are deleted. It is not a registry
  transaction against other concurrent programs; rollback errors are reported
  as the failure. A non-elevated call fails before any write.

### Per-app selection, activation, and composition

- TSF only processes input in apps where the user has selected the S-EV TIP in
  Windows keyboard settings and the saved config has `enabled: true`,
  `backend: "tsf"`, and the foreground `.exe` is not excluded. If the profile is
  registered but disabled (`Enable=0`), the tray reports a required action and
  opens Windows keyboard settings when switching to TSF. Selecting another
  keyboard layout/IME in an app means S-EV does not see those keys.
- The DLL is loaded into the target process (including elevated processes), so
  UIPI does not block its edits the way it blocks a non-elevated Hook tray.
  Task 1 only verified activation of the probe in ordinary and elevated
  Notepad. Production TSF typing, composition rendering, and behavior in
  ordinary/elevated apps remain unverified in live applications.
- S-EV edits only its own TSF composition range (the underlined text it
  created). When starting a composition, typing a letter over a non-collapsed
  selection replaces that selected text with the new composition. After each
  composition edit, S-EV explicitly sets the selection/caret to the composition
  end. Before subsequent edits, it requires that collapsed selection at the
  composition end; if the selection moved, is non-collapsed, or the
  context/focus/foreground app changes, it ends its composition, resets state,
  and lets the key pass through. Apps or controls that reject TSF
  composition/edit sessions cause S-EV to end/reset its composition and return
  failure/false; keys then go to the app unchanged rather than editing stale
  ranges.
- The TIP and its `Rc`-backed state are single-threaded apartment objects;
  foreign-thread COM calls are rejected. Custom COM entry points are wrapped
  in `catch_unwind` so panics become COM failure returns or `FALSE` instead of
  unwinding across FFI. A native crash or fault outside those Rust guards in
  the DLL could still terminate the host process; live resilience in third-party
  apps has not been stress-tested.
- TSF consumes only ASCII alphabetic keys that change the Telex word, plus
  Backspace while it owns a composition. Digits, punctuation, spaces, Enter,
  navigation/Delete, non-ASCII or dead-key output, Ctrl/Alt/Win chords, and
  Shift/CapsLock-only modifiers pass through (boundaries end the composition).
  Words are capped at 64 characters. It does not translate or own non-ASCII
  keyboard layouts; interaction with other IMEs/candidate windows and live
  inline autocomplete selection has not been exercised.
- `sev.json` is read beside the loaded DLL path (the tray writes beside
  `S-EV.exe`; keep both files in the same folder). Each key event reads the
  file once (the key-down phase reuses the decision/config from the test phase)
  and reparses only when bytes change, so config edits take effect in other
  processes without deactivation; the first key after a save may still run
  against the previous cached state, and a config change ends any active S-EV
  composition. A corrupt/unreadable config is treated as inactive by TSF until
  fixed.
- Exiting the tray in TSF mode does not unregister or disable the TIP. S-EV
  remains available in apps until you disable/remove S-EV in Windows keyboard
  settings or switch to another keyboard/IME.

## Portable config, tray, and concurrency

- `sev.json` is resolved from the running executable's directory, independent
  of working directory or `%APPDATA%`. The folder must be writable to save
  settings. If a save fails, the active file is left unchanged and the error is
  shown. A corrupt existing `sev.json` is never overwritten (including by a
  second save attempt); fix or delete it first. `sev.json.bak` holds only the
  single most recent valid previous file.
- Saves use a per-process unique temp file, `sync_all`, copy the current file
  to `sev.json.bak`, then rename over the active file. There is no cross-process
  lock: concurrent saves from multiple processes/threads can make a writer
  return an I/O error, although the active file stays whole; the
  corrupt-check and rename are also not atomic together across real concurrent
  writers.
- TSF uses the saved backend config from its own file; the tray's TSF "start"
  and "stop" only track state because the tray hosts no TSF object. Switching
  backends is serialized in the tray (old backend stops before new starts).
  Saved config changes propagate to TSF processes by reread; there is no push
  notification.
- The tray single-instance guard is a per-session named mutex
  (`Local\S-EV-tray-single-instance`). A second instance reports an error and
  exits. The guard is released before a UAC elevated relaunch, so another tray
  could start during that handoff; the code detects a lost guard and stops
  services/exits instead of running duplicates, but there is a short handoff
  window where services may be paused.
- The **Add foreground app** button uses periodically sampled foreground
  history that ignores `S-EV.exe`; it captures the last other foreground
  app, so a very short-lived window may not be the one recorded. Type the
  executable name manually if the wrong app is captured. Exclusion matching is
  by ASCII-lowercased basename only. EVKey compatibility reads either its
  registered `InprocServer32` folder or `EVKEY_DIR`/`EVKEY_PATH`/standard
  folders; it only imports EVKey `special_cases` entries with `vn=2` (plus
  `blacklist`/`off_vn`, minus `on_vn`/`vn=1`) and only adds/updates `vn=2`
  entries when writing back, leaving other EVKey per-app options untouched.
  Close EVKey before writing its `setting.tree` so EVKey does not overwrite the
  change on exit.
- Hotkey registration is process-wide through `RegisterHotKey`. A conflicting
  hotkey is reported and the previous hotkey stays registered. Hotkey changes
  apply in both Hook and TSF modes; an empty field means no hotkey. A
  hand-edited unparseable hotkey in `sev.json` is treated as unset with a
  visible diagnostic so the selected backend still starts; a valid requested
  hotkey whose registration fails still stops backend apply. The tray menu/hotkey
  enable toggle commits only the saved `enabled` flag and does not save or
  apply unsaved draft edits (backend, exclusions, hotkey).
- Settings always expose an **Open Windows keyboard settings** button
  (`ms-settings:keyboard`), independent of backend switches. Startup notices
  such as TSF-not-enabled are shown in settings status and the tray tooltip,
  not only in the hidden settings window.

## Remaining manual verification

None of the following were run in Task 7. They require an interactive desktop
and human observation; do not treat any app/backend combination below as
verified until checked.

1. **Tray/UI and config**
   - Launch release `S-EV.exe`; check tray icon, left-click, tray menu
     (Open settings, Toggle Vietnamese input, Exit), settings layout, and
     hide-on-close.
   - Save settings in a normal folder and a read-only folder; verify
     `sev.json`/`sev.json.bak`, corrupt-file warning/refusal, and errors shown.
   - Set and use a global toggle hotkey in both modes; try a conflicting
     hotkey; check empty hotkey behavior.
   - Add/remove exclusions and **Add foreground app**; verify an excluded app
     receives keys unchanged in both modes.
   - Start a second tray; verify duplicate refusal. Test elevated restart and
     UAC-cancel restore for Hook.
2. **Hook mode**
   - Notepad (ordinary): type Telex examples, including flexible tone/mark
     order, uppercase, `aa`/`dd`/`w` undo, repeated Backspace exactly once,
     word boundaries, Shift/CapsLock, Ctrl/Alt/Win pass-through, and mouse
     click reset.
   - Notepad elevated with ordinary tray (keys must pass through unchanged)
     and with elevated tray via UAC retry (typing should convert once
     confirmed).
   - Word, browser address/search suggestion box, VS Code IntelliSense, and
     Windows Terminal: typing, Backspace, autocomplete/inline suggestion
     coexistence, and any raw-input/anti-cheat app you rely on.
   - In Chrome/Edge/Firefox address bar or search suggestion box with an inline
     suggestion visible (e.g. history suggestion), type a Telex word such as
     `data` and verify `dât` replaces `dat` without stray suggestion text or a
     doubled character. Also verify Backspace edits only one typed character.
   - Click an app-owned inline suggestion/selection outside the browser/Excel
     list before typing/Backspace to observe the remaining Hook limitation;
     verify no crash or double Backspace.
3. **TSF mode**
   - With the release DLL in its fixed folder, click **Register TSF
     (Administrator)** in tray settings (or run elevated `regsvr32
     sev_tsf.dll`); verify UAC, success, and that **S-EV Vietnamese** appears
     under English (United States) in Windows keyboard settings. Add/enable it
     there; no `vi-VN` entry should be needed. Also test UAC cancel via the
     button.
   - Select S-EV Vietnamese in Windows and TSF in the tray; verify typing,
     underlined composition rendering, Backspace exactly once, boundaries,
     focus/mouse selection changes, switching apps, and config reload.
   - Repeat in ordinary and elevated Notepad, Word, browser address/search
     suggestions, VS Code IntelliSense, and Windows Terminal; verify excluded
     app passes through and other IMEs/layouts do not conflict.
   - Verify Hook stops when switching to TSF and TSF stops when switching back
     or disabling; restart apps only if needed.
   - Click **Unregister TSF (Administrator)** (or run elevated `regsvr32 /u
     sev_tsf.dll`); verify HKLM CLSID/TSF entries are gone, **S-EV Vietnamese**
     disappears from keyboard settings after manual keyboard cleanup, and no
     legacy HKCU key remains.
4. **Release artifacts**
   - Confirm the built release `S-EV.exe` and `sev_tsf.dll` work in a clean
     folder (and that TSF is registered from the final fixed path, not a moved
     debug build).
